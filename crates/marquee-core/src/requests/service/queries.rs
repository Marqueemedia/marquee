//! Read-only request queries, SQL `GROUP BY` summary aggregation, and view hydration.
//!
//! Owns `list_requests`, `get_request`, `summary`, `summary_with_mine`, `load_request_view_by_id`,
//! and `is_unrestricted_manager`. Does *not* own request mutations (`create`, `moderation`).
//! Invariants: executes exclusively on `ReadDb`; `summary_with_mine` uses SQL `GROUP BY status`
//! so memory scales with status count rather than total historical requests.

use std::collections::{BTreeSet, HashMap};
use std::str::FromStr;

use chrono::Utc;
use marquee_db::entities::{media_request_seasons, media_requests, quality_profiles};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    LibraryId, MediaItemId, MediaRequestId, MediaRequestSeasonId, MediaType, QualityProfileId,
    RequestSource, RequestStatus, UserId, VersionTargetId,
};
use sea_orm::sea_query::{Expr, Func, LikeExpr};
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, EntityTrait, ExprTrait, PaginatorTrait, QueryFilter,
    QueryOrder, QuerySelect,
};

use super::super::RequestService;
use super::super::policy::is_unrestricted_manager;
use super::super::types::{
    MediaRequestView, RequestFilter, RequestSeasonView, RequestSummaryView, RequesterOptionView,
};
use super::SQL_IN_CHUNK_SIZE;
use crate::auth::AuthPrincipal;
use crate::error::CoreError;
use crate::iam::IamService;

fn escape_like_contains(needle: &str) -> String {
    let mut out = String::with_capacity(needle.len() + 4);
    out.push('%');
    for ch in needle.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.push('%');
    out
}

fn add_status_count(summary: &mut RequestSummaryView, status: &str, count: i64) {
    let n = u64::try_from(count).unwrap_or(0);
    summary.total = summary.total.saturating_add(n);
    match RequestStatus::from_str(status) {
        Ok(RequestStatus::Pending) => summary.pending = summary.pending.saturating_add(n),
        Ok(RequestStatus::Approved) => summary.approved = summary.approved.saturating_add(n),
        Ok(RequestStatus::Processing) => summary.processing = summary.processing.saturating_add(n),
        Ok(RequestStatus::PartiallyAvailable) => {
            summary.partially_available = summary.partially_available.saturating_add(n);
        }
        Ok(RequestStatus::Available) => summary.available = summary.available.saturating_add(n),
        Ok(RequestStatus::Declined) => summary.declined = summary.declined.saturating_add(n),
        Ok(RequestStatus::Cancelled) => summary.cancelled = summary.cancelled.saturating_add(n),
        Ok(RequestStatus::Failed) => summary.failed = summary.failed.saturating_add(n),
        Ok(RequestStatus::Archived) | Err(_) => {}
    }
}

async fn query_status_summary<C: ConnectionTrait>(
    conn: &C,
    user_id_filter: Option<&str>,
) -> Result<RequestSummaryView, CoreError> {
    let mut query = media_requests::Entity::find()
        .select_only()
        .column(media_requests::Column::Status)
        .expr(Expr::col(media_requests::Column::Id).count());
    if let Some(uid) = user_id_filter {
        query = query.filter(media_requests::Column::UserId.eq(uid));
    }
    let grouped: Vec<(String, i64)> = query
        .group_by(media_requests::Column::Status)
        .into_tuple()
        .all(conn)
        .await?;

    let mut summary = RequestSummaryView::default();
    for (status, count) in grouped {
        add_status_count(&mut summary, &status, count);
    }
    Ok(summary)
}

impl RequestService {
    /// Paginated list of media requests (`ReadDb` only). Non-managers are strictly scoped to
    /// their own requests.
    pub async fn list_requests(
        &self,
        principal: &AuthPrincipal,
        filter: RequestFilter,
        page: PageRequest,
    ) -> Result<Paginated<MediaRequestView>, CoreError> {
        let can_manage = principal.has_permission("requests.manage");
        if !can_manage && !principal.has_permission("requests.create") {
            return Err(CoreError::Forbidden(
                "Missing required permission 'requests.create'".to_string(),
            ));
        }

        let conn = self.db.read().conn();
        let page = page.normalized();
        let mut cond = Condition::all();

        if !can_manage || filter.mine {
            cond = cond.add(media_requests::Column::UserId.eq(principal.user_id.to_string()));
        } else if let Some(uid) = filter.user_id {
            cond = cond.add(media_requests::Column::UserId.eq(uid.to_string()));
        }

        if let Some(status) = filter.status {
            cond = cond.add(media_requests::Column::Status.eq(status.as_str()));
        }
        if let Some(mt) = filter.media_type {
            cond = cond.add(media_requests::Column::MediaType.eq(mt.as_str()));
        }
        if let Some(tmdb_id) = filter.tmdb_id {
            cond = cond.add(media_requests::Column::TmdbId.eq(tmdb_id));
        }
        if let Some(ref raw_q) = filter.q {
            let trimmed: String = raw_q.trim().chars().take(100).collect();
            if !trimmed.is_empty() {
                let lower = trimmed.to_lowercase();
                let pattern = escape_like_contains(&lower);
                cond = cond.add(
                    Expr::expr(Func::lower(Expr::col(media_requests::Column::Title)))
                        .like(LikeExpr::new(pattern).escape('\\')),
                );
            }
        }

        let paginator = media_requests::Entity::find()
            .filter(cond)
            .order_by_desc(media_requests::Column::CreatedAt)
            .order_by_desc(media_requests::Column::Id)
            .paginate(conn, page.page_size);
        let total = paginator.num_items().await?;
        let rows = paginator.fetch_page(page.page.saturating_sub(1)).await?;

        let views = hydrate_request_views(conn, rows).await?;
        Ok(Paginated::new(views, page, total))
    }

    pub async fn get_request(
        &self,
        principal: &AuthPrincipal,
        id: MediaRequestId,
    ) -> Result<MediaRequestView, CoreError> {
        let view = self.load_request_view_by_id(id).await?;
        if view.user_id != principal.user_id && !principal.has_permission("requests.manage") {
            return Err(CoreError::Forbidden(
                "You do not have permission to view this request".to_string(),
            ));
        }
        Ok(view)
    }

    /// Status counts for dashboard / navigation badges (`ReadDb` only).
    pub async fn summary(
        &self,
        principal: &AuthPrincipal,
        mine_only: bool,
    ) -> Result<RequestSummaryView, CoreError> {
        let (scope, mine) = self.summary_with_mine(principal).await?;
        Ok(if mine_only { mine } else { scope })
    }

    /// Computes both the principal's visible scope summary and their own (`mine`) summary via
    /// SQL `GROUP BY status` aggregates (`ReadDb` only).
    pub async fn summary_with_mine(
        &self,
        principal: &AuthPrincipal,
    ) -> Result<(RequestSummaryView, RequestSummaryView), CoreError> {
        let can_manage = principal.has_permission("requests.manage");
        if !can_manage && !principal.has_permission("requests.create") {
            return Err(CoreError::Forbidden(
                "Missing required permission 'requests.create'".to_string(),
            ));
        }

        let conn = self.db.read().conn();
        let uid_str = principal.user_id.to_string();
        if !can_manage {
            let mine = query_status_summary(conn, Some(&uid_str)).await?;
            return Ok((mine.clone(), mine));
        }
        let scope = query_status_summary(conn, None).await?;
        let mine = query_status_summary(conn, Some(&uid_str)).await?;
        Ok((scope, mine))
    }

    pub(crate) async fn load_request_view_by_id(
        &self,
        id: MediaRequestId,
    ) -> Result<MediaRequestView, CoreError> {
        let conn = self.db.read().conn();
        let Some(row) = media_requests::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Request {} not found",
                id.as_i64()
            )));
        };
        let mut views = hydrate_request_views(conn, vec![row]).await?;
        views.pop().ok_or_else(|| {
            CoreError::Internal(anyhow::anyhow!("Failed to hydrate request {}", id.as_i64()))
        })
    }

    /// Lists user accounts for request manager filter and on-behalf-of pickers (`ReadDb` only).
    pub async fn list_requesters(
        &self,
        principal: &AuthPrincipal,
    ) -> Result<Vec<RequesterOptionView>, CoreError> {
        principal.require_permission("requests.manage")?;
        let summaries =
            IamService::batch_user_rbac_summaries_conn(self.db.read().conn()).await?;
        Ok(summaries
            .into_iter()
            .map(|u| RequesterOptionView {
                user_id: u.id,
                username: u.username,
                disabled: u.disabled,
            })
            .collect())
    }

    /// Returns whether `principal` is an unrestricted manager (`Admin` or `requests.manage` +
    /// `library.manage`). Exposed for UI/API capability checks.
    pub fn is_unrestricted_manager(principal: &AuthPrincipal) -> bool {
        is_unrestricted_manager(principal)
    }
}

async fn hydrate_request_views<C: ConnectionTrait>(
    conn: &C,
    rows: Vec<media_requests::Model>,
) -> Result<Vec<MediaRequestView>, CoreError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }

    let req_ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let user_ids: Vec<String> = rows
        .iter()
        .flat_map(|r| std::iter::once(r.user_id.clone()).chain(r.reviewed_by.clone()))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let profile_ids: Vec<i64> = rows
        .iter()
        .map(|r| r.quality_profile_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let usernames = IamService::batch_usernames_conn(conn, &user_ids).await?;

    let mut profile_names: HashMap<i64, String> = HashMap::new();
    for chunk in profile_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let p_rows = quality_profiles::Entity::find()
            .filter(quality_profiles::Column::Id.is_in(chunk.to_vec()))
            .all(conn)
            .await?;
        for p in p_rows {
            profile_names.insert(p.id, p.name);
        }
    }

    let mut seasons_by_req: HashMap<i64, Vec<RequestSeasonView>> = HashMap::new();
    for chunk in req_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let s_rows = media_request_seasons::Entity::find()
            .filter(media_request_seasons::Column::RequestId.is_in(chunk.to_vec()))
            .order_by_asc(media_request_seasons::Column::SeasonNumber)
            .all(conn)
            .await?;
        for s in s_rows {
            let status = RequestStatus::from_str(&s.status).unwrap_or(RequestStatus::Pending);
            seasons_by_req
                .entry(s.request_id)
                .or_default()
                .push(RequestSeasonView {
                    id: MediaRequestSeasonId::new(s.id),
                    season_number: s.season_number,
                    status,
                });
        }
    }

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let user_id = row.user_id.parse::<UserId>().map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "invalid user_id '{}' on request {}: {e}",
                row.user_id,
                row.id
            ))
        })?;
        let reviewed_by = row
            .reviewed_by
            .as_deref()
            .and_then(|s| s.parse::<UserId>().ok());
        let reviewed_by_username = row
            .reviewed_by
            .as_deref()
            .and_then(|s| usernames.get(s).cloned());
        let username = usernames
            .get(&row.user_id)
            .cloned()
            .unwrap_or_else(|| "Unknown".to_string());
        let quality_profile_name = profile_names
            .get(&row.quality_profile_id)
            .cloned()
            .unwrap_or_else(|| format!("Profile #{}", row.quality_profile_id));

        out.push(MediaRequestView {
            id: MediaRequestId::new(row.id),
            user_id,
            username,
            media_type: MediaType::from_str(&row.media_type)?,
            tmdb_id: row.tmdb_id,
            tvdb_id: row.tvdb_id,
            imdb_id: row.imdb_id,
            title: row.title,
            year: row.year,
            poster_url: row.poster_url,
            quality_profile_id: QualityProfileId::new(row.quality_profile_id),
            quality_profile_name,
            target_library_id: row.target_library_id.map(LibraryId::new),
            media_item_id: row.media_item_id.map(MediaItemId::new),
            version_target_id: row.version_target_id.map(VersionTargetId::new),
            status: RequestStatus::from_str(&row.status)?,
            source: RequestSource::from_str(&row.source)?,
            monitor_future_seasons: row.monitor_future_seasons,
            note: row.note,
            reviewed_by,
            reviewed_by_username,
            reviewed_at: row.reviewed_at.map(|ts| ts.with_timezone(&Utc)),
            decline_reason: row.decline_reason,
            failure_reason: row.failure_reason,
            seasons: seasons_by_req.remove(&row.id).unwrap_or_default(),
            created_at: row.created_at.with_timezone(&Utc),
            updated_at: row.updated_at.with_timezone(&Utc),
        });
    }

    Ok(out)
}
