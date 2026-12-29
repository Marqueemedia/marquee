//! Concurrent indexer querying, release evaluation, and fallback text-search merging.
//!
//! Owns `query_eligible_indexers`, `evaluate_target_release`, and `run_fallback_text_search`.
//! Does *not* own context preloading (`target_search::context`) or top-level orchestration
//! (`target_search::mod`).
//! Invariants: limits concurrent indexer queries to 6, redacts secrets/URLs, and skips
//! telemetry writes when `persist_telemetry == false`.

use std::collections::HashSet;
use std::time::Instant;

use futures::future::join_all;
use marquee_db::entities::indexers;
use marquee_domain::parser::parse_release_name;
use marquee_domain::{FreeleechMode, IndexerId, MediaType};
use marquee_integrations::http::{
    redact_secrets_in_text, redact_url_secrets, redact_urls_in_text,
};
use marquee_integrations::indexers::{IndexerClient, RawRelease, SearchQueryParams};

use super::TargetEvalEnv;
use crate::acquisition::search::evaluate::{TargetReleaseEvalInput, evaluate_release_for_target};
use crate::acquisition::search::matching::{
    looks_like_tv_release, match_release_to_item_episodes, release_external_id_matches,
    release_title_and_year_matches_item,
};
use crate::acquisition::search::{EvaluatedReleaseView, IndexerSearchTelemetry};
use crate::acquisition::{AcquisitionService, classify_indexer_error};

impl AcquisitionService {
    pub(super) async fn query_eligible_indexers<'a>(
        &self,
        eligible_indexers: &'a [indexers::Model],
        query_params: &SearchQueryParams,
        target_media_type: Option<MediaType>,
        persist_telemetry: bool,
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
                        let cached_caps = self.resolve_indexer_caps(idx_row, &c).await;
                        if let Some(ref caps) = cached_caps {
                            let unsupported_movie = target_media_type == Some(MediaType::Movie)
                                && !caps.supports_movies
                                && !caps.supports_search;
                            let unsupported_tv = matches!(
                                target_media_type,
                                Some(MediaType::Series | MediaType::Anime)
                            ) && !caps.supports_tv
                                && !caps.supports_search;
                            if unsupported_movie || unsupported_tv {
                                let label = if unsupported_movie {
                                    "movie"
                                } else {
                                    "TV/anime"
                                };
                                return (
                                    Vec::new(),
                                    None,
                                    IndexerSearchTelemetry {
                                        indexer_id: IndexerId::new(idx_row.id),
                                        indexer_name: idx_row.name.clone(),
                                        status: "skipped".to_string(),
                                        result_count: 0,
                                        latency_ms: 0,
                                        error: Some(format!(
                                            "Skipped: indexer capabilities do not support {label} search"
                                        )),
                                    },
                                );
                            }
                        }
                        c.with_capabilities(cached_caps)
                    }
                    Err(err) => {
                        let msg = redact_secrets_in_text(&err.to_string());
                        if persist_telemetry {
                            self.record_indexer_outcome(
                                idx_row.id,
                                false,
                                0,
                                Some(msg.clone()),
                                None,
                                true,
                            )
                            .await;
                        }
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
                        if persist_telemetry {
                            self.record_indexer_outcome(
                                idx_row.id, true, latency, None, None, false,
                            )
                            .await;
                        }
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
                        let msg = redact_secrets_in_text(&err.to_string());
                        if persist_telemetry {
                            self.record_indexer_outcome(
                                idx_row.id,
                                false,
                                latency,
                                Some(msg.clone()),
                                retry_after,
                                is_local,
                            )
                            .await;
                        }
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

    pub(super) async fn evaluate_target_release(
        &self,
        idx_row: &indexers::Model,
        rel: RawRelease,
        env: &TargetEvalEnv<'_>,
    ) -> EvaluatedReleaseView {
        let is_blocklisted = env
            .blocklist
            .is_blocked(rel.protocol, &rel.title, rel.info_hash.as_deref());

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

        let fl_mode = env
            .prefer_freeleech_map
            .get(&idx_row.id)
            .copied()
            .unwrap_or(FreeleechMode::None);
        let skip_upgrade_for_unmapped =
            env.ctx.item.media_type != "movie" && matched_eps.is_empty();
        let eval_out = evaluate_release_for_target(&TargetReleaseEvalInput {
            release_title: &rel.title,
            parsed: &pre_parsed,
            protocol: rel.protocol,
            size_bytes: rel.size_bytes,
            seeders: rel.seeders,
            info_hash: rel.info_hash.as_deref(),
            is_freeleech: rel.is_freeleech,
            flags: &rel.flags,
            indexer_id: Some(IndexerId::new(idx_row.id)),
            indexer_min_seeders: idx_row.minimum_seeders,
            indexer_freeleech_mode: fl_mode,
            is_blocklisted,
            item: &env.ctx.item,
            target: &env.ctx.target,
            tag_ids: &env.ctx.tag_ids,
            target_media_type: env.target_media_type,
            matched_ep_ids: &matched_eps,
            ep_runtime_by_id: &env.ep_runtime_by_id,
            existing_files: if env.force_replace {
                &[]
            } else {
                &env.ctx.existing_files
            },
            file_ep_map: &env.ctx.file_ep_map,
            target_ep_mon: &env.ctx.target_ep_mon,
            profile: env.profile,
            ruleset: env.ruleset,
            delay_profile: env.active_delay_profile.as_ref(),
            bad_groups: &env.bad_groups,
            seadex_entry: env.seadex_entry.as_ref(),
            seadex_best_bonus: env.seadex_best_bonus,
            seadex_preferred_bonus: env.seadex_preferred_bonus,
            is_mapped_anime: env.is_mapped_anime,
            is_daily_series: env
                .ctx
                .series_type
                .as_deref()
                .is_some_and(|st| st.eq_ignore_ascii_case("daily")),
            propers_repacks_policy: env.propers_repacks_policy,
            require_profile: false,
        });
        let eval = eval_out.eval;
        let mut reasons = eval_out.rejections;
        let is_upgrade_candidate = if skip_upgrade_for_unmapped {
            false
        } else {
            eval_out.is_upgrade
        };

        let ext_id_match =
            release_external_id_matches(&env.item_ext_ids, &rel, &env.ctx.item.media_type);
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

        reasons.append(&mut ep_reasons);

        if env.interactive
            && idx_row.protocol == "newznab"
            && let Some(max_days) = idx_row.retention_days.filter(|&d| d > 0)
            && rel.age_hours.is_some_and(|h| h > f64::from(max_days) * 24.0)
        {
            reasons.push(format!("Exceeds indexer retention limit ({max_days} days)"));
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
            guid: redact_urls_in_text(&redact_secrets_in_text(&rel.guid)),
            title: rel.title,
            download_url: rel.download_url,
            download_url_redacted,
            info_url: rel.info_url.as_deref().map(redact_url_secrets),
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
            preferred_size_delta_tenths: eval.preferred_size_delta_tenths,
            accepted,
            rejection_reasons: reasons,
            is_blocklisted,
            is_upgrade: is_upgrade_candidate,
            matched_episode_ids: matched_eps,
            is_season_pack,
            revision: (eval.parsed.revision.real, eval.parsed.revision.version),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn run_fallback_text_search(
        &self,
        eligible_indexers: &[indexers::Model],
        params: &SearchQueryParams,
        eval_env: &TargetEvalEnv<'_>,
        seen_hits: &mut HashSet<(i64, String)>,
        seen_hashes: &mut HashSet<(i64, String)>,
        evaluated: &mut Vec<EvaluatedReleaseView>,
        indexer_errors: &mut Vec<String>,
        indexer_telemetry: &mut Vec<IndexerSearchTelemetry>,
        persist_telemetry: bool,
    ) -> bool {
        let (extra_hits, extra_errors, extra_telemetry) = self
            .query_eligible_indexers(
                eligible_indexers,
                params,
                eval_env.target_media_type,
                persist_telemetry,
            )
            .await;
        indexer_errors.extend(extra_errors);
        for extra in extra_telemetry {
            if let Some(existing) = indexer_telemetry
                .iter_mut()
                .find(|t| t.indexer_id == extra.indexer_id)
            {
                existing.result_count = existing.result_count.saturating_add(extra.result_count);
                existing.latency_ms = existing.latency_ms.saturating_add(extra.latency_ms);
                if existing.status != "ok" && extra.status == "ok" {
                    existing.status = "ok".to_string();
                    existing.error = None;
                }
            } else {
                indexer_telemetry.push(extra);
            }
        }
        let mut added_any = false;
        for (idx_row, rel) in extra_hits {
            let hash_dup = rel.info_hash.as_deref().is_some_and(|h| {
                let norm = h.trim().to_ascii_lowercase();
                !norm.is_empty() && seen_hashes.contains(&(idx_row.id, norm))
            });
            if hash_dup || !seen_hits.insert((idx_row.id, rel.guid.clone())) {
                continue;
            }
            if let Some(ref h) = rel.info_hash {
                let norm = h.trim().to_ascii_lowercase();
                if !norm.is_empty() {
                    seen_hashes.insert((idx_row.id, norm));
                }
            }
            added_any = true;
            evaluated.push(self.evaluate_target_release(idx_row, rel, eval_env).await);
        }
        added_any
    }
}
