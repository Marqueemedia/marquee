//! Interactive and automatic indexer search orchestration for `version_targets`.
//!
//! Owns `search_target*`, `TargetSearchContext`, `TargetEvalEnv`, and fallback search dispatch.
//! Delegates context preloading to `target_search::context` and indexer querying/evaluation to
//! `target_search::execute`. Does *not* own release scoring (`evaluate`), sorting (`query_and_rank`),
//! or automatic grabbing (`auto_sweep`).
//! Invariant: all indexer HTTP calls run outside DB write transactions; disables
//! `supplement_low_yield` on fallback language/edition text searches.

mod context;
mod execute;

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use marquee_db::entities::{download_blocklist, episodes, indexers, media_external_ids, media_files, media_items, version_targets};
use marquee_domain::quality::{CompiledRuleset, QualityProfile, effective_profile_for_target_language};
use marquee_domain::{DownloadProtocol, FreeleechMode, MediaType, PropersRepacksPolicy, QualityProfileId, TagId, VersionTargetId};
use marquee_integrations::indexers::{SearchQueryParams, sanitize_indexer_search_query};

fn clear_media_ids(params: &mut SearchQueryParams) {
    params.imdb_id = None;
    params.tmdb_id = None;
    params.tvdb_id = None;
    params.anidb_id = None;
    params.anilist_id = None;
}

fn ok_fallback_indexers(
    eligible_indexers: &[indexers::Model],
    telemetry: &[IndexerSearchTelemetry],
) -> Vec<indexers::Model> {
    let ok_ids: HashSet<i64> = telemetry
        .iter()
        .filter(|t| t.status == "ok")
        .map(|t| t.indexer_id.as_i64())
        .collect();
    eligible_indexers
        .iter()
        .filter(|idx| ok_ids.contains(&idx.id))
        .cloned()
        .collect()
}

use super::matching::ItemExternalIds;
use super::query_and_rank::{ProtocolRanking, build_search_query_params, sort_evaluated_releases};
use super::{IndexerSearchTelemetry, TargetSearchResult, parse_protocol_preference};
use crate::acquisition::AcquisitionService;
use crate::acquisition::grab::select_delay_profile_for_media_type;
use crate::error::CoreError;
use crate::quality::{DelayProfileView, PreferredProtocol};
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

pub(super) struct TargetSearchContext {
    pub(super) target: version_targets::Model,
    pub(super) item: media_items::Model,
    pub(super) series_type: Option<String>,
    pub(super) aliases: Vec<String>,
    pub(super) ext_ids: Vec<media_external_ids::Model>,
    pub(super) tag_ids: Vec<TagId>,
    pub(super) existing_files: Vec<media_files::Model>,
    pub(super) file_ep_map: HashMap<i64, Vec<i64>>,
    pub(super) item_episodes: Vec<episodes::Model>,
    pub(super) target_ep_mon: HashMap<i64, bool>,
    pub(super) blocklist_rows: Vec<download_blocklist::Model>,
    pub(super) eligible_indexers: Vec<indexers::Model>,
    pub(super) skipped_telemetry: Vec<IndexerSearchTelemetry>,
}

pub(super) struct TargetEvalEnv<'a> {
    pub(super) ctx: &'a TargetSearchContext,
    pub(super) profile: Option<&'a QualityProfile>,
    pub(super) ruleset: &'a CompiledRuleset,
    pub(super) item_ext_ids: ItemExternalIds,
    pub(super) blocklist: crate::acquisition::history::BlocklistMatcher,
    pub(super) ep_by_id: HashMap<i64, &'a episodes::Model>,
    pub(super) ep_runtime_by_id: HashMap<i64, i32>,
    pub(super) prefer_freeleech_map: HashMap<i64, FreeleechMode>,
    pub(super) bad_groups: Vec<String>,
    pub(super) seadex_entry: Option<marquee_integrations::quality_sync::SeaDexEntry>,
    pub(super) is_mapped_anime: bool,
    pub(super) seadex_best_bonus: Option<i32>,
    pub(super) seadex_preferred_bonus: Option<i32>,
    pub(super) propers_repacks_policy: PropersRepacksPolicy,
    pub(super) active_delay_profile: Option<DelayProfileView>,
    pub(super) target_media_type: Option<MediaType>,
    pub(super) season: Option<i32>,
    pub(super) episode: Option<i32>,
    pub(super) interactive: bool,
    pub(super) is_custom_query: bool,
    pub(super) force_replace: bool,
}

impl AcquisitionService {
    /// Queries enabled indexers for `target_id` and persists per-indexer telemetry/backoff state.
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

    /// Read-only variant of [`Self::search_target`] for HTTP `GET` handlers (e.g. `GET /api/v3/release`).
    /// Never writes indexer telemetry/backoff rows to the database.
    pub async fn search_target_read_only(
        &self,
        target_id: VersionTargetId,
        season: Option<i32>,
        episode: Option<i32>,
        interactive: bool,
    ) -> Result<TargetSearchResult, CoreError> {
        self.search_target_with_query_inner(
            target_id,
            season,
            episode,
            interactive,
            None,
            false,
            false,
        )
        .await
    }

    pub(crate) async fn search_target_with_force(
        &self,
        target_id: VersionTargetId,
        season: Option<i32>,
        episode: Option<i32>,
        interactive: bool,
        force_replace: bool,
    ) -> Result<TargetSearchResult, CoreError> {
        self.search_target_with_query_inner(
            target_id,
            season,
            episode,
            interactive,
            None,
            true,
            force_replace,
        )
        .await
    }

    /// Queries enabled indexers for `target_id` (optionally scoped to a season, episode, or
    /// custom query string), ranks candidates against the target's quality profile and custom
    /// formats, and persists indexer outcome telemetry.
    pub async fn search_target_with_query(
        &self,
        target_id: VersionTargetId,
        season: Option<i32>,
        episode: Option<i32>,
        interactive: bool,
        query_override: Option<&str>,
    ) -> Result<TargetSearchResult, CoreError> {
        self.search_target_with_query_inner(
            target_id,
            season,
            episode,
            interactive,
            query_override,
            true,
            false,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn search_target_with_query_inner(
        &self,
        target_id: VersionTargetId,
        season: Option<i32>,
        episode: Option<i32>,
        interactive: bool,
        query_override: Option<&str>,
        persist_telemetry: bool,
        force_replace: bool,
    ) -> Result<TargetSearchResult, CoreError> {
        if episode.is_some() && season.is_none() {
            return Err(CoreError::validation(
                "season is required when episode is specified",
                Some("season"),
            ));
        }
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
        let target_modifiers = marquee_domain::parser::build_target_search_terms(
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
            } else if let Some(ref air_date) = query_params.air_date {
                parts.push(air_date.replace('-', " "));
            } else if let Some(s) = query_params.season {
                if let Some(e) = query_params.episode {
                    parts.push(format!("S{:02}E{:02}", s.max(0), e.max(0)));
                } else {
                    parts.push(format!("S{:02}", s.max(0)));
                }
            } else if let Some(abs_ep) = query_params.absolute_episode.filter(|&a| a > 0) {
                parts.push(format!("{abs_ep:02}"));
            }
            parts.push(mods.clone());
            parts.join(" ")
        });
        if let Some(ref q) = custom_query {
            query_params.query = Some(q.clone());
            query_params.raw_query = true;
            query_params.supplement_low_yield = false;
            clear_media_ids(&mut query_params);
            query_params.season = None;
            query_params.episode = None;
            query_params.air_date = None;
            query_params.absolute_episode = None;
        }
        let mut query_used = custom_query
            .clone()
            .unwrap_or_else(|| ctx.item.title.clone());
        let target_media_type = ctx.item.media_type.parse::<MediaType>().ok();

        let (raw_hits, mut indexer_errors, mut indexer_telemetry) = self
            .query_eligible_indexers(
                &ctx.eligible_indexers,
                &query_params,
                target_media_type,
                persist_telemetry,
            )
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
        let delay_profiles = self.quality.list_delay_profiles().await.unwrap_or_default();
        let active_delay_profile = select_delay_profile_for_media_type(
            &delay_profiles,
            &ctx.tag_ids,
            target_media_type,
        )
        .cloned();
        let protocol_ranking = match global_protocol_override {
            Some(pref) => ProtocolRanking::Override(pref),
            None => match active_delay_profile
                .as_ref()
                .map(|dp| dp.preferred_protocol)
            {
                Some(PreferredProtocol::Usenet) => {
                    ProtocolRanking::Tiebreaker(DownloadProtocol::Usenet)
                }
                Some(PreferredProtocol::Torrent) => {
                    ProtocolRanking::Tiebreaker(DownloadProtocol::Torrent)
                }
                _ => ProtocolRanking::None,
            },
        };
        let (is_mapped_anime, seadex_entry) = self
            .resolve_anime_and_seadex_for_item(&ctx.item, Some(&ctx.ext_ids), auto_cfg.seadex_enabled)
            .await;

        let eval_env = TargetEvalEnv {
            ctx: &ctx,
            profile: profile.as_ref(),
            ruleset: &ruleset,
            item_ext_ids: ItemExternalIds::from_rows(&ctx.ext_ids),
            blocklist: crate::acquisition::history::BlocklistMatcher::from_rows(&ctx.blocklist_rows),
            ep_by_id: ctx.item_episodes.iter().map(|e| (e.id, e)).collect(),
            ep_runtime_by_id: ctx
                .item_episodes
                .iter()
                .filter_map(|e| e.runtime_mins.filter(|&m| m > 0).map(|m| (e.id, m)))
                .collect(),
            prefer_freeleech_map: prefer_freeleech_map.clone(),
            bad_groups: self.quality.active_bad_groups().await,
            seadex_entry,
            is_mapped_anime,
            seadex_best_bonus: Some(auto_cfg.seadex_best_bonus),
            seadex_preferred_bonus: Some(auto_cfg.seadex_preferred_bonus),
            propers_repacks_policy: auto_cfg.propers_repacks_policy,
            active_delay_profile,
            target_media_type,
            season,
            episode,
            interactive,
            is_custom_query: custom_query.is_some(),
            force_replace,
        };

        let mut evaluated = Vec::with_capacity(raw_hits.len());
        let mut seen_hits: HashSet<(i64, String)> = HashSet::with_capacity(raw_hits.len());
        let mut seen_hashes: HashSet<(i64, String)> = HashSet::new();
        for (idx_row, rel) in raw_hits {
            seen_hits.insert((idx_row.id, rel.guid.clone()));
            if let Some(ref h) = rel.info_hash {
                let norm_h = h.trim().to_ascii_lowercase();
                if !norm_h.is_empty() {
                    seen_hashes.insert((idx_row.id, norm_h));
                }
            }
            evaluated.push(self.evaluate_target_release(idx_row, rel, &eval_env).await);
        }

        if custom_query.is_none()
            && !evaluated.iter().any(|r| r.accepted)
            && let Some(ref text_q) = targeted_text_query
        {
            let fallback_indexers =
                ok_fallback_indexers(&ctx.eligible_indexers, &indexer_telemetry);
            if !fallback_indexers.is_empty() {
                let mut text_params = query_params.clone();
                text_params.query = Some(text_q.clone());
                text_params.supplement_low_yield = false;
                clear_media_ids(&mut text_params);
                if ctx.item.media_type != "movie" {
                    text_params.season = None;
                    text_params.episode = None;
                    text_params.air_date = None;
                    text_params.absolute_episode = None;
                }
                if self
                    .run_fallback_text_search(
                        &fallback_indexers,
                        &text_params,
                        &eval_env,
                        &mut seen_hits,
                        &mut seen_hashes,
                        &mut evaluated,
                        &mut indexer_errors,
                        &mut indexer_telemetry,
                        persist_telemetry,
                    )
                    .await
                {
                    query_used = sanitize_indexer_search_query(text_q);
                }
            }
        }

        const INTERACTIVE_ALIAS_MIN_ACCEPTED: usize = 5;
        if custom_query.is_none()
            && !ctx.aliases.is_empty()
            && (!evaluated.iter().any(|r| r.accepted)
                || (interactive
                    && evaluated.iter().filter(|r| r.accepted).count()
                        < INTERACTIVE_ALIAS_MIN_ACCEPTED))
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
                let fallback_indexers =
                    ok_fallback_indexers(&ctx.eligible_indexers, &indexer_telemetry);
                if fallback_indexers.is_empty() {
                    break;
                }
                let mut alias_params = query_params.clone();
                alias_params.query = Some(alias_title.clone());
                alias_params.supplement_low_yield = false;
                clear_media_ids(&mut alias_params);
                if self
                    .run_fallback_text_search(
                        &fallback_indexers,
                        &alias_params,
                        &eval_env,
                        &mut seen_hits,
                        &mut seen_hashes,
                        &mut evaluated,
                        &mut indexer_errors,
                        &mut indexer_telemetry,
                        persist_telemetry,
                    )
                    .await
                {
                    query_used = alias_title;
                }
                let accepted_now = evaluated.iter().filter(|r| r.accepted).count();
                if (!interactive && accepted_now > 0)
                    || (interactive && accepted_now >= INTERACTIVE_ALIAS_MIN_ACCEPTED)
                {
                    break;
                }
            }
        }

        let indexer_priority_map: HashMap<i64, i32> = ctx
            .eligible_indexers
            .iter()
            .map(|i| (i.id, i.priority))
            .collect();
        sort_evaluated_releases(
            &mut evaluated,
            &prefer_freeleech_map,
            &indexer_priority_map,
            season,
            episode,
            protocol_ranking,
            auto_cfg.propers_repacks_policy,
        );

        let is_movie = ctx.item.media_type == MediaType::Movie.as_str();
        self.remember_search_releases(target_id, is_movie, &evaluated)
            .await;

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
}
