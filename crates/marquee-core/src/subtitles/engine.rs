//! Subtitle pipeline orchestrator: community search, download, scrub, DP timing sync,
//! 2 MiB manual upload, delete, blocklist & replace, Media Issues remediation, backlog sweep,
//! and throttled inventory backfill.
//!
//! Owns all end-to-end I/O orchestration outside DB write transactions (`write_tx_retry`).
//! Does *not* own provider HTTP wire code (`marquee-integrations::subtitles`) or CRUD/wanted
//! reads (`providers_profiles.rs` / `assignments_queries.rs`).
//! Invariants: zero DB write transactions held across HTTP, `moviehash`, `ffmpeg`, DP alignment,
//! or disk I/O; Read-Only Safe Mode blocks every disk mutation (`403 Forbidden`); every write
//! verifies `ensure_within_root` + non-symlink target and enqueues debounced media server refresh.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use chrono::{Duration as ChronoDuration, Utc};
use futures::stream::{self, StreamExt};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use marquee_db::PgLockExt;
use marquee_db::entities::{
    anime_id_mappings, episodes, media_external_ids, media_file_episodes, media_files, media_items,
    media_subtitles, root_folders, subtitle_blocklist, subtitle_history, subtitle_providers,
    version_targets,
};
use marquee_domain::enums::{
    HearingImpairedPolicy, HiTagStyle, MediaType, QueueClass, SubtitleFormat,
    SubtitleHistoryAction, SubtitleProviderType, SubtitleSource,
};
use marquee_domain::subtitles::{
    AlignOptions, AlignmentResult, SubtitleCandidateMeta, SubtitleProfileItemRule, TimeSpan,
    align_spans, apply_alignment_to_ass, apply_alignment_to_cues, canonicalize_subtitle_language,
    compute_osdb_moviehash_reader, decode_subtitle_to_utf8, format_subtitle_sidecar_filename,
    is_subtitle_upgradeable, parse_ass_dialogue_spans, parse_srt, parse_vtt,
    sanitize_subtitle_text, score_subtitle_candidate, serialize_srt, serialize_vtt,
    subtitle_languages_match, validate_subtitle_text,
};
use marquee_domain::{JobId, LibraryId, MediaFileId, MediaItemId, UserId, VersionTargetId};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::mediainfo::{MediaInfoProber, ProbedMediaInfo};
use marquee_integrations::subtitles::{
    ProviderSubtitleHit, SubtitleProviderConfig, SubtitleProviderError, SubtitleSearchQuery,
    build_subtitle_provider, extract_audio_speech_spans, subtitle_provider_capabilities,
};

use crate::auth::AuthPrincipal;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::iam::IamService;
use crate::jobs::EnqueueJobRequest;
use crate::media_fs::{
    OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, ensure_within_root, load_media_management_config,
    normalize_rel_path, open_regular_file_nofollow, sync_parent_dir,
};
use crate::outbox::{MEDIA_SERVER_REFRESH_DEBOUNCE_SECS, OutboxDispatcher, OutboxEventInput};

use super::inventory::{
    discover_sidecar_subtitles_for_video, extract_unflagged_forced_subtitles_for_file,
    sync_media_file_subtitles_tx, write_subtitle_atomic,
};
use super::jobs::{JOB_SUBTITLE_POST_IMPORT, JOB_SUBTITLE_SYNC_TIMING};
use super::types::{
    DownloadSubtitleInput, EffectiveSubtitleProfileView, FixSubtitleIssueInput,
    FixSubtitleIssueResult, ManualUploadSubtitleInput, MediaSubtitleView,
    SubtitleBackfillSummary, SubtitlePostImportSummary, SubtitleSearchCandidateView,
    SubtitleSweepSummary, SubtitleWantedQuery, SyncSubtitleResult,
};
use super::SubtitleService;

/// Maximum allowed raw payload size for manual subtitle uploads (2 MiB).
pub const MAX_MANUAL_SUBTITLE_UPLOAD_BYTES: usize = 2 * 1024 * 1024;
const MAX_LOCAL_SUBTITLE_READ_BYTES: u64 = 16 * 1024 * 1024;
const DEFAULT_USER_AGENT: &str = concat!("Marquee v", env!("CARGO_PKG_VERSION"));
const PROVIDER_SEARCH_CONCURRENCY: usize = 4;

/// Char-boundary-safe truncation for PostgreSQL `VARCHAR(N)` columns.
fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect()
    }
}

struct FileSubtitleContext {
    file: media_files::Model,
    target: version_targets::Model,
    item: media_items::Model,
    root_path: PathBuf,
    target_dir: PathBuf,
    video_abs: PathBuf,
    episode: Option<episodes::Model>,
    imdb_id: Option<String>,
    tmdb_id: Option<i64>,
    tvdb_id: Option<i64>,
    anidb_id: Option<i64>,
    anilist_id: Option<i64>,
    probed: Option<ProbedMediaInfo>,
    primary_audio_lang: Option<String>,
    effective_profile: EffectiveSubtitleProfileView,
    existing_subs: Vec<media_subtitles::Model>,
    blocklist: HashSet<(String, String)>,
}

enum AlignRef {
    EmbeddedSrt(Vec<TimeSpan>),
    AudioVad(Vec<TimeSpan>),
}

impl SubtitleService {
    async fn require_writable_mode(&self) -> Result<(Option<(String, String)>, Option<String>), CoreError> {
        let cfg = load_media_management_config(&self.config_store).await?;
        if cfg.read_only_mode {
            return Err(CoreError::Forbidden(
                "Read-Only Safe Mode is enabled; subtitle disk modifications are blocked".to_string(),
            ));
        }
        let perms = if cfg.set_permissions {
            Some((cfg.chmod_folder, cfg.chmod_file))
        } else {
            None
        };
        Ok((perms, cfg.chown_group))
    }

    async fn resolve_file_context_read(
        &self,
        media_file_id: MediaFileId,
    ) -> Result<FileSubtitleContext, CoreError> {
        let conn = self.db.read().conn();
        let fid = media_file_id.as_i64();
        let file = media_files::Entity::find_by_id(fid)
            .one(conn)
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Media file {fid} not found")))?;
        let target = version_targets::Entity::find_by_id(file.version_target_id)
            .one(conn)
            .await?
            .ok_or_else(|| CoreError::NotFound("Owning version target not found".to_string()))?;
        let item = media_items::Entity::find_by_id(target.media_item_id)
            .one(conn)
            .await?
            .ok_or_else(|| CoreError::NotFound("Owning media item not found".to_string()))?;
        let rf = root_folders::Entity::find_by_id(target.root_folder_id)
            .one(conn)
            .await?
            .ok_or_else(|| CoreError::NotFound("Owning root folder not found".to_string()))?;

        let root_path = PathBuf::from(&rf.path);
        let target_dir = root_path.join(&target.folder_path);
        let video_abs = target_dir.join(&file.relative_path);

        let episode = if let Some(link) = media_file_episodes::Entity::find()
            .filter(media_file_episodes::Column::MediaFileId.eq(fid))
            .order_by_asc(media_file_episodes::Column::EpisodeId)
            .one(conn)
            .await?
        {
            episodes::Entity::find_by_id(link.episode_id)
                .one(conn)
                .await?
        } else {
            None
        };

        let ext_ids = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::MediaItemId.eq(item.id))
            .all(conn)
            .await?;
        let mut imdb_id = None;
        let mut tmdb_id = None;
        let mut tvdb_id = None;
        for row in ext_ids {
            match row.provider.as_str() {
                "imdb" => imdb_id = Some(row.external_id),
                "tmdb" => tmdb_id = row.external_id.parse::<i64>().ok(),
                "tvdb" => tvdb_id = row.external_id.parse::<i64>().ok(),
                _ => {}
            }
        }

        let mut anidb_id = None;
        let mut anilist_id = None;
        if let Some(tid) = tmdb_id
            && let Some(m) = anime_id_mappings::Entity::find()
                .filter(anime_id_mappings::Column::TmdbId.eq(tid as i32))
                .one(conn)
                .await?
        {
            anidb_id = m.anidb_id.map(i64::from);
            anilist_id = m.anilist_id.map(i64::from);
        } else if let Some(tvid) = tvdb_id
            && let Some(m) = anime_id_mappings::Entity::find()
                .filter(anime_id_mappings::Column::TvdbId.eq(tvid as i32))
                .one(conn)
                .await?
        {
            anidb_id = m.anidb_id.map(i64::from);
            anilist_id = m.anilist_id.map(i64::from);
        }

        let probed = file
            .media_info_json
            .as_deref()
            .and_then(|j| serde_json::from_str::<ProbedMediaInfo>(j).ok());
        let primary_audio_lang = Self::extract_primary_audio_language(&file);
        let effective_profile = Self::resolve_effective_profile_conn(
            conn,
            target.library_id,
            target.media_item_id,
            target.id,
        )
        .await?;
        let existing_subs = media_subtitles::Entity::find()
            .filter(media_subtitles::Column::MediaFileId.eq(fid))
            .order_by_asc(media_subtitles::Column::Id)
            .all(conn)
            .await?;
        let blocklist: HashSet<(String, String)> = subtitle_blocklist::Entity::find()
            .filter(subtitle_blocklist::Column::MediaFileId.eq(fid))
            .all(conn)
            .await?
            .into_iter()
            .map(|b| (b.provider_type, b.provider_sub_id))
            .collect();

        Ok(FileSubtitleContext {
            file,
            target,
            item,
            root_path,
            target_dir,
            video_abs,
            episode,
            imdb_id,
            tmdb_id,
            tvdb_id,
            anidb_id,
            anilist_id,
            probed,
            primary_audio_lang,
            effective_profile,
            existing_subs,
            blocklist,
        })
    }

    fn build_provider_config(
        &self,
        row: &subtitle_providers::Model,
        provider_type: SubtitleProviderType,
    ) -> Result<SubtitleProviderConfig, CoreError> {
        let secrets = self.decrypt_provider_secrets(row)?;
        Ok(SubtitleProviderConfig {
            provider_type,
            base_url: row.base_url.clone(),
            api_key: secrets.api_key.map(Into::into),
            username: Self::provider_username(row),
            password: secrets.password.map(Into::into),
            allow_insecure_tls: row.allow_insecure_tls,
            explicit_proxy: None,
            user_agent: DEFAULT_USER_AGENT.to_string(),
        })
    }

    async fn record_provider_outcome(&self, provider_id: i64, err: Option<&SubtitleProviderError>) {
        let now = Utc::now().fixed_offset();
        let (is_ok, is_quota, is_rate, quota_rem, quota_reset, backoff_secs, err_msg) = match err {
            None => (true, false, false, None, None, None, None),
            Some(SubtitleProviderError::QuotaExhausted { reset_at, remaining }) => (
                false,
                true,
                false,
                Some(remaining.unwrap_or(0)),
                reset_at.map(|d| d.fixed_offset()),
                None,
                Some("Daily subtitle download quota exhausted".to_string()),
            ),
            Some(SubtitleProviderError::RateLimited { retry_after_secs }) => (
                false,
                false,
                true,
                None,
                None,
                Some(*retry_after_secs),
                Some(format!("Rate limited (retry after {retry_after_secs}s)")),
            ),
            Some(other) => (
                false,
                false,
                false,
                None,
                None,
                None,
                Some(redact_secrets_in_text(&other.to_string())),
            ),
        };
        let _ = self
            .db
            .write_tx_retry(|tx| {
                let err_msg = err_msg.clone();
                Box::pin(async move {
                    let Some(row) = subtitle_providers::Entity::find_by_id(provider_id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Ok::<_, CoreError>(());
                    };
                    let prev_failures = row.consecutive_failures;
                    let mut am: subtitle_providers::ActiveModel = row.into();
                    if is_ok {
                        am.consecutive_failures = Set(0);
                        am.backoff_until = Set(None);
                        am.last_error = Set(None);
                    } else if is_quota {
                        am.quota_remaining = Set(quota_rem);
                        am.quota_reset_at = Set(quota_reset);
                        am.backoff_until = Set(Some(
                            quota_reset.unwrap_or_else(|| (Utc::now() + ChronoDuration::hours(6)).fixed_offset()),
                        ));
                        am.last_error = Set(err_msg);
                    } else if is_rate {
                        let secs = backoff_secs.unwrap_or(60).clamp(15, 3600) as i64;
                        am.backoff_until = Set(Some((Utc::now() + ChronoDuration::seconds(secs)).fixed_offset()));
                        am.last_error = Set(err_msg);
                    } else {
                        let failures = prev_failures.saturating_add(1);
                        let backoff_s = (60_i64.saturating_mul(1_i64 << failures.min(8))).min(21_600);
                        am.consecutive_failures = Set(failures);
                        am.backoff_until =
                            Set(Some((Utc::now() + ChronoDuration::seconds(backoff_s)).fixed_offset()));
                        am.last_error = Set(err_msg);
                    }
                    am.updated_at = Set(now);
                    am.update(tx).await?;
                    Ok(())
                })
            })
            .await;
    }

    async fn record_provider_quota(
        &self,
        provider_id: i64,
        remaining: Option<i32>,
        reset_at: Option<chrono::DateTime<Utc>>,
    ) {
        if remaining.is_none() && reset_at.is_none() {
            return;
        }
        let now = Utc::now().fixed_offset();
        let _ = self
            .db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    let Some(row) = subtitle_providers::Entity::find_by_id(provider_id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Ok::<_, CoreError>(());
                    };
                    let mut am: subtitle_providers::ActiveModel = row.into();
                    if let Some(r) = remaining {
                        am.quota_remaining = Set(Some(r));
                    }
                    if let Some(dt) = reset_at {
                        am.quota_reset_at = Set(Some(dt.fixed_offset()));
                    }
                    am.updated_at = Set(now);
                    am.update(tx).await?;
                    Ok(())
                })
            })
            .await;
    }

    async fn compute_moviehash_blocking(
        root_path: PathBuf,
        video_abs: PathBuf,
    ) -> (Option<String>, Option<u64>) {
        tokio::task::spawn_blocking(move || {
            let Ok(safe) = ensure_within_root(&root_path, &video_abs) else {
                return (None, None);
            };
            let Ok(mut f) = open_regular_file_nofollow(&safe) else {
                return (None, None);
            };
            let Ok(meta) = f.metadata() else {
                return (None, None);
            };
            let size = meta.len();
            let hash = compute_osdb_moviehash_reader(&mut f, size).ok().flatten();
            (hash, Some(size))
        })
        .await
        .unwrap_or((None, None))
    }

    /// Runs interactive community search across enabled, non-backed-off subtitle providers and
    /// scores every non-blocklisted hit deterministically against `media_file_id`.
    pub async fn interactive_search(
        &self,
        media_file_id: MediaFileId,
        language: Option<String>,
        forced: bool,
    ) -> Result<Vec<SubtitleSearchCandidateView>, CoreError> {
        let ctx = self.resolve_file_context_read(media_file_id).await?;
        let media_type = MediaType::from_str(&ctx.item.media_type).unwrap_or(MediaType::Movie);
        let requested_langs: Vec<String> = if let Some(ref l) = language {
            let canon = canonicalize_subtitle_language(l).ok_or_else(|| {
                CoreError::validation(format!("Invalid subtitle language '{l}'"), Some("language"))
            })?;
            vec![canon]
        } else if let Some(ref p) = ctx.effective_profile.profile {
            let mut set = BTreeSet::new();
            for item in &p.items {
                set.insert(item.language.clone());
            }
            set.into_iter().collect()
        } else {
            vec!["en".to_string()]
        };

        let now = Utc::now();
        let active_providers: Vec<(subtitle_providers::Model, SubtitleProviderType)> =
            subtitle_providers::Entity::find()
                .filter(subtitle_providers::Column::Enabled.eq(true))
                .order_by_asc(subtitle_providers::Column::Priority)
                .order_by_asc(subtitle_providers::Column::Id)
                .all(self.db.read().conn())
                .await?
                .into_iter()
                .filter_map(|p| {
                    let pt = SubtitleProviderType::from_str(&p.provider_type).ok()?;
                    let caps = subtitle_provider_capabilities(pt);
                    let supports_type = match media_type {
                        MediaType::Movie => caps.supports_movies,
                        MediaType::Series => caps.supports_tv,
                        MediaType::Anime => caps.supports_anime,
                    };
                    if !supports_type || (forced && !caps.supports_forced) {
                        return None;
                    }
                    if let Some(allowed) = caps.restricted_languages
                        && !requested_langs
                            .iter()
                            .any(|wl| allowed.iter().any(|al| subtitle_languages_match(wl, al)))
                    {
                        return None;
                    }
                    let in_backoff = p
                        .backoff_until
                        .is_some_and(|b| b.with_timezone(&Utc) > now);
                    let quota_empty = p.quota_remaining == Some(0)
                        && p.quota_reset_at
                            .map(|r| r.with_timezone(&Utc) > now)
                            .unwrap_or(true);
                    (!in_backoff && !quota_empty).then_some((p, pt))
                })
                .collect();

        if active_providers.is_empty() {
            return Ok(Vec::new());
        }

        let (moviehash, file_size_bytes) =
            Self::compute_moviehash_blocking(ctx.root_path.clone(), ctx.video_abs.clone()).await;
        let query = SubtitleSearchQuery {
            media_type: Some(media_type),
            title: ctx.item.title.clone(),
            year: ctx.item.year,
            imdb_id: ctx.imdb_id.clone(),
            tmdb_id: ctx.tmdb_id,
            tvdb_id: ctx.tvdb_id,
            anidb_id: ctx.anidb_id,
            anilist_id: ctx.anilist_id,
            season: ctx
                .episode
                .as_ref()
                .and_then(|e| u32::try_from(e.season_number).ok()),
            episode: ctx
                .episode
                .as_ref()
                .and_then(|e| u32::try_from(e.episode_number).ok()),
            file_name: Path::new(&ctx.file.relative_path)
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string),
            moviehash,
            file_size_bytes,
            languages: requested_langs.clone(),
            forced,
            hearing_impaired: HearingImpairedPolicy::Any,
        };

        let results: Vec<(i64, Result<Vec<ProviderSubtitleHit>, SubtitleProviderError>)> =
            stream::iter(active_providers.into_iter().map(|(row, pt)| {
                let query = query.clone();
                let svc = self.clone();
                async move {
                    let cfg = match svc.build_provider_config(&row, pt) {
                        Ok(c) => c,
                        Err(e) => {
                            return (
                                row.id,
                                Err(SubtitleProviderError::InvalidConfig(e.to_string())),
                            );
                        }
                    };
                    let provider = match build_subtitle_provider(
                        cfg,
                        svc.http_factory.clone(),
                        svc.http_resilience.clone(),
                    ) {
                        Ok(p) => p,
                        Err(e) => return (row.id, Err(e)),
                    };
                    let res = provider.search(&query).await;
                    (row.id, res)
                }
            }))
            .buffer_unordered(PROVIDER_SEARCH_CONCURRENCY)
            .collect()
            .await;

        let mut raw_hits = Vec::new();
        for (pid, res) in results {
            match res {
                Ok(hits) => {
                    self.record_provider_outcome(pid, None).await;
                    raw_hits.extend(hits);
                }
                Err(err) => {
                    self.record_provider_outcome(pid, Some(&err)).await;
                }
            }
        }

        let target_ctx = marquee_domain::subtitles::SubtitleTargetContext {
            media_type,
            file_name: Path::new(&ctx.file.relative_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&ctx.file.relative_path)
                .to_string(),
            season: query.season,
            episode: query.episode,
            primary_audio_language: ctx.primary_audio_lang.clone(),
            edition: ctx.file.edition.clone(),
            quality_source: ctx.file.quality_source.clone(),
            release_group: ctx.file.release_group.clone(),
            resolution: ctx.file.resolution.clone(),
            video_codec: ctx.file.video_codec.clone(),
        };
        let strip_sdh = ctx
            .effective_profile
            .profile
            .as_ref()
            .is_some_and(|p| p.strip_sdh_when_standard);

        let mut out = Vec::new();
        for hit in raw_hits {
            if ctx
                .blocklist
                .contains(&(hit.provider_type.as_str().to_string(), hit.provider_sub_id.clone()))
            {
                continue;
            }
            let rule = ctx
                .effective_profile
                .profile
                .as_ref()
                .and_then(|p| {
                    p.items.iter().find(|i| {
                        i.forced == hit.forced && subtitle_languages_match(&i.language, &hit.language)
                    })
                })
                .map(|i| SubtitleProfileItemRule {
                    language: i.language.clone(),
                    forced: i.forced,
                    hearing_impaired: i.hearing_impaired,
                    only_when_audio_mismatch: i.only_when_audio_mismatch,
                    min_score: i.min_score,
                })
                .unwrap_or(SubtitleProfileItemRule {
                    language: hit.language.clone(),
                    forced: hit.forced,
                    hearing_impaired: HearingImpairedPolicy::Any,
                    only_when_audio_mismatch: false,
                    min_score: if matches!(media_type, MediaType::Movie) {
                        70
                    } else {
                        80
                    },
                });
            let meta = SubtitleCandidateMeta {
                language: hit.language.clone(),
                release_name: hit.release_name.clone(),
                forced: hit.forced,
                hearing_impaired: hit.hearing_impaired,
                moviehash_match: hit.moviehash_match,
                matched_by_id: hit.matched_by_id,
                season: hit.season,
                episode: hit.episode,
            };
            let Some(scored) = score_subtitle_candidate(&target_ctx, &rule, &meta, strip_sdh) else {
                continue;
            };
            out.push(SubtitleSearchCandidateView {
                provider_type: hit.provider_type,
                provider_sub_id: hit.provider_sub_id,
                language: hit.language,
                format: hit.format,
                release_name: hit.release_name,
                forced: hit.forced,
                hearing_impaired: hit.hearing_impaired,
                moviehash_match: hit.moviehash_match,
                download_token: hit.download_token,
                uploader: hit.uploader,
                download_count: hit.download_count,
                score: scored.score,
                meets_threshold: scored.meets_threshold,
                score_reasons: scored.reasons,
            });
        }

        out.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| b.moviehash_match.cmp(&a.moviehash_match))
                .then_with(|| b.download_count.unwrap_or(0).cmp(&a.download_count.unwrap_or(0)))
        });
        Ok(out)
    }

    async fn align_subtitle_to_video(
        &self,
        root_path: &Path,
        video_abs: &Path,
        probed: Option<&ProbedMediaInfo>,
        format: SubtitleFormat,
        text: &str,
        cancel: &CancellationToken,
    ) -> Result<(String, AlignmentResult, &'static str), CoreError> {
        let root_chk = root_path.to_path_buf();
        let video_chk = video_abs.to_path_buf();
        let safe_video = tokio::task::spawn_blocking(move || -> Result<PathBuf, CoreError> {
            let safe = ensure_within_root(&root_chk, &video_chk)?;
            let meta = std::fs::symlink_metadata(&safe).map_err(|e| {
                CoreError::validation(format!("Video file inaccessible: {e}"), Some("video_path"))
            })?;
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(CoreError::validation(
                    "Refusing to align subtitle against symlink or non-regular video path",
                    Some("video_path"),
                ));
            }
            Ok(safe)
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("align path check join failed: {e}")))??;

        let prober = MediaInfoProber::with_semaphore(self.ffprobe_semaphore.clone());
        // 1. Golden sub-to-sub fast path (< 50 ms): extract existing embedded text track.
        let mut align_ref: Option<AlignRef> = None;
        if let Some(info) = probed
            && let Some(golden) = info
                .subtitle_streams
                .iter()
                .find(|s| s.is_text && !s.is_forced)
            && let Ok(ref_srt) = prober
                .extract_embedded_subtitle_stream_srt(&safe_video, golden.subtitle_index)
                .await
        {
            let cues = parse_srt(&ref_srt);
            if !cues.is_empty() {
                align_ref = Some(AlignRef::EmbeddedSrt(
                    cues.into_iter()
                        .map(|c| TimeSpan {
                            start_ms: c.start_ms,
                            end_ms: c.end_ms,
                        })
                        .collect(),
                ));
            }
        }
        // 2. Audio VAD fallback via bundled ffmpeg silencedetect.
        if align_ref.is_none() {
            let audio_idx = probed
                .and_then(|p| {
                    p.audio_streams
                        .iter()
                        .find(|a| a.is_primary)
                        .or_else(|| p.audio_streams.first())
                        .map(|a| a.audio_index)
                })
                .unwrap_or(0);
            let total_duration_ms = probed
                .and_then(|p| p.runtime_secs)
                .map(|s| (s as i64).saturating_mul(1000));
            let spans = extract_audio_speech_spans(
                &prober,
                &safe_video,
                audio_idx,
                total_duration_ms,
                cancel,
            )
            .await
            .map_err(|e| {
                CoreError::External(format!(
                    "Timing sync reference unavailable: {}",
                    redact_secrets_in_text(&e.to_string())
                ))
            })?;
            align_ref = Some(AlignRef::AudioVad(spans));
        }

        let (ref_spans, method) = match align_ref.unwrap() {
            AlignRef::EmbeddedSrt(s) => (s, "embedded_sub_to_sub"),
            AlignRef::AudioVad(s) => (s, "ffmpeg_audio_vad"),
        };

        let opts = AlignOptions::default();
        let (aligned_text, alignment) = match format {
            SubtitleFormat::Srt => {
                let cues = parse_srt(text);
                let target_spans: Vec<TimeSpan> = cues
                    .iter()
                    .map(|c| TimeSpan {
                        start_ms: c.start_ms,
                        end_ms: c.end_ms,
                    })
                    .collect();
                let res = align_spans(&ref_spans, &target_spans, &opts).ok_or_else(|| {
                    CoreError::validation("Could not compute subtitle timing alignment", None::<&str>)
                })?;
                (serialize_srt(&apply_alignment_to_cues(&cues, &res), false), res)
            }
            SubtitleFormat::Vtt => {
                let cues = parse_vtt(text);
                let target_spans: Vec<TimeSpan> = cues
                    .iter()
                    .map(|c| TimeSpan {
                        start_ms: c.start_ms,
                        end_ms: c.end_ms,
                    })
                    .collect();
                let res = align_spans(&ref_spans, &target_spans, &opts).ok_or_else(|| {
                    CoreError::validation("Could not compute subtitle timing alignment", None::<&str>)
                })?;
                (serialize_vtt(&apply_alignment_to_cues(&cues, &res), false), res)
            }
            SubtitleFormat::Ass => {
                let target_spans = parse_ass_dialogue_spans(text);
                let res = align_spans(&ref_spans, &target_spans, &opts).ok_or_else(|| {
                    CoreError::validation("Could not compute subtitle timing alignment", None::<&str>)
                })?;
                (apply_alignment_to_ass(text, &res), res)
            }
            _ => {
                return Err(CoreError::validation(
                    "Timing sync only supports text subtitle formats (.srt, .vtt, .ass)",
                    Some("format"),
                ));
            }
        };

        Ok((aligned_text, alignment, method))
    }

    #[allow(clippy::too_many_arguments)]
    async fn commit_installed_sidecar(
        &self,
        ctx: &FileSubtitleContext,
        source: SubtitleSource,
        rel_path: String,
        language: String,
        format: SubtitleFormat,
        forced: bool,
        hearing_impaired: bool,
        provider_type: Option<SubtitleProviderType>,
        provider_sub_id: Option<String>,
        release_name: Option<String>,
        match_score: Option<i32>,
        is_upgradeable: bool,
        timing_synced: bool,
        was_newly_created: bool,
        history_action: SubtitleHistoryAction,
        details: serde_json::Value,
    ) -> Result<MediaSubtitleView, CoreError> {
        let now = Utc::now().fixed_offset();
        let fid = ctx.file.id;
        let vtid = ctx.target.id;
        let mid = ctx.item.id;
        let lib_id = ctx.target.library_id;
        let video_dir_str = ctx
            .video_abs
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| ctx.target_dir.to_string_lossy().to_string());
        let issue_hook = self.issue_hook.clone();
        let details_json = details.to_string();

        let release_name = release_name.map(|s| truncate_chars(&s, 512));
        let commit_res = self
            .db
            .write_tx_retry(|tx| {
                let rel_path = rel_path.clone();
                let language = language.clone();
                let provider_sub_id = provider_sub_id.clone();
                let release_name = release_name.clone();
                let video_dir_str = video_dir_str.clone();
                let details_json = details_json.clone();
                let issue_hook = issue_hook.clone();
                Box::pin(async move {
                    if media_files::Entity::find_by_id(fid).one(tx).await?.is_none() {
                        return Err(CoreError::NotFound(format!("Media file {fid} not found")));
                    }
                    let item_exists = media_items::Entity::find_by_id(mid)
                        .one(tx)
                        .await?
                        .is_some();
                    let existing = media_subtitles::Entity::find()
                        .filter(media_subtitles::Column::MediaFileId.eq(fid))
                        .filter(media_subtitles::Column::RelativePath.eq(&rel_path))
                        .one(tx)
                        .await?;
                    let saved = if let Some(row) = existing {
                        let mut am: media_subtitles::ActiveModel = row.into();
                        am.source = Set(source.as_str().to_string());
                        am.language = Set(language.clone());
                        am.format = Set(format.as_str().to_string());
                        am.forced = Set(forced);
                        am.hearing_impaired = Set(hearing_impaired);
                        am.provider_type = Set(provider_type.map(|p| p.as_str().to_string()));
                        am.provider_sub_id = Set(provider_sub_id.clone());
                        am.match_score = Set(match_score);
                        am.is_upgradeable = Set(is_upgradeable);
                        am.timing_synced = Set(timing_synced);
                        am.discovered_at = Set(now);
                        am.update(tx).await?
                    } else {
                        media_subtitles::ActiveModel {
                            media_file_id: Set(fid),
                            source: Set(source.as_str().to_string()),
                            stream_index: Set(None),
                            relative_path: Set(Some(rel_path.clone())),
                            language: Set(language.clone()),
                            format: Set(format.as_str().to_string()),
                            forced: Set(forced),
                            hearing_impaired: Set(hearing_impaired),
                            provider_type: Set(provider_type.map(|p| p.as_str().to_string())),
                            provider_sub_id: Set(provider_sub_id.clone()),
                            match_score: Set(match_score),
                            is_upgradeable: Set(is_upgradeable),
                            timing_synced: Set(timing_synced),
                            discovered_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?
                    };

                    subtitle_history::ActiveModel {
                        media_file_id: Set(Some(fid)),
                        media_item_id: Set(item_exists.then_some(mid)),
                        action: Set(history_action.as_str().to_string()),
                        language: Set(language),
                        forced: Set(forced),
                        hearing_impaired: Set(hearing_impaired),
                        provider_type: Set(provider_type.map(|p| p.as_str().to_string())),
                        provider_sub_id: Set(provider_sub_id),
                        release_name: Set(release_name),
                        match_score: Set(match_score),
                        details_json: Set(details_json),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    OutboxDispatcher::enqueue_in_tx_debounced(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                            dedup_key: Some(format!("subtitle_refresh:target:{vtid}")),
                            payload: json!({
                                "event": "import",
                                "library_id": LibraryId::new(lib_id),
                                "media_item_id": MediaItemId::new(mid),
                                "version_target_id": VersionTargetId::new(vtid),
                                "path": video_dir_str,
                            }),
                        },
                        MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                    )
                    .await?;

                    let mut hook_events = Vec::new();
                    if let Some(hook) = issue_hook {
                        hook_events.extend(
                            hook.auto_resolve_subtitle_issues_tx(
                                tx,
                                MediaFileId::new(fid),
                                VersionTargetId::new(vtid),
                                "Automatically resolved: subtitle updated",
                            )
                            .await?,
                        );
                    }
                    Ok::<_, CoreError>((saved, hook_events))
                })
            })
            .await;

        let (saved, hook_events) = match commit_res {
            Ok(v) => v,
            Err(err) => {
                // Best-effort cleanup of a newly created sidecar on any DB commit failure
                // (e.g. parent deleted, constraint violation, or PG error) so no orphan remains.
                if was_newly_created {
                    let _ = Self::remove_sidecar_file_on_disk(
                        ctx.root_path.clone(),
                        ctx.target_dir.join(&rel_path),
                    )
                    .await;
                }
                return Err(err);
            }
        };

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(mid),
            reason: "subtitle.updated".to_string(),
        });
        for ev in hook_events {
            self.events.publish(ev);
        }

        Ok(Self::map_media_subtitle_view(saved))
    }

    /// Downloads a community subtitle candidate, scrubs/normalizes encoding, optionally runs DP
    /// timing sync on non-hash matches, writes atomically inside target root, commits metadata,
    /// enqueues debounced media server refresh, and auto-resolves open `subtitle` issues.
    pub async fn download_and_install_subtitle(
        &self,
        media_file_id: MediaFileId,
        input: DownloadSubtitleInput,
        cancel: &CancellationToken,
    ) -> Result<MediaSubtitleView, CoreError> {
        let (perms, chown_group) = self.require_writable_mode().await?;
        if input.provider_sub_id.chars().count() > 2048 {
            return Err(CoreError::validation(
                "provider_sub_id must be at most 2048 characters",
                Some("provider_sub_id"),
            ));
        }
        let ctx = self.resolve_file_context_read(media_file_id).await?;
        let lang = canonicalize_subtitle_language(&input.language).ok_or_else(|| {
            CoreError::validation(
                format!("Invalid subtitle language '{}'", input.language),
                Some("language"),
            )
        })?;
        let provider_row = subtitle_providers::Entity::find()
            .filter(subtitle_providers::Column::ProviderType.eq(input.provider_type.as_str()))
            .filter(subtitle_providers::Column::Enabled.eq(true))
            .order_by_asc(subtitle_providers::Column::Priority)
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!(
                    "No enabled '{}' subtitle provider configured",
                    input.provider_type
                ))
            })?;
        let cfg = self.build_provider_config(&provider_row, input.provider_type)?;
        let provider = build_subtitle_provider(
            cfg,
            self.http_factory.clone(),
            self.http_resilience.clone(),
        )
        .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;

        let hit = ProviderSubtitleHit {
            provider_type: input.provider_type,
            provider_sub_id: input.provider_sub_id.clone(),
            language: lang.clone(),
            format: input.format,
            release_name: input.release_name.clone(),
            forced: input.forced,
            hearing_impaired: input.hearing_impaired,
            moviehash_match: input.moviehash_match,
            matched_by_id: false,
            season: None,
            episode: None,
            download_token: input.download_token,
            uploader: None,
            download_count: None,
        };
        let dl = match provider
            .download(
                &hit,
                ctx.episode
                    .as_ref()
                    .and_then(|e| u32::try_from(e.season_number).ok()),
                ctx.episode
                    .as_ref()
                    .and_then(|e| u32::try_from(e.episode_number).ok()),
            )
            .await
        {
            Ok(d) => {
                self.record_provider_outcome(provider_row.id, None).await;
                self.record_provider_quota(provider_row.id, d.quota_remaining, d.quota_reset_at)
                    .await;
                d
            }
            Err(err) => {
                self.record_provider_outcome(provider_row.id, Some(&err)).await;
                return Err(match err {
                    SubtitleProviderError::QuotaExhausted { .. } => {
                        CoreError::TooManyRequests("Subtitle provider quota exhausted".to_string())
                    }
                    SubtitleProviderError::RateLimited { retry_after_secs } => {
                        CoreError::TooManyRequests(format!(
                            "Subtitle provider rate limited (retry after {retry_after_secs}s)"
                        ))
                    }
                    other => CoreError::External(redact_secrets_in_text(&other.to_string())),
                });
            }
        };

        let prof = ctx.effective_profile.profile.as_ref();
        let matching_rule = prof.and_then(|p| {
            p.items.iter().find(|i| {
                i.forced == input.forced && subtitle_languages_match(&i.language, &lang)
            })
        });
        let strip_sdh = prof.is_some_and(|p| p.strip_sdh_when_standard)
            && input.hearing_impaired
            && matching_rule.is_some_and(|r| r.hearing_impaired == HearingImpairedPolicy::Exclude);
        let utf8_bom = prof.is_some_and(|p| p.utf8_bom);
        let hi_style = prof.map_or(HiTagStyle::Sdh, |p| p.hi_tag_style);
        let mark_default = prof.is_some_and(|p| p.mark_default_flag);
        let auto_sync = input
            .auto_sync
            .unwrap_or_else(|| prof.is_some_and(|p| p.auto_sync_timing));
        let upgrade_until = prof.map_or(100, |p| p.upgrade_until_score);

        let decoded = decode_subtitle_to_utf8(&dl.raw_bytes);
        let mut final_text = sanitize_subtitle_text(dl.format, &decoded, strip_sdh, false);
        if !validate_subtitle_text(dl.format, &final_text) {
            return Err(CoreError::validation(
                "Downloaded subtitle payload failed format validation",
                None::<&str>,
            ));
        }

        let mut timing_synced = input.moviehash_match;
        let mut sync_method: Option<&'static str> = None;
        if !input.moviehash_match
            && auto_sync
            && matches!(
                dl.format,
                SubtitleFormat::Srt | SubtitleFormat::Vtt | SubtitleFormat::Ass
            )
        {
            match self
                .align_subtitle_to_video(
                    &ctx.root_path,
                    &ctx.video_abs,
                    ctx.probed.as_ref(),
                    dl.format,
                    &final_text,
                    cancel,
                )
                .await
            {
                Ok((aligned, _res, method)) => {
                    final_text = aligned;
                    timing_synced = true;
                    sync_method = Some(method);
                }
                Err(err) => {
                    tracing::warn!(error = %err, media_file_id = ctx.file.id, "auto timing sync skipped; installing scrubbed subtitle");
                }
            }
        }
        if utf8_bom && !final_text.starts_with('\u{feff}') {
            final_text.insert(0, '\u{feff}');
        }

        let root_w = ctx.root_path.clone();
        let target_w = ctx.target_dir.clone();
        let video_abs_w = ctx.video_abs.clone();
        let lang_w = lang.clone();
        let fmt_w = dl.format;
        let bytes = final_text.into_bytes();
        let rel_path = tokio::task::spawn_blocking(move || -> Result<(String, bool), CoreError> {
            let parent = video_abs_w
                .parent()
                .ok_or_else(|| CoreError::Internal(anyhow::anyhow!("Video has no parent dir")))?;
            let stem = video_abs_w
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or_else(|| CoreError::Internal(anyhow::anyhow!("Video has no stem")))?;
            let fname = format_subtitle_sidecar_filename(
                stem,
                &lang_w,
                input.forced,
                input.hearing_impaired && !strip_sdh,
                hi_style,
                mark_default,
                fmt_w,
            );
            let canon_target = ensure_within_root(&root_w, &target_w)?;
            let parent_canon = ensure_within_root(&root_w, parent)?;
            let candidate_abs = parent_canon.join(&fname);
            let rel = normalize_rel_path(
                candidate_abs
                    .strip_prefix(&canon_target)
                    .map_err(|e| CoreError::Internal(anyhow::anyhow!(e)))?,
            )?;
            if rel.chars().count() > 512 {
                return Err(CoreError::validation(
                    "Subtitle sidecar path exceeds 512 characters",
                    Some("relative_path"),
                ));
            }
            let dest = parent.join(fname);
            let existed_before = std::fs::symlink_metadata(&dest).is_ok();
            let perms_ref = perms.as_ref().map(|(d, f)| (d.as_str(), f.as_str()));
            write_subtitle_atomic(&root_w, &dest, &bytes, true, perms_ref, chown_group.as_deref())?;
            Ok((rel, !existed_before))
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("subtitle write join failed: {e}")))??;
        let (rel_path, was_newly_created) = rel_path;

        let had_existing_slot = ctx
            .existing_subs
            .iter()
            .any(|s| s.forced == input.forced && subtitle_languages_match(&s.language, &lang));
        let action = if had_existing_slot {
            SubtitleHistoryAction::Upgraded
        } else {
            SubtitleHistoryAction::Downloaded
        };
        let is_upgradeable =
            is_subtitle_upgradeable(input.match_score, input.moviehash_match, upgrade_until);

        self.commit_installed_sidecar(
            &ctx,
            SubtitleSource::Provider,
            rel_path,
            lang,
            dl.format,
            input.forced,
            input.hearing_impaired && !strip_sdh,
            Some(input.provider_type),
            Some(input.provider_sub_id),
            Some(input.release_name),
            input.match_score,
            is_upgradeable,
            timing_synced,
            was_newly_created,
            action,
            json!({ "sync_method": sync_method, "moviehash_match": input.moviehash_match }),
        )
        .await
    }

    /// Validates, scrubs, and atomically installs a manually uploaded subtitle (strict `<= 2 MiB`).
    pub async fn upload_manual_subtitle(
        &self,
        media_file_id: MediaFileId,
        input: ManualUploadSubtitleInput,
    ) -> Result<MediaSubtitleView, CoreError> {
        let (perms, chown_group) = self.require_writable_mode().await?;
        if input.raw_bytes.is_empty() || input.raw_bytes.len() > MAX_MANUAL_SUBTITLE_UPLOAD_BYTES {
            return Err(CoreError::validation(
                "Uploaded subtitle must be between 1 byte and 2 MiB",
                Some("file"),
            ));
        }
        if !matches!(
            input.format,
            SubtitleFormat::Srt | SubtitleFormat::Ass | SubtitleFormat::Vtt
        ) {
            return Err(CoreError::validation(
                "Manual subtitle upload supports only .srt, .ass, or .vtt",
                Some("format"),
            ));
        }
        let lang = canonicalize_subtitle_language(&input.language).ok_or_else(|| {
            CoreError::validation(
                format!("Invalid subtitle language '{}'", input.language),
                Some("language"),
            )
        })?;
        let ctx = self.resolve_file_context_read(media_file_id).await?;
        let prof = ctx.effective_profile.profile.as_ref();
        let utf8_bom = prof.is_some_and(|p| p.utf8_bom);
        let hi_style = prof.map_or(HiTagStyle::Sdh, |p| p.hi_tag_style);
        let mark_default = prof.is_some_and(|p| p.mark_default_flag);

        let decoded = decode_subtitle_to_utf8(&input.raw_bytes);
        let cleaned = sanitize_subtitle_text(input.format, &decoded, false, utf8_bom);
        if !validate_subtitle_text(input.format, &cleaned) {
            return Err(CoreError::validation(
                "Uploaded file is not a valid subtitle for the selected format",
                Some("file"),
            ));
        }

        let root_w = ctx.root_path.clone();
        let target_w = ctx.target_dir.clone();
        let video_abs_w = ctx.video_abs.clone();
        let lang_w = lang.clone();
        let fmt_w = input.format;
        let bytes = cleaned.into_bytes();
        let rel_path = tokio::task::spawn_blocking(move || -> Result<(String, bool), CoreError> {
            let parent = video_abs_w
                .parent()
                .ok_or_else(|| CoreError::Internal(anyhow::anyhow!("Video has no parent dir")))?;
            let stem = video_abs_w
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or_else(|| CoreError::Internal(anyhow::anyhow!("Video has no stem")))?;
            let fname = format_subtitle_sidecar_filename(
                stem,
                &lang_w,
                input.forced,
                input.hearing_impaired,
                hi_style,
                mark_default,
                fmt_w,
            );
            let canon_target = ensure_within_root(&root_w, &target_w)?;
            let parent_canon = ensure_within_root(&root_w, parent)?;
            let candidate_abs = parent_canon.join(&fname);
            let rel = normalize_rel_path(
                candidate_abs
                    .strip_prefix(&canon_target)
                    .map_err(|e| CoreError::Internal(anyhow::anyhow!(e)))?,
            )?;
            if rel.chars().count() > 512 {
                return Err(CoreError::validation(
                    "Subtitle sidecar path exceeds 512 characters",
                    Some("relative_path"),
                ));
            }
            let dest = parent.join(fname);
            let existed_before = std::fs::symlink_metadata(&dest).is_ok();
            let perms_ref = perms.as_ref().map(|(d, f)| (d.as_str(), f.as_str()));
            write_subtitle_atomic(&root_w, &dest, &bytes, true, perms_ref, chown_group.as_deref())?;
            Ok((rel, !existed_before))
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("manual upload write join failed: {e}")))??;
        let (rel_path, was_newly_created) = rel_path;

        self.commit_installed_sidecar(
            &ctx,
            SubtitleSource::Manual,
            rel_path,
            lang,
            input.format,
            input.forced,
            input.hearing_impaired,
            None,
            None,
            input.filename,
            None,
            false,
            true,
            was_newly_created,
            SubtitleHistoryAction::Uploaded,
            json!({ "size_bytes": input.raw_bytes.len() }),
        )
        .await
    }

    /// Validates Read-Only Safe Mode, row existence, and editable text format before enqueueing
    /// `JOB_SUBTITLE_SYNC_TIMING` so callers receive immediate `403`/`404`/`400` errors.
    pub async fn enqueue_sync_subtitle_timing(
        &self,
        media_subtitle_id: i64,
        user_id: Option<UserId>,
    ) -> Result<JobId, CoreError> {
        let _ = self.require_writable_mode().await?;
        let sub_row = media_subtitles::Entity::find_by_id(media_subtitle_id)
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Media subtitle {media_subtitle_id} not found"))
            })?;
        if sub_row.source == "embedded" {
            return Err(CoreError::validation(
                "Embedded subtitle streams cannot be re-synced in place",
                Some("media_subtitle_id"),
            ));
        }
        if sub_row.relative_path.is_none() {
            return Err(CoreError::validation(
                "Subtitle row has no sidecar file path",
                None::<&str>,
            ));
        }
        let fmt = SubtitleFormat::from_str(&sub_row.format).unwrap_or(SubtitleFormat::Other);
        if !matches!(fmt, SubtitleFormat::Srt | SubtitleFormat::Vtt | SubtitleFormat::Ass) {
            return Err(CoreError::validation(
                "Timing sync supports only .srt, .vtt, and .ass sidecars",
                Some("format"),
            ));
        }
        let jobs = self.jobs.as_ref().ok_or_else(|| {
            CoreError::Internal(anyhow::anyhow!("JobEngine is not configured"))
        })?;
        let res = jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_SUBTITLE_SYNC_TIMING.to_string(),
                queue_class: QueueClass::DiskIo,
                dedup_key: Some(format!("subtitle_sync_timing:{media_subtitle_id}")),
                priority: 6,
                payload: json!({ "media_subtitle_id": media_subtitle_id }),
                max_attempts: 1,
                created_by_user_id: user_id,
            })
            .await?;
        Ok(res.job_id)
    }

    /// Re-synchronizes an external text subtitle track against the owning video's embedded golden
    /// track (sub-to-sub fast path) or `ffmpeg` speech-activity spans.
    pub async fn sync_subtitle_timing(
        &self,
        media_subtitle_id: i64,
        cancel: &CancellationToken,
    ) -> Result<SyncSubtitleResult, CoreError> {
        let (perms, chown_group) = self.require_writable_mode().await?;
        let sub_row = media_subtitles::Entity::find_by_id(media_subtitle_id)
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Media subtitle {media_subtitle_id} not found"))
            })?;
        if sub_row.source == "embedded" {
            return Err(CoreError::validation(
                "Embedded subtitle streams cannot be re-synced in place",
                Some("media_subtitle_id"),
            ));
        }
        let rel = sub_row.relative_path.clone().ok_or_else(|| {
            CoreError::validation("Subtitle row has no sidecar file path", None::<&str>)
        })?;
        let fmt = SubtitleFormat::from_str(&sub_row.format).unwrap_or(SubtitleFormat::Other);
        if !matches!(fmt, SubtitleFormat::Srt | SubtitleFormat::Vtt | SubtitleFormat::Ass) {
            return Err(CoreError::validation(
                "Timing sync supports only .srt, .vtt, and .ass sidecars",
                Some("format"),
            ));
        }

        let ctx = self
            .resolve_file_context_read(MediaFileId::new(sub_row.media_file_id))
            .await?;
        let root_r = ctx.root_path.clone();
        let sub_abs = ctx.target_dir.join(&rel);
        let sub_abs_r = sub_abs.clone();
        let raw_bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, CoreError> {
            let safe = ensure_within_root(&root_r, &sub_abs_r)?;
            let mut f = open_regular_file_nofollow(&safe)
                .map_err(|e| CoreError::Internal(anyhow::anyhow!("open subtitle failed: {e}")))?;
            let mut buf = Vec::new();
            (&mut f)
                .take(MAX_LOCAL_SUBTITLE_READ_BYTES + 1)
                .read_to_end(&mut buf)
                .map_err(|e| CoreError::Internal(anyhow::anyhow!("read subtitle failed: {e}")))?;
            if buf.len() as u64 > MAX_LOCAL_SUBTITLE_READ_BYTES {
                return Err(CoreError::validation(
                    "Subtitle sidecar exceeds 16 MiB",
                    None::<&str>,
                ));
            }
            Ok(buf)
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("read subtitle join failed: {e}")))??;

        let decoded = decode_subtitle_to_utf8(&raw_bytes);
        let (mut aligned_text, alignment, method) = self
            .align_subtitle_to_video(
                &ctx.root_path,
                &ctx.video_abs,
                ctx.probed.as_ref(),
                fmt,
                &decoded,
                cancel,
            )
            .await?;
        if ctx
            .effective_profile
            .profile
            .as_ref()
            .is_some_and(|p| p.utf8_bom)
            && !aligned_text.starts_with('\u{feff}')
        {
            aligned_text.insert(0, '\u{feff}');
        }

        let root_w = ctx.root_path.clone();
        let sub_abs_w = sub_abs.clone();
        let bytes = aligned_text.into_bytes();
        tokio::task::spawn_blocking(move || {
            let perms_ref = perms.as_ref().map(|(d, f)| (d.as_str(), f.as_str()));
            write_subtitle_atomic(&root_w, &sub_abs_w, &bytes, true, perms_ref, chown_group.as_deref())
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("sync write join failed: {e}")))??;

        let now = Utc::now().fixed_offset();
        let fid = ctx.file.id;
        let vtid = ctx.target.id;
        let mid = ctx.item.id;
        let lib_id = ctx.target.library_id;
        let video_dir_str = ctx
            .video_abs
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| ctx.target_dir.to_string_lossy().to_string());
        let details_json = json!({
            "method": method,
            "offset_ms": alignment.global_offset_ms,
            "fps_ratio": alignment.fps_ratio,
            "segments": alignment.segments.len(),
            "confidence": alignment.confidence,
        })
        .to_string();
        let issue_hook = self.issue_hook.clone();

        let tx_res = self
            .db
            .write_tx_retry(|tx| {
                let video_dir_str = video_dir_str.clone();
                let details_json = details_json.clone();
                let issue_hook = issue_hook.clone();
                let lang = sub_row.language.clone();
                let forced = sub_row.forced;
                let hi = sub_row.hearing_impaired;
                let pt = sub_row.provider_type.clone();
                let psid = sub_row.provider_sub_id.clone();
                Box::pin(async move {
                    if media_files::Entity::find_by_id(fid).one(tx).await?.is_none() {
                        return Err(CoreError::NotFound(format!("Media file {fid} not found")));
                    }
                    let Some(row) = media_subtitles::Entity::find_by_id(media_subtitle_id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Media subtitle {media_subtitle_id} not found"
                        )));
                    };
                    let item_exists = media_items::Entity::find_by_id(mid)
                        .one(tx)
                        .await?
                        .is_some();
                    let mut am: media_subtitles::ActiveModel = row.into();
                    am.timing_synced = Set(true);
                    am.update(tx).await?;
                    subtitle_history::ActiveModel {
                        media_file_id: Set(Some(fid)),
                        media_item_id: Set(item_exists.then_some(mid)),
                        action: Set(SubtitleHistoryAction::Synced.as_str().to_string()),
                        language: Set(lang),
                        forced: Set(forced),
                        hearing_impaired: Set(hi),
                        provider_type: Set(pt),
                        provider_sub_id: Set(psid),
                        release_name: Set(None),
                        match_score: Set(sub_row.match_score),
                        details_json: Set(details_json),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    OutboxDispatcher::enqueue_in_tx_debounced(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                            dedup_key: Some(format!("subtitle_refresh:target:{vtid}")),
                            payload: json!({
                                "event": "import",
                                "library_id": LibraryId::new(lib_id),
                                "media_item_id": MediaItemId::new(mid),
                                "version_target_id": VersionTargetId::new(vtid),
                                "path": video_dir_str,
                            }),
                        },
                        MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                    )
                    .await?;
                    let mut events = Vec::new();
                    if let Some(hook) = issue_hook {
                        events.extend(
                            hook.auto_resolve_subtitle_issues_tx(
                                tx,
                                MediaFileId::new(fid),
                                VersionTargetId::new(vtid),
                                "Automatically resolved: subtitle timing synced",
                            )
                            .await?,
                        );
                    }
                    Ok::<_, CoreError>(events)
                })
            })
            .await;

        let hook_events = match tx_res {
            Ok(ev) => ev,
            Err(err @ CoreError::NotFound(_)) => {
                // Best-effort cleanup if the owning video or subtitle vanished during alignment.
                let _ = Self::remove_sidecar_file_on_disk(ctx.root_path.clone(), sub_abs).await;
                return Err(err);
            }
            Err(err) => return Err(err),
        };

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(mid),
            reason: "subtitle.synced".to_string(),
        });
        for ev in hook_events {
            self.events.publish(ev);
        }

        Ok(SyncSubtitleResult {
            media_subtitle_id,
            method: method.to_string(),
            offset_ms: alignment.global_offset_ms,
            scale_factor: alignment.fps_ratio,
            segments_count: alignment.segments.len(),
        })
    }

    async fn remove_sidecar_file_on_disk(root_path: PathBuf, sub_abs: PathBuf) -> Result<(), CoreError> {
        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            let safe = ensure_within_root(&root_path, &sub_abs)?;
            match std::fs::symlink_metadata(&safe) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(CoreError::validation(
                            "Refusing to delete symlink subtitle sidecar",
                            Some("subtitle_path"),
                        ));
                    }
                    if let Err(err) = std::fs::remove_file(&safe)
                        && err.kind() != std::io::ErrorKind::NotFound
                    {
                        return Err(CoreError::Internal(anyhow::anyhow!(
                            "Failed removing subtitle file: {err}"
                        )));
                    }
                    let _ = sync_parent_dir(&safe);
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(CoreError::Internal(anyhow::anyhow!(
                        "Failed stating subtitle file: {err}"
                    )));
                }
            }
            Ok(())
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("delete subtitle join failed: {e}")))?
    }

    /// Deletes an external subtitle sidecar from disk and DB (refuses embedded tracks & symlinks).
    pub async fn delete_subtitle(&self, media_subtitle_id: i64) -> Result<(), CoreError> {
        let _ = self.require_writable_mode().await?;
        let sub_row = media_subtitles::Entity::find_by_id(media_subtitle_id)
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Media subtitle {media_subtitle_id} not found"))
            })?;
        if sub_row.source == "embedded" {
            return Err(CoreError::validation(
                "Embedded subtitle streams cannot be deleted",
                Some("media_subtitle_id"),
            ));
        }
        let ctx = self
            .resolve_file_context_read(MediaFileId::new(sub_row.media_file_id))
            .await?;
        if let Some(ref rel) = sub_row.relative_path {
            Self::remove_sidecar_file_on_disk(ctx.root_path.clone(), ctx.target_dir.join(rel))
                .await?;
        }

        let now = Utc::now().fixed_offset();
        let mid = ctx.item.id;
        self.db
            .write_tx_retry(|tx| {
                let sub_row = sub_row.clone();
                Box::pin(async move {
                    let file_exists = media_files::Entity::find_by_id(sub_row.media_file_id)
                        .one(tx)
                        .await?
                        .is_some();
                    let item_exists = media_items::Entity::find_by_id(mid)
                        .one(tx)
                        .await?
                        .is_some();
                    media_subtitles::Entity::delete_by_id(media_subtitle_id)
                        .exec(tx)
                        .await?;
                    subtitle_history::ActiveModel {
                        media_file_id: Set(file_exists.then_some(sub_row.media_file_id)),
                        media_item_id: Set(item_exists.then_some(mid)),
                        action: Set(SubtitleHistoryAction::Deleted.as_str().to_string()),
                        language: Set(sub_row.language),
                        forced: Set(sub_row.forced),
                        hearing_impaired: Set(sub_row.hearing_impaired),
                        provider_type: Set(sub_row.provider_type),
                        provider_sub_id: Set(sub_row.provider_sub_id),
                        release_name: Set(None),
                        match_score: Set(sub_row.match_score),
                        details_json: Set("{}".to_string()),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(mid),
            reason: "subtitle.deleted".to_string(),
        });
        Ok(())
    }

    /// Blocklists a provider-sourced external subtitle, removes it from disk, and optionally
    /// enqueues a replacement `subtitle_post_import` search job.
    pub async fn blocklist_and_replace_subtitle(
        &self,
        media_subtitle_id: i64,
        reason: Option<String>,
        enqueue_search: bool,
    ) -> Result<Option<JobId>, CoreError> {
        let _ = self.require_writable_mode().await?;
        if let Some(ref r) = reason
            && r.chars().count() > 255
        {
            return Err(CoreError::validation(
                "reason must be at most 255 characters",
                Some("reason"),
            ));
        }
        let sub_row = media_subtitles::Entity::find_by_id(media_subtitle_id)
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Media subtitle {media_subtitle_id} not found"))
            })?;
        if sub_row.source == "embedded" {
            return Err(CoreError::validation(
                "Embedded subtitle streams cannot be blocklisted or deleted",
                Some("media_subtitle_id"),
            ));
        }
        let ctx = self
            .resolve_file_context_read(MediaFileId::new(sub_row.media_file_id))
            .await?;
        if let Some(ref rel) = sub_row.relative_path {
            Self::remove_sidecar_file_on_disk(ctx.root_path.clone(), ctx.target_dir.join(rel))
                .await?;
        }

        let now = Utc::now().fixed_offset();
        let mid = ctx.item.id;
        let fid = sub_row.media_file_id;
        self.db
            .write_tx_retry(|tx| {
                let sub_row = sub_row.clone();
                let reason = reason.clone();
                Box::pin(async move {
                    let file_exists = media_files::Entity::find_by_id(fid)
                        .one(tx)
                        .await?
                        .is_some();
                    let item_exists = media_items::Entity::find_by_id(mid)
                        .one(tx)
                        .await?
                        .is_some();
                    if file_exists
                        && let (Some(pt), Some(psid)) =
                            (sub_row.provider_type.clone(), sub_row.provider_sub_id.clone())
                    {
                        let model = subtitle_blocklist::ActiveModel {
                            media_file_id: Set(fid),
                            provider_type: Set(pt),
                            provider_sub_id: Set(psid),
                            language: Set(sub_row.language.clone()),
                            reason: Set(reason.clone()),
                            created_at: Set(now),
                            ..Default::default()
                        };
                        subtitle_blocklist::Entity::insert(model)
                            .on_conflict(
                                sea_orm::sea_query::OnConflict::columns([
                                    subtitle_blocklist::Column::MediaFileId,
                                    subtitle_blocklist::Column::ProviderType,
                                    subtitle_blocklist::Column::ProviderSubId,
                                ])
                                .do_nothing()
                                .to_owned(),
                            )
                            .exec(tx)
                            .await?;
                    }
                    media_subtitles::Entity::delete_by_id(media_subtitle_id)
                        .exec(tx)
                        .await?;
                    subtitle_history::ActiveModel {
                        media_file_id: Set(file_exists.then_some(fid)),
                        media_item_id: Set(item_exists.then_some(mid)),
                        action: Set(SubtitleHistoryAction::Blocklisted.as_str().to_string()),
                        language: Set(sub_row.language),
                        forced: Set(sub_row.forced),
                        hearing_impaired: Set(sub_row.hearing_impaired),
                        provider_type: Set(sub_row.provider_type),
                        provider_sub_id: Set(sub_row.provider_sub_id),
                        release_name: Set(None),
                        match_score: Set(sub_row.match_score),
                        details_json: Set(json!({ "reason": reason }).to_string()),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(mid),
            reason: "subtitle.blocklisted".to_string(),
        });

        let job_id = if enqueue_search && let Some(ref jobs) = self.jobs {
            Some(
                jobs.enqueue(EnqueueJobRequest {
                    kind: JOB_SUBTITLE_POST_IMPORT.to_string(),
                    queue_class: QueueClass::ExternalApi,
                    dedup_key: Some(format!("subtitle_post_import:force:{fid}")),
                    priority: 5,
                    payload: json!({
                        "media_file_id": fid,
                        "force_replace": true,
                        "language": sub_row.language,
                    }),
                    max_attempts: 1,
                    created_by_user_id: None,
                })
                .await?
                .job_id,
            )
        } else {
            None
        };
        Ok(job_id)
    }

    /// 1-click Media Issues "Fix Subtitles" remediation (`replace` or `sync`).
    ///
    /// Verifies live `library.manage` or `requests.manage` inside `write_tx_retry`, transitions
    /// the issue to `remediating`, optionally blocklists existing provider sidecars, and enqueues
    /// the matching background job.
    pub async fn fix_subtitle_issue(
        &self,
        actor: &AuthPrincipal,
        issue_id: i64,
        input: FixSubtitleIssueInput,
    ) -> Result<FixSubtitleIssueResult, CoreError> {
        let _ = self.require_writable_mode().await?;
        let action = match input.action.trim().to_ascii_lowercase().as_str() {
            "" | "replace" => "replace",
            "sync" => "sync",
            _ => {
                return Err(CoreError::validation(
                    "action must be 'replace' or 'sync'",
                    Some("action"),
                ));
            }
        };
        let hook = self.issue_hook.clone().ok_or_else(|| {
            CoreError::Internal(anyhow::anyhow!("SubtitleIssueHook is not configured"))
        })?;
        let target = hook.load_subtitle_issue_target(issue_id).await?;
        let fid = target.media_file_id.as_i64();
        let note = if action == "sync" {
            "Started subtitle timing re-sync."
        } else {
            "Started subtitle replacement search."
        };

        let filter_lang = input
            .language
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| {
                canonicalize_subtitle_language(raw).ok_or_else(|| {
                    CoreError::validation(
                        format!("Invalid subtitle language '{raw}'"),
                        Some("language"),
                    )
                })
            })
            .transpose()?;

        // When action == "sync", verify a matching external text subtitle exists BEFORE marking
        // the issue as `remediating` so invalid requests never leave the issue stuck.
        let sync_target_sub_id = if action == "sync" {
            let subs = media_subtitles::Entity::find()
                .filter(media_subtitles::Column::MediaFileId.eq(fid))
                .filter(media_subtitles::Column::Source.ne("embedded"))
                .filter(media_subtitles::Column::Format.is_in(["srt", "vtt", "ass"]))
                .order_by_asc(media_subtitles::Column::Id)
                .all(self.db.read().conn())
                .await?;
            let picked = subs
                .into_iter()
                .find(|s| {
                    filter_lang
                        .as_deref()
                        .is_none_or(|fl| subtitle_languages_match(fl, &s.language))
                })
                .ok_or_else(|| {
                    CoreError::validation(
                        "No external text subtitle track found to re-sync",
                        Some("media_subtitle_id"),
                    )
                })?;
            Some(picked.id)
        } else {
            None
        };

        let event = self
            .db
            .write_tx_retry(|tx| {
                let actor = actor.clone();
                let hook = hook.clone();
                let target = target.clone();
                Box::pin(async move {
                    let live = IamService::resolve_live_principal_tx(tx, &actor).await?;
                    if !live.has_permission("library.manage")
                        && !live.has_permission("requests.manage")
                    {
                        return Err(CoreError::Forbidden(
                            "Fixing subtitle issues requires library.manage or requests.manage"
                                .to_string(),
                        ));
                    }
                    hook.mark_subtitle_issue_remediating_tx(tx, &target, note)
                        .await
                })
            })
            .await?;

        let mut job_id = None;
        if let Some(sub_id) = sync_target_sub_id {
            if let Some(ref jobs) = self.jobs {
                job_id = Some(
                    jobs.enqueue(EnqueueJobRequest {
                        kind: JOB_SUBTITLE_SYNC_TIMING.to_string(),
                        queue_class: QueueClass::DiskIo,
                        dedup_key: Some(format!("subtitle_sync_timing:{sub_id}")),
                        priority: 8,
                        payload: json!({ "media_subtitle_id": sub_id }),
                        max_attempts: 1,
                        created_by_user_id: Some(actor.user_id),
                    })
                    .await?
                    .job_id,
                );
            }
        } else {
            if input.blocklist_current {
                let subs = media_subtitles::Entity::find()
                    .filter(media_subtitles::Column::MediaFileId.eq(fid))
                    .filter(media_subtitles::Column::Source.ne("embedded"))
                    .order_by_asc(media_subtitles::Column::Id)
                    .all(self.db.read().conn())
                    .await?;
                for s in subs {
                    if filter_lang
                        .as_deref()
                        .is_none_or(|fl| subtitle_languages_match(fl, &s.language))
                    {
                        let _ = self
                            .blocklist_and_replace_subtitle(
                                s.id,
                                Some(format!("Blocklisted via Issue #{issue_id} Fix Subtitles")),
                                false,
                            )
                            .await;
                    }
                }
            }
            if let Some(ref jobs) = self.jobs {
                job_id = Some(
                    jobs.enqueue(EnqueueJobRequest {
                        kind: JOB_SUBTITLE_POST_IMPORT.to_string(),
                        queue_class: QueueClass::ExternalApi,
                        dedup_key: Some(format!("subtitle_post_import:force:{fid}")),
                        priority: 8,
                        payload: json!({
                            "media_file_id": fid,
                            "force_replace": true,
                            "language": filter_lang,
                            "issue_id": issue_id,
                        }),
                        max_attempts: 1,
                        created_by_user_id: Some(actor.user_id),
                    })
                    .await?
                    .job_id,
                );
            }
        }

        if let Some(ev) = event {
            self.events.publish(ev);
        }

        Ok(FixSubtitleIssueResult {
            issue_id,
            media_file_id: target.media_file_id,
            job_id,
            action: action.to_string(),
        })
    }

    /// Reconciles sidecars, optionally extracts unflagged forced subtitles, and searches/downloads
    /// missing or upgradeable subtitle profile slots for one media file.
    pub async fn run_post_import_for_file(
        &self,
        media_file_id: MediaFileId,
        force_replace: bool,
        filter_language: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<SubtitlePostImportSummary, CoreError> {
        let mut summary = SubtitlePostImportSummary {
            media_file_id: media_file_id.as_i64(),
            ..Default::default()
        };
        let ctx = self.resolve_file_context_read(media_file_id).await?;
        let sidecars = discover_sidecar_subtitles_for_video(
            &ctx.root_path,
            &ctx.target_dir,
            &ctx.file.relative_path,
        )
        .await
        .unwrap_or_default();
        summary.sidecars_discovered = sidecars.len();

        let now = Utc::now().fixed_offset();
        let probed_clone = ctx.probed.clone();
        self.db
            .write_tx_retry(|tx| {
                let sidecars = sidecars.clone();
                let probed_clone = probed_clone.clone();
                Box::pin(async move {
                    sync_media_file_subtitles_tx(
                        tx,
                        media_file_id,
                        probed_clone.as_ref(),
                        Some(&sidecars),
                        now,
                    )
                    .await
                })
            })
            .await?;

        let mm_cfg = load_media_management_config(&self.config_store).await?;
        if !mm_cfg.read_only_mode
            && let Some(ref probed) = ctx.probed
        {
            let perms = if mm_cfg.set_permissions {
                Some((mm_cfg.chmod_folder, mm_cfg.chmod_file))
            } else {
                None
            };
            let prober = MediaInfoProber::with_semaphore(self.ffprobe_semaphore.clone());
            if let Ok(n) = extract_unflagged_forced_subtitles_for_file(
                &self.db,
                &prober,
                &ctx.root_path,
                &ctx.target_dir,
                MediaItemId::new(ctx.item.id),
                media_file_id,
                &ctx.file.relative_path,
                probed,
                perms,
                mm_cfg.chown_group,
            )
            .await
            {
                summary.forced_extracted = n;
            }
        }

        if mm_cfg.read_only_mode {
            summary.skipped_reason = Some("read_only_mode".to_string());
            return Ok(summary);
        }
        if ctx.effective_profile.disabled && !force_replace {
            summary.skipped_reason = Some("profile_disabled".to_string());
            return Ok(summary);
        }

        let refreshed_subs = media_subtitles::Entity::find()
            .filter(media_subtitles::Column::MediaFileId.eq(media_file_id.as_i64()))
            .all(self.db.read().conn())
            .await?;

        let filter_lang = filter_language
            .as_deref()
            .and_then(canonicalize_subtitle_language);
        let default_min_score = if ctx.item.media_type == "movie" {
            70
        } else {
            80
        };

        let missing: Vec<super::types::MissingSubtitleSlotView> = if force_replace {
            if let Some(ref fl) = filter_lang {
                let matching_item = ctx
                    .effective_profile
                    .profile
                    .as_ref()
                    .and_then(|p| p.items.iter().find(|i| subtitle_languages_match(&i.language, fl)));
                vec![super::types::MissingSubtitleSlotView {
                    language: fl.clone(),
                    forced: matching_item.is_some_and(|i| i.forced),
                    hearing_impaired: matching_item
                        .map_or(HearingImpairedPolicy::Any, |i| i.hearing_impaired),
                    min_score: matching_item.map_or(default_min_score, |i| i.min_score),
                    is_upgrade: false,
                }]
            } else if let Some(ref profile) = ctx.effective_profile.profile {
                profile
                    .items
                    .iter()
                    .map(|i| super::types::MissingSubtitleSlotView {
                        language: i.language.clone(),
                        forced: i.forced,
                        hearing_impaired: i.hearing_impaired,
                        min_score: i.min_score,
                        is_upgrade: false,
                    })
                    .collect()
            } else {
                vec![super::types::MissingSubtitleSlotView {
                    language: "en".to_string(),
                    forced: false,
                    hearing_impaired: HearingImpairedPolicy::Any,
                    min_score: default_min_score,
                    is_upgrade: false,
                }]
            }
        } else {
            let Some(ref profile) = ctx.effective_profile.profile else {
                summary.skipped_reason = Some("no_profile".to_string());
                return Ok(summary);
            };
            if profile.skip_hardcoded_subs && Self::file_has_hardcoded_subtitles(&ctx.file) {
                summary.skipped_reason = Some("hardcoded_subtitles".to_string());
                return Ok(summary);
            }
            Self::evaluate_missing_slots(&ctx.file, profile, &refreshed_subs, Utc::now())
        };
        if missing.is_empty() {
            summary.skipped_reason = Some("up_to_date".to_string());
            return Ok(summary);
        }

        for slot in missing {
            if cancel.is_cancelled() {
                break;
            }
            let candidates = self
                .interactive_search(media_file_id, Some(slot.language.clone()), slot.forced)
                .await?;
            let min_score = if slot.min_score > 0 {
                slot.min_score
            } else {
                default_min_score
            };
            let current_best = refreshed_subs
                .iter()
                .filter(|s| {
                    s.forced == slot.forced && subtitle_languages_match(&slot.language, &s.language)
                })
                .filter_map(|s| s.match_score)
                .max();
            let Some(best) = candidates.into_iter().find(|c| {
                c.meets_threshold
                    && c.score >= min_score
                    && (force_replace
                        || !slot.is_upgrade
                        || current_best.is_none_or(|prev| c.score > prev))
            }) else {
                continue;
            };
            let dl_res = self
                .download_and_install_subtitle(
                    media_file_id,
                    DownloadSubtitleInput {
                        provider_type: best.provider_type,
                        provider_sub_id: best.provider_sub_id,
                        language: best.language,
                        format: best.format,
                        release_name: best.release_name,
                        forced: best.forced,
                        hearing_impaired: best.hearing_impaired,
                        moviehash_match: best.moviehash_match,
                        download_token: best.download_token,
                        match_score: Some(best.score),
                        auto_sync: None,
                    },
                    cancel,
                )
                .await;
            if dl_res.is_ok() {
                summary.downloaded += 1;
            }
        }
        Ok(summary)
    }

    async fn has_available_provider(&self) -> Result<(bool, bool), CoreError> {
        let now = Utc::now();
        let enabled_providers = subtitle_providers::Entity::find()
            .filter(subtitle_providers::Column::Enabled.eq(true))
            .all(self.db.read().conn())
            .await?;
        if enabled_providers.is_empty() {
            return Ok((false, false));
        }
        let any_available = enabled_providers.iter().any(|p| {
            let in_backoff = p.backoff_until.is_some_and(|b| b.with_timezone(&Utc) > now);
            let quota_empty = p.quota_remaining == Some(0)
                && p.quota_reset_at
                    .map(|r| r.with_timezone(&Utc) > now)
                    .unwrap_or(true);
            !in_backoff && !quota_empty
        });
        Ok((true, any_available))
    }

    /// Adaptive backlog sweep (`subtitle_backlog_sweep`): checks files `< 14d` old every run and
    /// paces older missing items weekly (`hour_bucket == file_id % 84`).
    pub async fn run_backlog_sweep(
        &self,
        cancel: &CancellationToken,
    ) -> Result<SubtitleSweepSummary, CoreError> {
        let mut summary = SubtitleSweepSummary::default();
        let now = Utc::now();
        let (has_enabled, any_available) = self.has_available_provider().await?;
        if !has_enabled || !any_available {
            summary.stopped_on_quota = has_enabled;
            return Ok(summary);
        }

        const MAX_FILES_CHECKED_PER_SWEEP: usize = 100;
        const PAGE_SIZE: u64 = 100;
        let hour_bucket = (now.timestamp().div_euclid(7_200)).rem_euclid(84);
        let mut page = 1u64;

        'outer: loop {
            if cancel.is_cancelled() || summary.files_checked >= MAX_FILES_CHECKED_PER_SWEEP {
                break;
            }
            let wanted = self
                .list_wanted_missing(SubtitleWantedQuery {
                    page,
                    page_size: PAGE_SIZE,
                    ..Default::default()
                })
                .await?;
            if wanted.items.is_empty() {
                break;
            }
            let fetched_len = wanted.items.len() as u64;
            let file_ids: Vec<i64> = wanted.items.iter().map(|i| i.media_file_id.as_i64()).collect();
            let file_dates: BTreeMap<i64, chrono::DateTime<Utc>> = media_files::Entity::find()
                .filter(media_files::Column::Id.is_in(file_ids))
                .all(self.db.read().conn())
                .await?
                .into_iter()
                .map(|f| (f.id, f.discovered_at.with_timezone(&Utc)))
                .collect();

            for item in wanted.items {
                if cancel.is_cancelled() || summary.files_checked >= MAX_FILES_CHECKED_PER_SWEEP {
                    break 'outer;
                }
                let fid = item.media_file_id.as_i64();
                let age_days = file_dates
                    .get(&fid)
                    .map(|d| (now - *d).num_days())
                    .unwrap_or(0);
                if age_days >= 14 && (fid.rem_euclid(84) != hour_bucket) {
                    summary.skipped_backoff += 1;
                    continue;
                }
                summary.files_checked += 1;
                if let Ok(res) = self
                    .run_post_import_for_file(item.media_file_id, false, None, cancel)
                    .await
                {
                    summary.downloaded += res.downloaded;
                }
                if let Ok((still_enabled, still_available)) = self.has_available_provider().await
                    && still_enabled
                    && !still_available
                {
                    summary.stopped_on_quota = true;
                    break 'outer;
                }
                tokio::task::yield_now().await;
            }

            if fetched_len < PAGE_SIZE || page * PAGE_SIZE >= wanted.total {
                break;
            }
            page += 1;
        }
        Ok(summary)
    }

    /// Throttled low-I/O inventory backfill populating `media_subtitles` (and extracting
    /// unflagged forced tracks when writable) for pre-existing libraries.
    pub async fn run_inventory_backfill(
        &self,
        library_id: Option<LibraryId>,
        cancel: &CancellationToken,
    ) -> Result<SubtitleBackfillSummary, CoreError> {
        let mut summary = SubtitleBackfillSummary::default();
        let mm_cfg = load_media_management_config(&self.config_store).await?;
        let perms = if mm_cfg.set_permissions {
            Some((mm_cfg.chmod_folder, mm_cfg.chmod_file))
        } else {
            None
        };
        let prober = MediaInfoProber::with_semaphore(self.ffprobe_semaphore.clone());
        let mut target_q = version_targets::Entity::find().order_by_asc(version_targets::Column::Id);
        if let Some(lid) = library_id {
            target_q = target_q.filter(version_targets::Column::LibraryId.eq(lid.as_i64()));
        }
        let target_ids: BTreeSet<i64> = target_q
            .all(self.db.read().conn())
            .await?
            .into_iter()
            .map(|t| t.id)
            .collect();
        if target_ids.is_empty() {
            return Ok(summary);
        }

        let mut last_id = 0i64;
        let tvec: Vec<i64> = target_ids.into_iter().collect();
        loop {
            if cancel.is_cancelled() {
                break;
            }
            let batch = media_files::Entity::find()
                .filter(media_files::Column::VersionTargetId.is_in(tvec.clone()))
                .filter(media_files::Column::Id.gt(last_id))
                .order_by_asc(media_files::Column::Id)
                .limit(50)
                .all(self.db.read().conn())
                .await?;
            if batch.is_empty() {
                break;
            }
            for f in batch {
                last_id = f.id;
                if cancel.is_cancelled() {
                    break;
                }
                summary.files_scanned += 1;
                let Ok(ctx) = self.resolve_file_context_read(MediaFileId::new(f.id)).await else {
                    summary.errors += 1;
                    continue;
                };
                let sidecars = discover_sidecar_subtitles_for_video(
                    &ctx.root_path,
                    &ctx.target_dir,
                    &ctx.file.relative_path,
                )
                .await
                .unwrap_or_default();
                summary.sidecars_discovered += sidecars.len();

                let now = Utc::now().fixed_offset();
                let probed_opt = ctx.probed.clone();
                if self
                    .db
                    .write_tx_retry(|tx| {
                        let sidecars = sidecars.clone();
                        let probed_opt = probed_opt.clone();
                        Box::pin(async move {
                            sync_media_file_subtitles_tx(
                                tx,
                                MediaFileId::new(f.id),
                                probed_opt.as_ref(),
                                Some(&sidecars),
                                now,
                            )
                            .await
                        })
                    })
                    .await
                    .is_err()
                {
                    summary.errors += 1;
                    continue;
                }
                if !mm_cfg.read_only_mode
                    && let Some(ref probed) = ctx.probed
                    && let Ok(n) = extract_unflagged_forced_subtitles_for_file(
                        &self.db,
                        &prober,
                        &ctx.root_path,
                        &ctx.target_dir,
                        MediaItemId::new(ctx.item.id),
                        MediaFileId::new(f.id),
                        &ctx.file.relative_path,
                        probed,
                        perms.clone(),
                        mm_cfg.chown_group.clone(),
                    )
                    .await
                {
                    summary.forced_extracted += n;
                }
                tokio::task::yield_now().await;
            }
        }

        Ok(summary)
    }
}
