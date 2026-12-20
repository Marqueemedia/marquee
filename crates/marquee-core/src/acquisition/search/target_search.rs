use std::collections::{HashMap, HashSet};
use std::time::Instant;

use chrono::{DateTime, Utc};
use futures::future::join_all;
use marquee_db::entities::{
    download_blocklist, download_client_tags, download_clients, episodes, indexer_tags, indexers,
    media_aliases, media_external_ids, media_file_episodes, media_files, media_items,
    series_details, version_target_episodes, version_target_tags, version_targets,
};
use marquee_domain::parser::{
    build_target_search_terms, parse_release_name, release_matches_target_edition,
    release_matches_target_language,
};
use marquee_domain::quality::release_profiles::evaluate_release_profiles;
use marquee_domain::quality::{
    CompiledRuleset, QualityProfile, ReleaseEvaluation, ScoreContext,
    effective_profile_for_target_language, score_release_with_context,
};
use marquee_domain::{
    DownloadProtocol, FreeleechMode, IndexerId, MediaType, QualityProfileId, TagId, VersionTargetId,
};
use marquee_integrations::http::{redact_url_secrets, redact_urls_in_text};
use marquee_integrations::indexers::{
    IndexerClient, RawRelease, SearchQueryParams, sanitize_indexer_search_query,
};
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder};

use crate::acquisition::grab::{select_delay_profile, select_download_client_by_tags};
use crate::acquisition::{AcquisitionService, SQL_IN_CHUNK_SIZE, classify_indexer_error};
use crate::error::CoreError;
use crate::quality::PreferredProtocol;
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::matching::{
    ItemExternalIds, UpgradeTargetContext, candidate_eval_for_upgrade,
    evaluate_upgrade_over_target, looks_like_tv_release, match_release_to_item_episodes,
    normalize_candidate_size_bytes, release_external_id_matches,
    release_title_and_year_matches_item,
};
use super::{
    EvaluatedReleaseView, IndexerSearchTelemetry, TargetSearchResult, indexer_download_protocol,
    indexer_matches_target_tags, parse_protocol_preference,
};

struct TargetSearchContext {
    target: version_targets::Model,
    item: media_items::Model,
    series_type: Option<String>,
    aliases: Vec<String>,
    ext_ids: Vec<media_external_ids::Model>,
    tag_ids: Vec<TagId>,
    existing_files: Vec<media_files::Model>,
    file_ep_map: HashMap<i64, Vec<i64>>,
    item_episodes: Vec<episodes::Model>,
    target_ep_mon: HashMap<i64, bool>,
    blocklist_rows: Vec<download_blocklist::Model>,
    eligible_indexers: Vec<indexers::Model>,
    skipped_telemetry: Vec<IndexerSearchTelemetry>,
}

struct TargetEvalEnv<'a> {
    ctx: &'a TargetSearchContext,
    profile: Option<&'a QualityProfile>,
    ruleset: &'a CompiledRuleset,
    item_ext_ids: ItemExternalIds,
    block_titles: HashSet<String>,
    block_hashes: HashSet<String>,
    ep_by_id: HashMap<i64, &'a episodes::Model>,
    prefer_freeleech_map: HashMap<i64, FreeleechMode>,
    bad_groups: Vec<String>,
    seadex_entry: Option<marquee_integrations::quality_sync::SeaDexEntry>,
    seadex_best_bonus: Option<i32>,
    seadex_preferred_bonus: Option<i32>,
    season: Option<i32>,
    episode: Option<i32>,
    interactive: bool,
    is_custom_query: bool,
}

impl AcquisitionService {
    pub async fn search_target(
        &self,
        target_id: VersionTargetId,
        season: Option<i32>,
        episode: Option<i32>,
        interactive: bool,
    ) -> Result<TargetSearchResult, CoreError> {
        self.search_target_with_query(target_id, season, episode, interactive, None)
            .await
    }

    pub async fn search_target_with_query(
        &self,
        target_id: VersionTargetId,
        season: Option<i32>,
        episode: Option<i32>,
        interactive: bool,
        query_override: Option<&str>,
    ) -> Result<TargetSearchResult, CoreError> {
        let now = Utc::now();
        let ctx = self
            .load_target_search_context(target_id, interactive, now)
            .await?;

        let profile = match ctx.target.quality_profile_id {
            Some(profile_id) => {
                let loaded = self
                    .quality
                    .get_effective_domain_profile(QualityProfileId::new(profile_id))
                    .await?;
                Some(
                    effective_profile_for_target_language(
                        &loaded,
                        ctx.target.preferred_language.as_deref(),
                    )
                    .into_owned(),
                )
            }
            None if interactive => None,
            None => {
                return Err(CoreError::validation(
                    "Target has no quality_profile_id assigned",
                    Some("quality_profile_id"),
                ));
            }
        };
        let ruleset = self.quality.compiled_ruleset().await?;
        let mut query_params = build_search_query_params(
            &ctx.item,
            &ctx.ext_ids,
            ctx.series_type.as_deref(),
            &ctx.item_episodes,
            season,
            episode,
            interactive,
        );
        let custom_query = query_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(256).collect::<String>());
        let target_modifiers = build_target_search_terms(
            ctx.target.preferred_language.as_deref(),
            ctx.target.edition.as_deref(),
        );
        let targeted_text_query = target_modifiers.as_ref().map(|mods| {
            let mut parts = vec![ctx.item.title.clone()];
            if ctx.item.media_type == "movie" {
                if let Some(year) = ctx.item.year {
                    let y = year.to_string();
                    if !ctx.item.title.contains(&y) {
                        parts.push(y);
                    }
                }
            } else if let Some(s) = season {
                if let Some(e) = episode {
                    parts.push(format!("S{:02}E{:02}", s.max(0), e.max(0)));
                } else {
                    parts.push(format!("S{:02}", s.max(0)));
                }
            }
            parts.push(mods.clone());
            parts.join(" ")
        });
        if let Some(ref q) = custom_query {
            query_params.query = Some(q.clone());
            query_params.raw_query = true;
            query_params.supplement_low_yield = false;
            query_params.imdb_id = None;
            query_params.tmdb_id = None;
            query_params.tvdb_id = None;
            query_params.season = None;
            query_params.episode = None;
            query_params.air_date = None;
            query_params.absolute_episode = None;
        }
        let mut query_used = custom_query
            .clone()
            .unwrap_or_else(|| ctx.item.title.clone());

        let (raw_hits, mut indexer_errors, mut indexer_telemetry) = self
            .query_eligible_indexers(&ctx.eligible_indexers, &query_params)
            .await;
        indexer_telemetry.extend(ctx.skipped_telemetry.iter().cloned());

        let prefer_freeleech_map: HashMap<i64, FreeleechMode> = ctx
            .eligible_indexers
            .iter()
            .map(|i| {
                (
                    i.id,
                    i.freeleech_mode
                        .parse::<FreeleechMode>()
                        .unwrap_or(FreeleechMode::None),
                )
            })
            .collect();

        let auto_cfg: AutomationSettings = self
            .config_store
            .get_json(CONFIG_KEY_AUTOMATION)
            .await
            .ok()
            .flatten()
            .map(|(_, v)| v)
            .unwrap_or_default();
        let global_protocol_override = parse_protocol_preference(&auto_cfg.protocol_preference);
        let protocol_ranking = match global_protocol_override {
            Some(pref) => ProtocolRanking::Override(pref),
            None => {
                let delay_profiles = self.quality.list_delay_profiles().await.unwrap_or_default();
                match select_delay_profile(&delay_profiles, &ctx.tag_ids)
                    .map(|dp| dp.preferred_protocol)
                {
                    Some(PreferredProtocol::Usenet) => {
                        ProtocolRanking::Tiebreaker(DownloadProtocol::Usenet)
                    }
                    Some(PreferredProtocol::Torrent) => {
                        ProtocolRanking::Tiebreaker(DownloadProtocol::Torrent)
                    }
                    _ => ProtocolRanking::None,
                }
            }
        };
        let seadex_entry = if auto_cfg.seadex_enabled {
            self.resolve_seadex_entry_for_item(&ctx.item, Some(&ctx.ext_ids))
                .await
        } else {
            None
        };

        let eval_env = TargetEvalEnv {
            ctx: &ctx,
            profile: profile.as_ref(),
            ruleset: &ruleset,
            item_ext_ids: ItemExternalIds::from_rows(&ctx.ext_ids),
            block_titles: ctx
                .blocklist_rows
                .iter()
                .map(|b| b.release_title.trim().to_ascii_lowercase())
                .collect(),
            block_hashes: ctx
                .blocklist_rows
                .iter()
                .filter_map(|b| b.download_id.as_deref())
                .map(|s| s.trim().to_ascii_lowercase())
                .collect(),
            ep_by_id: ctx.item_episodes.iter().map(|e| (e.id, e)).collect(),
            prefer_freeleech_map: prefer_freeleech_map.clone(),
            bad_groups: self.quality.active_bad_groups().await,
            seadex_entry,
            seadex_best_bonus: Some(auto_cfg.seadex_best_bonus),
            seadex_preferred_bonus: Some(auto_cfg.seadex_preferred_bonus),
            season,
            episode,
            interactive,
            is_custom_query: custom_query.is_some(),
        };

        let mut evaluated = Vec::with_capacity(raw_hits.len());
        let mut seen_hits: HashSet<(i64, String)> = HashSet::with_capacity(raw_hits.len());
        for (idx_row, rel) in raw_hits {
            seen_hits.insert((idx_row.id, rel.guid.clone()));
            evaluated.push(self.evaluate_target_release(idx_row, rel, &eval_env).await);
        }

        // When a target pins a non-English language and/or edition and the primary search yielded
        // zero accepted releases (e.g. truncated to English/theatrical results on a busy indexer),
        // run a secondary targeted text search (`"{title} [year|S01E02] {language} {edition}"`)
        // and merge unique hits.
        if custom_query.is_none()
            && !evaluated.iter().any(|r| r.accepted)
            && let Some(ref text_q) = targeted_text_query
        {
            let mut text_params = query_params.clone();
            text_params.query = Some(text_q.clone());
            text_params.imdb_id = None;
            text_params.tmdb_id = None;
            text_params.tvdb_id = None;
            if ctx.item.media_type != "movie" && season.is_some() {
                text_params.season = None;
                text_params.episode = None;
            }
            let (extra_hits, extra_errors, _extra_telemetry) = self
                .query_eligible_indexers(&ctx.eligible_indexers, &text_params)
                .await;
            indexer_errors.extend(extra_errors);
            let mut added_any = false;
            for (idx_row, rel) in extra_hits {
                if seen_hits.insert((idx_row.id, rel.guid.clone())) {
                    added_any = true;
                    evaluated.push(self.evaluate_target_release(idx_row, rel, &eval_env).await);
                }
            }
            if added_any {
                query_used = sanitize_indexer_search_query(text_q);
            }
        }

        // Alias fallback: when primary search (and optional language/edition search) yielded zero
        // accepted releases, try up to 2 distinct sanitized `media_aliases` (e.g. Romanized anime
        // or alternate foreign titles) and merge unique hits.
        if custom_query.is_none()
            && !evaluated.iter().any(|r| r.accepted)
            && !ctx.aliases.is_empty()
        {
            const MAX_ALIAS_FALLBACKS: usize = 2;
            let primary_clean = sanitize_indexer_search_query(&ctx.item.title).to_lowercase();
            let mut tried_aliases: HashSet<String> = HashSet::from([primary_clean]);
            let mut alias_candidates: Vec<String> = Vec::new();
            for alias in &ctx.aliases {
                let clean = sanitize_indexer_search_query(alias);
                let key = clean.to_lowercase();
                if !clean.is_empty() && tried_aliases.insert(key) {
                    alias_candidates.push(clean);
                    if alias_candidates.len() >= MAX_ALIAS_FALLBACKS {
                        break;
                    }
                }
            }
            for alias_title in alias_candidates {
                let mut alias_params = query_params.clone();
                alias_params.query = Some(alias_title.clone());
                alias_params.supplement_low_yield = false;
                alias_params.imdb_id = None;
                alias_params.tmdb_id = None;
                alias_params.tvdb_id = None;
                let (extra_hits, extra_errors, _extra_telemetry) = self
                    .query_eligible_indexers(&ctx.eligible_indexers, &alias_params)
                    .await;
                indexer_errors.extend(extra_errors);
                let mut added_any = false;
                for (idx_row, rel) in extra_hits {
                    if seen_hits.insert((idx_row.id, rel.guid.clone())) {
                        added_any = true;
                        evaluated.push(self.evaluate_target_release(idx_row, rel, &eval_env).await);
                    }
                }
                if added_any {
                    query_used = alias_title;
                }
                if evaluated.iter().any(|r| r.accepted) {
                    break;
                }
            }
        }

        sort_evaluated_releases(
            &mut evaluated,
            &prefer_freeleech_map,
            season,
            episode,
            protocol_ranking,
        );

        Ok(TargetSearchResult {
            version_target_id: target_id,
            query_used,
            has_quality_profile: profile.is_some(),
            indexers_queried: ctx.eligible_indexers.len(),
            indexer_errors,
            indexer_telemetry,
            releases: evaluated,
        })
    }

    async fn load_target_search_context(
        &self,
        target_id: VersionTargetId,
        interactive: bool,
        now: DateTime<Utc>,
    ) -> Result<TargetSearchContext, CoreError> {
        let conn = self.db.read().conn();
        let target = version_targets::Entity::find_by_id(target_id.as_i64())
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Version target {} not found", target_id.as_i64()))
            })?;
        let item = media_items::Entity::find_by_id(target.media_item_id)
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Media item {} not found", target.media_item_id))
            })?;
        let series_type = if item.media_type != "movie" {
            series_details::Entity::find_by_id(item.id)
                .one(conn)
                .await?
                .map(|sd| sd.series_type)
        } else {
            None
        };
        let aliases: Vec<String> = media_aliases::Entity::find()
            .filter(media_aliases::Column::MediaItemId.eq(item.id))
            .all(conn)
            .await?
            .into_iter()
            .map(|a| a.alias)
            .collect();
        let ext_ids = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::MediaItemId.eq(item.id))
            .all(conn)
            .await?;
        let tag_ids = version_target_tags::Entity::find()
            .filter(version_target_tags::Column::VersionTargetId.eq(target.id))
            .all(conn)
            .await?
            .into_iter()
            .map(|r| TagId::new(r.tag_id))
            .collect::<Vec<_>>();
        let existing_files = media_files::Entity::find()
            .filter(media_files::Column::VersionTargetId.eq(target.id))
            .all(conn)
            .await?;
        let mut file_ep_map: HashMap<i64, Vec<i64>> = HashMap::new();
        if !existing_files.is_empty() {
            let fids: Vec<i64> = existing_files.iter().map(|f| f.id).collect();
            for chunk in fids.chunks(SQL_IN_CHUNK_SIZE) {
                for j in media_file_episodes::Entity::find()
                    .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.iter().copied()))
                    .all(conn)
                    .await?
                {
                    file_ep_map
                        .entry(j.media_file_id)
                        .or_default()
                        .push(j.episode_id);
                }
            }
        }
        let item_episodes = if item.media_type != "movie" {
            episodes::Entity::find()
                .filter(episodes::Column::MediaItemId.eq(item.id))
                .order_by_asc(episodes::Column::SeasonNumber)
                .order_by_asc(episodes::Column::EpisodeNumber)
                .all(conn)
                .await?
        } else {
            Vec::new()
        };
        let target_ep_mon: HashMap<i64, bool> = version_target_episodes::Entity::find()
            .filter(version_target_episodes::Column::VersionTargetId.eq(target.id))
            .all(conn)
            .await?
            .into_iter()
            .map(|v| (v.episode_id, v.monitored))
            .collect();
        let blocklist_rows = download_blocklist::Entity::find()
            .filter(
                Condition::any()
                    .add(download_blocklist::Column::MediaItemId.eq(item.id))
                    .add(download_blocklist::Column::MediaItemId.is_null()),
            )
            .all(conn)
            .await?;
        let mut idx_q = indexers::Entity::find()
            .filter(indexers::Column::Enabled.eq(true))
            .order_by_asc(indexers::Column::Priority)
            .order_by_asc(indexers::Column::Id);
        if interactive {
            idx_q = idx_q.filter(indexers::Column::EnableInteractiveSearch.eq(true));
        } else {
            idx_q = idx_q.filter(indexers::Column::EnableAutomaticSearch.eq(true));
        }
        let all_enabled = idx_q.all(conn).await?;
        let mut idx_tags_map: HashMap<i64, Vec<TagId>> = HashMap::new();
        if !all_enabled.is_empty() {
            let idx_ids: Vec<i64> = all_enabled.iter().map(|i| i.id).collect();
            for chunk in idx_ids.chunks(SQL_IN_CHUNK_SIZE) {
                for jt in indexer_tags::Entity::find()
                    .filter(indexer_tags::Column::IndexerId.is_in(chunk.iter().copied()))
                    .all(conn)
                    .await?
                {
                    idx_tags_map
                        .entry(jt.indexer_id)
                        .or_default()
                        .push(TagId::new(jt.tag_id));
                }
            }
        }
        let enabled_clients = download_clients::Entity::find()
            .filter(download_clients::Column::Enabled.eq(true))
            .order_by_asc(download_clients::Column::Priority)
            .order_by_asc(download_clients::Column::Id)
            .all(conn)
            .await?;
        let any_enabled_client = !enabled_clients.is_empty();
        let enabled_client_ids: HashSet<i64> = enabled_clients.iter().map(|c| c.id).collect();
        let mut client_tags_map: HashMap<i64, Vec<TagId>> = HashMap::new();
        if !enabled_clients.is_empty() {
            let cids: Vec<i64> = enabled_clients.iter().map(|c| c.id).collect();
            for chunk in cids.chunks(SQL_IN_CHUNK_SIZE) {
                for jt in download_client_tags::Entity::find()
                    .filter(
                        download_client_tags::Column::DownloadClientId.is_in(chunk.iter().copied()),
                    )
                    .all(conn)
                    .await?
                {
                    client_tags_map
                        .entry(jt.download_client_id)
                        .or_default()
                        .push(TagId::new(jt.tag_id));
                }
            }
        }
        let has_matching_client = |proto: DownloadProtocol| -> bool {
            let candidates: Vec<download_clients::Model> = enabled_clients
                .iter()
                .filter(|c| c.protocol.eq_ignore_ascii_case(proto.as_str()))
                .cloned()
                .collect();
            select_download_client_by_tags(candidates, &client_tags_map, &tag_ids).is_some()
        };
        let has_torrent_client = has_matching_client(DownloadProtocol::Torrent);
        let has_usenet_client = has_matching_client(DownloadProtocol::Usenet);

        let tag_matched_indexers: Vec<indexers::Model> = all_enabled
            .into_iter()
            .filter(|idx| {
                idx.backoff_until
                    .is_none_or(|dt| dt.with_timezone(&Utc) <= now)
            })
            .filter(|idx| {
                let itags = idx_tags_map
                    .get(&idx.id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                indexer_matches_target_tags(itags, &tag_ids)
            })
            .collect();

        // Filter out indexers whose download protocol (or pinned client) has no enabled matching
        // download client. On interactive search when *zero* download clients are enabled anywhere
        // (fresh install/onboarding), keep querying so the user can preview releases.
        let enforce_client_availability = !interactive || any_enabled_client;
        let mut eligible_indexers = Vec::with_capacity(tag_matched_indexers.len());
        let mut skipped_telemetry = Vec::new();
        for idx in tag_matched_indexers {
            if !enforce_client_availability {
                eligible_indexers.push(idx);
                continue;
            }
            let proto = indexer_download_protocol(&idx.protocol);
            let client_ready = match idx.download_client_id {
                Some(pinned_id) => enabled_client_ids.contains(&pinned_id),
                None => match proto {
                    DownloadProtocol::Torrent => has_torrent_client,
                    DownloadProtocol::Usenet => has_usenet_client,
                },
            };
            if client_ready {
                eligible_indexers.push(idx);
            } else {
                let reason = if idx.download_client_id.is_some() {
                    "Skipped: pinned download client is disabled".to_string()
                } else {
                    format!("Skipped: no enabled '{}' download client configured", proto)
                };
                skipped_telemetry.push(IndexerSearchTelemetry {
                    indexer_id: IndexerId::new(idx.id),
                    indexer_name: idx.name,
                    status: "skipped".to_string(),
                    result_count: 0,
                    latency_ms: 0,
                    error: Some(reason),
                });
            }
        }

        Ok(TargetSearchContext {
            target,
            item,
            series_type,
            aliases,
            ext_ids,
            tag_ids,
            existing_files,
            file_ep_map,
            item_episodes,
            target_ep_mon,
            blocklist_rows,
            eligible_indexers,
            skipped_telemetry,
        })
    }

    async fn query_eligible_indexers<'a>(
        &self,
        eligible_indexers: &'a [indexers::Model],
        query_params: &SearchQueryParams,
    ) -> (
        Vec<(&'a indexers::Model, RawRelease)>,
        Vec<String>,
        Vec<IndexerSearchTelemetry>,
    ) {
        const MAX_CONCURRENT_INDEXER_QUERIES: usize = 6;
        let semaphore = tokio::sync::Semaphore::new(MAX_CONCURRENT_INDEXER_QUERIES);

        let outcomes = join_all(eligible_indexers.iter().map(|idx_row| {
            let sem = &semaphore;
            async move {
                let _permit = sem
                    .acquire()
                    .await
                    .expect("indexer query semaphore should never be closed");
                let client = match self.build_indexer_adapter(idx_row) {
                    Ok(c) => {
                        let cached_caps = self.indexer_caps_cache.get(&idx_row.id).await;
                        c.with_capabilities(cached_caps)
                    }
                    Err(err) => {
                        let msg = redact_urls_in_text(&err.to_string());
                        self.record_indexer_outcome(
                            idx_row.id,
                            false,
                            0,
                            Some(msg.clone()),
                            None,
                            true,
                        )
                        .await;
                        let telem = IndexerSearchTelemetry {
                            indexer_id: IndexerId::new(idx_row.id),
                            indexer_name: idx_row.name.clone(),
                            status: "error".to_string(),
                            result_count: 0,
                            latency_ms: 0,
                            error: Some(msg.clone()),
                        };
                        return (
                            Vec::new(),
                            Some(format!("{}: {}", idx_row.name, msg)),
                            telem,
                        );
                    }
                };
                let started = Instant::now();
                match client.search(query_params).await {
                    Ok(releases) => {
                        let latency =
                            i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX);
                        let count = releases.len();
                        self.record_indexer_outcome(idx_row.id, true, latency, None, None, false)
                            .await;
                        let hits = releases.into_iter().map(|rel| (idx_row, rel)).collect();
                        let telem = IndexerSearchTelemetry {
                            indexer_id: IndexerId::new(idx_row.id),
                            indexer_name: idx_row.name.clone(),
                            status: "ok".to_string(),
                            result_count: count,
                            latency_ms: latency,
                            error: None,
                        };
                        (hits, None, telem)
                    }
                    Err(err) => {
                        let latency =
                            i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX);
                        let (retry_after, is_local) = classify_indexer_error(&err);
                        let msg = redact_urls_in_text(&err.to_string());
                        self.record_indexer_outcome(
                            idx_row.id,
                            false,
                            latency,
                            Some(msg.clone()),
                            retry_after,
                            is_local,
                        )
                        .await;
                        let telem = IndexerSearchTelemetry {
                            indexer_id: IndexerId::new(idx_row.id),
                            indexer_name: idx_row.name.clone(),
                            status: "error".to_string(),
                            result_count: 0,
                            latency_ms: latency,
                            error: Some(msg.clone()),
                        };
                        (
                            Vec::new(),
                            Some(format!("{}: {}", idx_row.name, msg)),
                            telem,
                        )
                    }
                }
            }
        }))
        .await;

        let mut raw_hits: Vec<(&'a indexers::Model, RawRelease)> = Vec::new();
        let mut indexer_errors = Vec::new();
        let mut telemetry = Vec::with_capacity(outcomes.len());
        for (hits, err_opt, telem) in outcomes {
            raw_hits.extend(hits);
            if let Some(err) = err_opt {
                indexer_errors.push(err);
            }
            telemetry.push(telem);
        }

        (raw_hits, indexer_errors, telemetry)
    }

    async fn evaluate_target_release(
        &self,
        idx_row: &indexers::Model,
        rel: RawRelease,
        env: &TargetEvalEnv<'_>,
    ) -> EvaluatedReleaseView {
        let is_blocklisted = env
            .block_titles
            .contains(&rel.title.trim().to_ascii_lowercase())
            || rel
                .info_hash
                .as_deref()
                .is_some_and(|h| env.block_hashes.contains(&h.trim().to_ascii_lowercase()));

        let pre_parsed = parse_release_name(&rel.title);
        let (matched_eps, is_season_pack, mut ep_reasons) = if env.ctx.item.media_type == "movie" {
            let mut r = Vec::new();
            if looks_like_tv_release(&pre_parsed, &rel.categories) {
                r.push("TV/episodic release rejected for movie target".to_string());
            }
            (Vec::new(), false, r)
        } else {
            let mut r = Vec::new();
            let (eps, sp) = match_release_to_item_episodes(
                &env.ctx.item.media_type,
                &pre_parsed,
                &env.ctx.item_episodes,
            );
            if eps.is_empty() {
                r.push("Could not match release to any known episode".to_string());
            } else {
                // Enforce requested season/episode scope when searching a specific season or episode
                if let Some(req_s) = env.season {
                    let in_scope = eps.iter().any(|eid| {
                        env.ep_by_id.get(&eid.as_i64()).is_some_and(|e| {
                            e.season_number == req_s
                                && env.episode.is_none_or(|req_e| e.episode_number == req_e)
                        })
                    });
                    if !in_scope {
                        r.push(match env.episode {
                            Some(req_e) => {
                                format!("Release does not match requested S{req_s:02}E{req_e:02}")
                            }
                            None => format!("Release does not match requested Season {req_s}"),
                        });
                    }
                }
                if !env.interactive
                    && !eps.iter().any(|eid| {
                        env.ctx
                            .target_ep_mon
                            .get(&eid.as_i64())
                            .copied()
                            .unwrap_or(true)
                    })
                {
                    r.push("Matched episode(s) are unmonitored".to_string());
                }
            }
            (eps, sp, r)
        };

        let normalized_size = normalize_candidate_size_bytes(rel.size_bytes, matched_eps.len());

        let seadex_match = env.seadex_entry.as_ref().and_then(|entry| {
            marquee_integrations::quality_sync::match_release_to_seadex(
                entry,
                rel.info_hash.as_deref(),
                &pre_parsed,
            )
        });

        let (eval, mut reasons) = if let Some(prof) = env.profile {
            let ctx = ScoreContext {
                size_bytes: normalized_size,
                runtime_mins: env.ctx.item.runtime_mins,
                indexer_flags: &rel.flags,
                original_language: env.ctx.item.original_language.as_deref(),
                community_bad_groups: &env.bad_groups,
                seadex_match: seadex_match.as_ref(),
                seadex_best_bonus: env.seadex_best_bonus,
                seadex_preferred_bonus: env.seadex_preferred_bonus,
            };
            let mut e = score_release_with_context(&rel.title, prof, env.ruleset, &ctx);
            let r = std::mem::take(&mut e.rejection_reasons);
            (e, r)
        } else {
            let quality = marquee_domain::quality::resolve_quality_name(&pre_parsed);
            (
                ReleaseEvaluation {
                    raw_title: rel.title.clone(),
                    parsed: pre_parsed,
                    quality,
                    quality_rank: None,
                    quality_allowed: true,
                    matched_formats: Vec::new(),
                    custom_format_score: 0,
                    accepted: true,
                    rejection_reasons: Vec::new(),
                },
                Vec::new(),
            )
        };

        if is_blocklisted {
            reasons.push("Release is on the download blocklist".to_string());
        }
        if rel.protocol == DownloadProtocol::Torrent
            && idx_row.minimum_seeders > 0
            && rel.seeders.unwrap_or(0) < idx_row.minimum_seeders
        {
            reasons.push(format!(
                "Insufficient seeders ({} < minimum {})",
                rel.seeders.unwrap_or(0),
                idx_row.minimum_seeders
            ));
        }
        let fl_mode = env
            .prefer_freeleech_map
            .get(&idx_row.id)
            .copied()
            .unwrap_or(FreeleechMode::None);
        if fl_mode == FreeleechMode::Only && !rel.is_freeleech {
            reasons.push("Indexer requires freeleech releases only".to_string());
        }

        let rp_rejections = evaluate_release_profiles(
            &rel.title,
            Some(IndexerId::new(idx_row.id)),
            &env.ctx.tag_ids,
            env.ruleset,
        );
        reasons.extend(rp_rejections);

        let ext_id_match = release_external_id_matches(&env.item_ext_ids, &rel);
        if ext_id_match == Some(false) {
            reasons.push("Release external ID does not match media item".to_string());
        } else if ext_id_match.is_none()
            && !env.is_custom_query
            && let Some(mismatch_reason) = release_title_and_year_matches_item(
                &env.ctx.item.media_type,
                &env.ctx.item.title,
                env.ctx.item.year,
                &env.ctx.aliases,
                &eval.parsed,
            )
        {
            reasons.push(mismatch_reason);
        }

        if let Some(req_lang) = env
            .ctx
            .target
            .preferred_language
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !release_matches_target_language(&rel.title, &eval.parsed, req_lang)
        {
            reasons.push(format!("Target requires language '{req_lang}'"));
        }

        if let Some(req_ed) = env
            .ctx
            .target
            .edition
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !release_matches_target_edition(&rel.title, &eval.parsed, req_ed)
        {
            reasons.push(format!("Target requires edition '{req_ed}'"));
        }

        reasons.append(&mut ep_reasons);

        let (upgrade_ok, is_upgrade_candidate, upgrade_reason) = if let Some(prof) = env.profile {
            if env.ctx.item.media_type != "movie" && matched_eps.is_empty() {
                (true, false, None)
            } else {
                let upgrade_eval = candidate_eval_for_upgrade(
                    &rel.title,
                    &eval,
                    &rel.flags,
                    normalized_size,
                    env.ctx.item.runtime_mins,
                    env.ctx.item.original_language.as_deref(),
                    &env.bad_groups,
                    seadex_match.as_ref(),
                    env.seadex_best_bonus,
                    env.seadex_preferred_bonus,
                    prof,
                    env.ruleset,
                );
                evaluate_upgrade_over_target(
                    &upgrade_eval,
                    &UpgradeTargetContext {
                        matched_ep_ids: &matched_eps,
                        existing_files: &env.ctx.existing_files,
                        file_ep_map: &env.ctx.file_ep_map,
                        target_ep_mon: &env.ctx.target_ep_mon,
                        runtime_mins: env.ctx.item.runtime_mins,
                        original_language: env.ctx.item.original_language.as_deref(),
                        community_bad_groups: &env.bad_groups,
                        profile: prof,
                        ruleset: env.ruleset,
                    },
                )
            }
        } else {
            (true, false, None)
        };
        if !upgrade_ok && let Some(reason) = upgrade_reason {
            reasons.push(reason);
        }

        let accepted = reasons.is_empty();
        let download_url_redacted = redact_url_secrets(&rel.download_url);
        if download_url_redacted != rel.download_url {
            self.remember_grab_url(idx_row.id, &download_url_redacted, &rel.download_url)
                .await;
        }
        EvaluatedReleaseView {
            indexer_id: IndexerId::new(idx_row.id),
            indexer_name: idx_row.name.clone(),
            guid: rel.guid,
            title: rel.title,
            download_url: rel.download_url,
            download_url_redacted,
            info_url: rel.info_url,
            protocol: rel.protocol,
            size_bytes: rel.size_bytes,
            seeders: rel.seeders,
            leechers: rel.leechers,
            peers: rel.peers,
            grabs: rel.grabs,
            info_hash: rel.info_hash,
            published_at: rel.published_at,
            age_hours: rel.age_hours,
            is_freeleech: rel.is_freeleech,
            flags: rel.flags,
            quality: eval.quality,
            quality_rank: eval.quality_rank,
            matched_formats: eval.matched_formats,
            custom_format_score: eval.custom_format_score,
            accepted,
            rejection_reasons: reasons,
            is_blocklisted,
            is_upgrade: is_upgrade_candidate,
            matched_episode_ids: matched_eps,
            is_season_pack,
        }
    }
}

fn build_search_query_params(
    item: &media_items::Model,
    ext_ids: &[media_external_ids::Model],
    series_type: Option<&str>,
    item_episodes: &[episodes::Model],
    season: Option<i32>,
    episode: Option<i32>,
    interactive: bool,
) -> SearchQueryParams {
    let is_daily = series_type.is_some_and(|st| st.eq_ignore_ascii_case("daily"));
    let is_anime = item.media_type.eq_ignore_ascii_case("anime")
        || series_type.is_some_and(|st| st.eq_ignore_ascii_case("anime"));

    let mut eff_season = season;
    let mut eff_episode = episode;
    let mut air_date: Option<String> = None;
    let mut absolute_episode: Option<i32> = None;

    if item.media_type != "movie" {
        if let (Some(s), Some(e)) = (season, episode)
            && let Some(ep_row) = item_episodes
                .iter()
                .find(|ep| ep.season_number == s && ep.episode_number == e)
        {
            if is_daily {
                air_date = ep_row
                    .air_date
                    .as_deref()
                    .map(str::trim)
                    .filter(|d| d.len() == 10)
                    .map(str::to_string);
            }
            if let (Some(scene_s), Some(scene_e)) =
                (ep_row.scene_season_number, ep_row.scene_episode_number)
            {
                eff_season = Some(scene_s);
                eff_episode = Some(scene_e);
            }
            if is_anime {
                absolute_episode = ep_row.scene_absolute_number.or(ep_row.absolute_number);
            }
        } else if let (Some(s), None) = (season, episode) {
            let scene_seasons: HashSet<i32> = item_episodes
                .iter()
                .filter(|ep| ep.season_number == s)
                .filter_map(|ep| ep.scene_season_number)
                .collect();
            if scene_seasons.len() == 1
                && let Some(&only_scene_s) = scene_seasons.iter().next()
            {
                eff_season = Some(only_scene_s);
            }
        }
    }

    let mut query_params = SearchQueryParams {
        query: Some(item.title.clone()),
        supplement_low_yield: interactive,
        media_type: item.media_type.parse::<MediaType>().ok(),
        year: item.year,
        season: eff_season,
        episode: eff_episode,
        air_date,
        absolute_episode,
        ..Default::default()
    };
    for ext in ext_ids {
        match ext.provider.as_str() {
            "tmdb_movie" | "tmdb_tv" => {
                if let Ok(v) = ext.external_id.parse::<i32>() {
                    query_params.tmdb_id = Some(v);
                }
            }
            "tvdb" => {
                if let Ok(v) = ext.external_id.parse::<i32>() {
                    query_params.tvdb_id = Some(v);
                }
            }
            "imdb" => {
                query_params.imdb_id = Some(ext.external_id.clone());
            }
            _ => {}
        }
    }
    query_params
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProtocolRanking {
    None,
    /// Global Hybrid Protocol Override (`prefer_usenet` / `prefer_torrent`):
    /// strictly prioritizes accepted releases of this protocol before fallback protocol releases.
    Override(DownloadProtocol),
    /// Score Only mode deferred to the target's Delay Profile:
    /// breaks ties after quality tier and Custom Format score.
    Tiebreaker(DownloadProtocol),
}

fn sort_evaluated_releases(
    evaluated: &mut [EvaluatedReleaseView],
    prefer_freeleech_map: &HashMap<i64, FreeleechMode>,
    _season: Option<i32>,
    episode: Option<i32>,
    protocol_ranking: ProtocolRanking,
) {
    evaluated.sort_by(|a, b| {
        let pack_cmp = if episode.is_none() {
            b.is_season_pack.cmp(&a.is_season_pack)
        } else {
            std::cmp::Ordering::Equal
        };
        let proto_override_cmp = match protocol_ranking {
            ProtocolRanking::Override(pref) => {
                let a_pref = a.protocol == pref;
                let b_pref = b.protocol == pref;
                b_pref.cmp(&a_pref)
            }
            _ => std::cmp::Ordering::Equal,
        };
        b.accepted
            .cmp(&a.accepted)
            .then(proto_override_cmp)
            .then(pack_cmp)
            .then_with(|| {
                a.quality_rank
                    .unwrap_or(usize::MAX)
                    .cmp(&b.quality_rank.unwrap_or(usize::MAX))
            })
            .then_with(|| b.custom_format_score.cmp(&a.custom_format_score))
            .then_with(|| match protocol_ranking {
                ProtocolRanking::Tiebreaker(pref) => {
                    let a_pref = a.protocol == pref;
                    let b_pref = b.protocol == pref;
                    b_pref.cmp(&a_pref)
                }
                _ => std::cmp::Ordering::Equal,
            })
            .then_with(|| {
                let a_fl = prefer_freeleech_map
                    .get(&a.indexer_id.as_i64())
                    .copied()
                    .unwrap_or(FreeleechMode::None)
                    == FreeleechMode::Prefer
                    && a.is_freeleech;
                let b_fl = prefer_freeleech_map
                    .get(&b.indexer_id.as_i64())
                    .copied()
                    .unwrap_or(FreeleechMode::None)
                    == FreeleechMode::Prefer
                    && b.is_freeleech;
                b_fl.cmp(&a_fl)
            })
            .then_with(|| b.seeders.unwrap_or(0).cmp(&a.seeders.unwrap_or(0)))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_release(title: &str, protocol: DownloadProtocol, seeders: Option<i32>) -> EvaluatedReleaseView {
        EvaluatedReleaseView {
            indexer_id: IndexerId::new(1),
            indexer_name: "Test".to_string(),
            guid: title.to_string(),
            title: title.to_string(),
            download_url: "https://idx.example/dl".to_string(),
            download_url_redacted: "https://idx.example/dl".to_string(),
            info_url: None,
            protocol,
            size_bytes: Some(1_000_000),
            seeders,
            leechers: None,
            peers: None,
            grabs: None,
            info_hash: None,
            published_at: None,
            age_hours: None,
            is_freeleech: false,
            flags: Vec::new(),
            quality: "Bluray-1080p".to_string(),
            quality_rank: Some(1),
            matched_formats: Vec::new(),
            custom_format_score: 100,
            accepted: true,
            rejection_reasons: Vec::new(),
            is_blocklisted: false,
            is_upgrade: false,
            matched_episode_ids: Vec::new(),
            is_season_pack: false,
        }
    }

    #[test]
    fn sort_evaluated_releases_honors_protocol_override_and_tiebreaker() {
        let fl_map = HashMap::new();

        // Tiebreaker (Score Only -> Delay Profile preference): wins on equal score
        let mut usenet_tie = vec![
            sample_release("Movie.Torrent", DownloadProtocol::Torrent, Some(500)),
            sample_release("Movie.Usenet", DownloadProtocol::Usenet, None),
        ];
        sort_evaluated_releases(
            &mut usenet_tie,
            &fl_map,
            None,
            None,
            ProtocolRanking::Tiebreaker(DownloadProtocol::Usenet),
        );
        assert_eq!(usenet_tie[0].protocol, DownloadProtocol::Usenet);

        let mut torrent_tie = vec![
            sample_release("Movie.Usenet", DownloadProtocol::Usenet, None),
            sample_release("Movie.Torrent", DownloadProtocol::Torrent, Some(1)),
        ];
        sort_evaluated_releases(
            &mut torrent_tie,
            &fl_map,
            None,
            None,
            ProtocolRanking::Tiebreaker(DownloadProtocol::Torrent),
        );
        assert_eq!(torrent_tie[0].protocol, DownloadProtocol::Torrent);

        // In Tiebreaker mode, higher quality rank still wins over protocol preference
        let mut quality_wins = vec![
            sample_release("Movie.Usenet.720p", DownloadProtocol::Usenet, None),
            sample_release("Movie.Torrent.1080p", DownloadProtocol::Torrent, Some(50)),
        ];
        quality_wins[0].quality_rank = Some(3);
        quality_wins[1].quality_rank = Some(1);
        sort_evaluated_releases(
            &mut quality_wins,
            &fl_map,
            None,
            None,
            ProtocolRanking::Tiebreaker(DownloadProtocol::Usenet),
        );
        assert_eq!(quality_wins[0].title, "Movie.Torrent.1080p");

        // In Global Override mode, accepted Usenet strictly outranks higher-quality/higher-CF Torrent
        let mut override_usenet = vec![
            sample_release("Movie.Torrent.1080p", DownloadProtocol::Torrent, Some(500)),
            sample_release("Movie.Usenet.720p", DownloadProtocol::Usenet, None),
        ];
        override_usenet[0].quality_rank = Some(1);
        override_usenet[0].custom_format_score = 500;
        override_usenet[1].quality_rank = Some(3);
        override_usenet[1].custom_format_score = 0;
        sort_evaluated_releases(
            &mut override_usenet,
            &fl_map,
            None,
            None,
            ProtocolRanking::Override(DownloadProtocol::Usenet),
        );
        assert_eq!(override_usenet[0].title, "Movie.Usenet.720p");

        // Rejected Usenet never outranks accepted Torrent even under Global Override
        let mut fallback_to_torrent = vec![
            sample_release("Movie.Usenet.Rejected", DownloadProtocol::Usenet, None),
            sample_release("Movie.Torrent.Accepted", DownloadProtocol::Torrent, Some(10)),
        ];
        fallback_to_torrent[0].accepted = false;
        sort_evaluated_releases(
            &mut fallback_to_torrent,
            &fl_map,
            None,
            None,
            ProtocolRanking::Override(DownloadProtocol::Usenet),
        );
        assert_eq!(fallback_to_torrent[0].title, "Movie.Torrent.Accepted");
    }

    #[test]
    fn build_search_query_params_handles_daily_scene_and_anime_episodes() {
        let now = Utc::now().fixed_offset();
        let make_item = |title: &str, media_type: &str| media_items::Model {
            id: 1,
            media_type: media_type.to_string(),
            title: title.to_string(),
            sort_title: title.to_string(),
            year: Some(2024),
            overview: None,
            status: "continuing".to_string(),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            tmdb_rating: None,
            tmdb_votes: None,
            imdb_rating: None,
            imdb_votes: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            last_metadata_sync_at: None,
            metadata_refresh_failed_at: None,
            created_at: now,
            updated_at: now,
        };
        let ep = episodes::Model {
            id: 10,
            media_item_id: 1,
            season_id: 1,
            season_number: 1,
            episode_number: 13,
            absolute_number: Some(13),
            scene_season_number: Some(2),
            scene_episode_number: Some(1),
            scene_absolute_number: Some(14),
            title: None,
            overview: None,
            air_date: Some("2026-03-15".to_string()),
            air_timestamp: None,
            runtime_mins: None,
        };

        // Daily show sets `air_date`
        let daily_q = build_search_query_params(
            &make_item("The Daily Show", "series"),
            &[],
            Some("daily"),
            std::slice::from_ref(&ep),
            Some(1),
            Some(13),
            true,
        );
        assert_eq!(daily_q.air_date.as_deref(), Some("2026-03-15"));
        assert!(daily_q.supplement_low_yield);

        // Anime uses scene S/E and prefers `scene_absolute_number`
        let anime_q = build_search_query_params(
            &make_item("Offset Anime", "anime"),
            &[],
            Some("anime"),
            std::slice::from_ref(&ep),
            Some(1),
            Some(13),
            false,
        );
        assert_eq!(anime_q.season, Some(2));
        assert_eq!(anime_q.episode, Some(1));
        assert_eq!(anime_q.absolute_episode, Some(14));
        assert_eq!(anime_q.air_date, None);
        assert!(!anime_q.supplement_low_yield);
    }

    #[test]
    fn sort_evaluated_releases_prefers_season_packs_for_full_series_and_full_season_only() {
        let fl_map = HashMap::new();
        let make_pair = || {
            let mut single = sample_release("Show.S01E01.1080p", DownloadProtocol::Torrent, Some(200));
            single.custom_format_score = 250;
            single.is_season_pack = false;

            let mut pack = sample_release("Show.S01.1080p", DownloadProtocol::Torrent, Some(20));
            pack.custom_format_score = 100;
            pack.is_season_pack = true;
            vec![single, pack]
        };

        // Whole-series search (season: None, episode: None) prefers season packs first
        let mut series_search = make_pair();
        sort_evaluated_releases(
            &mut series_search,
            &fl_map,
            None,
            None,
            ProtocolRanking::None,
        );
        assert!(series_search[0].is_season_pack);

        // Full-season search (season: Some(1), episode: None) prefers season packs first
        let mut season_search = make_pair();
        sort_evaluated_releases(
            &mut season_search,
            &fl_map,
            Some(1),
            None,
            ProtocolRanking::None,
        );
        assert!(season_search[0].is_season_pack);

        // Single-episode search (season: Some(1), episode: Some(1)) does not force season pack ahead
        let mut episode_search = make_pair();
        sort_evaluated_releases(
            &mut episode_search,
            &fl_map,
            Some(1),
            Some(1),
            ProtocolRanking::None,
        );
        assert!(!episode_search[0].is_season_pack);
    }
}
