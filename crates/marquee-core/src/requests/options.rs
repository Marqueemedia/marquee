//! Read-only request eligibility and per-season availability view builder.
//!
//! Owns `RequestService::get_request_options` and per-season status projection across local
//! targets, active requests, and TMDB season metadata. Does *not* mutate requests or evaluate
//! quota/grant storage rules (see `requests::service` and `requests::policy`).
//! Invariant: uses `ReadDb` exclusively; never writes to the database during options lookup.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::str::FromStr;

use chrono::Utc;
use marquee_db::entities::{
    episodes, media_external_ids, media_request_seasons, media_requests, seasons,
    version_target_episodes, version_targets,
};
use marquee_domain::{
    ExternalIdProvider, MediaItemId, MediaRequestId, MediaType, RequestStatus, VersionTargetId,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};

use super::RequestService;
use super::policy::{compute_user_quota_conn, resolve_principal_profile_grants_conn};
use super::service::request_target_media_scope;
use super::types::{
    GrantedProfileOption, RequestOptionsView, SeasonProfileStatus, SeasonRequestOption,
    SeasonRequestOptionStatus,
};
use crate::auth::AuthPrincipal;
use crate::error::CoreError;

struct SeasonMetaEntry {
    name: Option<String>,
    episode_count: Option<i32>,
    air_date: Option<String>,
}

impl RequestService {
    /// Returns the granted quality profiles, current rolling quota status, library availability,
    /// and (for TV/Anime) per-season status for `(media_type, tmdb_id)`. Uses `ReadDb` only.
    pub async fn get_request_options(
        &self,
        principal: &AuthPrincipal,
        media_type: MediaType,
        tmdb_id: i32,
    ) -> Result<RequestOptionsView, CoreError> {
        if tmdb_id <= 0 {
            return Err(CoreError::validation(
                "tmdb_id must be a positive integer",
                Some("tmdb_id"),
            ));
        }
        if !principal.has_permission("requests.create")
            && !principal.has_permission("requests.manage")
        {
            return Err(CoreError::Forbidden(
                "Missing required permission 'requests.create'".to_string(),
            ));
        }

        let settings = self.get_settings().await?;
        let conn = self.db.read().conn();

        let (grants, profile_names) =
            resolve_principal_profile_grants_conn(conn, principal, media_type).await?;
        let quota = compute_user_quota_conn(conn, principal, &settings, Utc::now()).await?;

        // Check local catalog presence.
        let provider = ExternalIdProvider::tmdb_for(media_type);
        let media_item_id = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
            .filter(media_external_ids::Column::ExternalId.eq(tmdb_id.to_string()))
            .one(conn)
            .await?
            .map(|row| MediaItemId::new(row.media_item_id));

        let targets = if let Some(mid) = media_item_id {
            version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.eq(mid.as_i64()))
                .all(conn)
                .await?
        } else {
            Vec::new()
        };

        // Active requests for this (media_type scope, tmdb_id) across all users (so duplicates are clear).
        let (_, scope_types) = request_target_media_scope(media_type);
        let active_reqs = media_requests::Entity::find()
            .filter(media_requests::Column::MediaType.is_in(scope_types.iter().copied()))
            .filter(media_requests::Column::TmdbId.eq(tmdb_id))
            .filter(media_requests::Column::Status.is_in([
                RequestStatus::Pending.as_str(),
                RequestStatus::Approved.as_str(),
                RequestStatus::Processing.as_str(),
                RequestStatus::PartiallyAvailable.as_str(),
                RequestStatus::Available.as_str(),
            ]))
            .order_by_desc(media_requests::Column::CreatedAt)
            .all(conn)
            .await?;

        let active_req_ids: Vec<i64> = active_reqs.iter().map(|r| r.id).collect();
        let mut active_req_seasons = Vec::new();
        for chunk in active_req_ids.chunks(500) {
            let rows = media_request_seasons::Entity::find()
                .filter(media_request_seasons::Column::RequestId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            active_req_seasons.extend(rows);
        }

        let can_manage = principal.has_permission("requests.manage");
        let principal_uid = principal.user_id.to_string();
        let req_by_id: HashMap<i64, &media_requests::Model> =
            active_reqs.iter().map(|r| (r.id, r)).collect();

        // Map (profile_id, season_number) -> (visible_request_id, status)
        let mut active_season_req: HashMap<(i64, i32), (Option<MediaRequestId>, RequestStatus)> =
            HashMap::new();
        for sr in &active_req_seasons {
            if let Some(parent) = req_by_id.get(&sr.request_id)
                && let Ok(st) = RequestStatus::from_str(&sr.status)
            {
                let visible_rid = (can_manage || parent.user_id == principal_uid)
                    .then_some(MediaRequestId::new(parent.id));
                active_season_req
                    .entry((parent.quality_profile_id, sr.season_number))
                    .or_insert((visible_rid, st));
            }
        }

        let daily_profile_ids: HashSet<i64> = if media_type == MediaType::Series && !grants.is_empty()
        {
            let grant_ids: Vec<i64> = grants
                .iter()
                .map(|g| g.quality_profile_id.as_i64())
                .collect();
            let mut set: HashSet<i64> = marquee_db::entities::libraries::Entity::find()
                .filter(marquee_db::entities::libraries::Column::MediaType.eq("series"))
                .filter(marquee_db::entities::libraries::Column::Enabled.eq(true))
                .all(conn)
                .await?
                .into_iter()
                .filter_map(|l| l.default_daily_quality_profile_id)
                .collect();
            let qps = marquee_db::entities::quality_profiles::Entity::find()
                .filter(marquee_db::entities::quality_profiles::Column::Id.is_in(grant_ids))
                .all(conn)
                .await?;
            for qp in qps {
                if qp.mode.eq_ignore_ascii_case("simple")
                    && qp
                        .simple_config_json
                        .as_deref()
                        .and_then(|raw| {
                            serde_json::from_str::<marquee_domain::quality::SimpleProfileConfig>(
                                raw,
                            )
                            .ok()
                        })
                        .is_some_and(|c| c.enabled && c.archetype.eq_ignore_ascii_case("tv_daily"))
                {
                    set.insert(qp.id);
                }
            }
            set
        } else {
            HashSet::new()
        };

        // Build per-profile options, checking ALL targets matching each quality profile.
        let mut profile_options = Vec::with_capacity(grants.len());
        for g in &grants {
            let pid = g.quality_profile_id.as_i64();
            let matching_targets: Vec<&version_targets::Model> = targets
                .iter()
                .filter(|t| t.quality_profile_id == Some(pid))
                .collect();
            let already_available = match media_type {
                MediaType::Movie => matching_targets.iter().any(|t| t.file_count > 0),
                MediaType::Series | MediaType::Anime => matching_targets.iter().any(|t| {
                    t.monitored_episode_count > 0
                        && t.missing_monitored_count == 0
                        && t.available_episode_count > 0
                }),
            };
            let primary_target = matching_targets.first().copied();
            let existing_req = active_reqs.iter().find(|r| r.quality_profile_id == pid);
            let existing_request_status =
                existing_req.and_then(|r| RequestStatus::from_str(&r.status).ok());
            profile_options.push(GrantedProfileOption {
                quality_profile_id: g.quality_profile_id,
                name: profile_names
                    .get(&pid)
                    .cloned()
                    .unwrap_or_else(|| format!("Profile #{pid}")),
                auto_approve: g.auto_approve,
                already_available,
                already_requested: existing_req.is_some(),
                existing_request_status,
                existing_target_id: primary_target.map(|t| VersionTargetId::new(t.id)),
                is_daily_preset: daily_profile_ids.contains(&pid),
            });
        }

        // Build per-season options for Series/Anime (also resolves daily talk/news hint from local
        // `series_details` or TMDB `show_type` + genres so external requests auto-select Daily presets).
        let (seasons_out, is_daily_series) =
            if matches!(media_type, MediaType::Series | MediaType::Anime) {
                self.build_season_options(
                    media_item_id,
                    tmdb_id,
                    &targets,
                    &grants,
                    &active_season_req,
                )
                .await?
            } else {
                (Vec::new(), false)
            };

        let missing_prequels = self
            .find_missing_prequels(media_type, tmdb_id)
            .await
            .unwrap_or_default();

        Ok(RequestOptionsView {
            requests_enabled: settings.enabled,
            allow_requester_note: settings.allow_requester_note,
            media_type,
            tmdb_id,
            in_library: media_item_id.is_some(),
            media_item_id,
            is_daily_series,
            missing_prequels,
            profiles: profile_options,
            seasons: seasons_out,
            quota,
        })
    }

    async fn build_season_options(
        &self,
        media_item_id: Option<MediaItemId>,
        tmdb_id: i32,
        targets: &[version_targets::Model],
        grants: &[marquee_domain::EffectiveProfileGrant],
        active_season_req: &HashMap<(i64, i32), (Option<MediaRequestId>, RequestStatus)>,
    ) -> Result<(Vec<SeasonRequestOption>, bool), CoreError> {
        let conn = self.db.read().conn();
        let mut season_meta: BTreeMap<i32, SeasonMetaEntry> = BTreeMap::new();
        let mut episodes_by_season: HashMap<i32, Vec<i64>> = HashMap::new();
        let mut have_by_target: HashMap<i64, HashSet<i64>> = HashMap::new();
        let mut is_daily_series = false;

        if let Some(mid) = media_item_id {
            if let Some(sd) = marquee_db::entities::series_details::Entity::find_by_id(mid.as_i64())
                .one(conn)
                .await?
            {
                is_daily_series = sd.series_type.eq_ignore_ascii_case("daily");
            }
            let local_seasons = seasons::Entity::find()
                .filter(seasons::Column::MediaItemId.eq(mid.as_i64()))
                .order_by_asc(seasons::Column::SeasonNumber)
                .all(conn)
                .await?;
            let local_eps = episodes::Entity::find()
                .filter(episodes::Column::MediaItemId.eq(mid.as_i64()))
                .all(conn)
                .await?;
            for ep in local_eps {
                episodes_by_season
                    .entry(ep.season_number)
                    .or_default()
                    .push(ep.id);
            }
            for s in local_seasons {
                let ep_cnt = episodes_by_season
                    .get(&s.season_number)
                    .map(|v| v.len() as i32);
                season_meta.insert(
                    s.season_number,
                    SeasonMetaEntry {
                        name: s.name,
                        episode_count: ep_cnt,
                        air_date: s.air_date,
                    },
                );
            }
            let target_ids: Vec<i64> = targets.iter().map(|t| t.id).collect();
            if !target_ids.is_empty() {
                let vtes = version_target_episodes::Entity::find()
                    .filter(version_target_episodes::Column::VersionTargetId.is_in(target_ids))
                    .filter(version_target_episodes::Column::HasFile.eq(true))
                    .all(conn)
                    .await?;
                for vte in vtes {
                    have_by_target
                        .entry(vte.version_target_id)
                        .or_default()
                        .insert(vte.episode_id);
                }
            }
        }

        if season_meta.is_empty()
            && let Ok(client) = self.settings.tmdb_client().await
            && let Ok(tv) = client.tv_details(tmdb_id).await
        {
            if media_item_id.is_none() {
                is_daily_series = tv.show_type.as_deref().is_some_and(|st| {
                    matches!(st.trim().to_ascii_lowercase().as_str(), "talk show" | "news")
                }) || tv.genres.iter().any(|g| {
                    matches!(g.trim().to_ascii_lowercase().as_str(), "talk" | "news")
                });
            }
            for s in tv.seasons {
                season_meta.entry(s.season_number).or_insert(SeasonMetaEntry {
                    name: s.name,
                    episode_count: None,
                    air_date: s.air_date,
                });
            }
        }

        // Include any season numbers present in active requests even if TMDB wasn't reached.
        for &(_, sn) in active_season_req.keys() {
            season_meta.entry(sn).or_insert(SeasonMetaEntry {
                name: None,
                episode_count: None,
                air_date: None,
            });
        }

        let options = season_meta
            .into_iter()
            .map(|(sn, meta)| {
                let ep_ids = episodes_by_season
                    .get(&sn)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let profiles = grants
                    .iter()
                    .map(|g| {
                        let pid = g.quality_profile_id.as_i64();
                        let matching_targets: Vec<&version_targets::Model> = targets
                            .iter()
                            .filter(|t| t.quality_profile_id == Some(pid))
                            .collect();
                        let (status, request_id) =
                            if !matching_targets.is_empty() && !ep_ids.is_empty() {
                                // Take the best availability across all targets with this profile.
                                let max_have = matching_targets
                                    .iter()
                                    .map(|vt| {
                                        have_by_target
                                            .get(&vt.id)
                                            .map(|s| {
                                                ep_ids.iter().filter(|id| s.contains(id)).count()
                                            })
                                            .unwrap_or(0)
                                    })
                                    .max()
                                    .unwrap_or(0);
                                if max_have >= ep_ids.len() {
                                    (SeasonRequestOptionStatus::Available, None)
                                } else if let Some(&(rid_opt, st)) =
                                    active_season_req.get(&(pid, sn))
                                {
                                    let opt_st = match st {
                                        RequestStatus::Available => {
                                            SeasonRequestOptionStatus::Available
                                        }
                                        RequestStatus::PartiallyAvailable => {
                                            SeasonRequestOptionStatus::PartiallyAvailable
                                        }
                                        _ => SeasonRequestOptionStatus::Requested,
                                    };
                                    (opt_st, rid_opt)
                                } else if max_have > 0 {
                                    (SeasonRequestOptionStatus::PartiallyAvailable, None)
                                } else {
                                    (SeasonRequestOptionStatus::Unrequested, None)
                                }
                            } else if let Some(&(rid_opt, st)) = active_season_req.get(&(pid, sn)) {
                                let opt_st = match st {
                                    RequestStatus::Available => {
                                        SeasonRequestOptionStatus::Available
                                    }
                                    RequestStatus::PartiallyAvailable => {
                                        SeasonRequestOptionStatus::PartiallyAvailable
                                    }
                                    _ => SeasonRequestOptionStatus::Requested,
                                };
                                (opt_st, rid_opt)
                            } else {
                                (SeasonRequestOptionStatus::Unrequested, None)
                            };
                        SeasonProfileStatus {
                            quality_profile_id: g.quality_profile_id,
                            status,
                            request_id,
                        }
                    })
                    .collect();
                SeasonRequestOption {
                    season_number: sn,
                    name: meta.name,
                    episode_count: meta.episode_count,
                    air_date: meta.air_date,
                    profiles,
                }
            })
            .collect();
        Ok((options, is_daily_series))
    }
}
