//! Download blocklist CRUD, filtering, bulk deletion, and release lookup on `AcquisitionService`.
//!
//! Owns `download_blocklist` queries/mutations and `find_existing_blocklist_id_tx`.
//! Does *not* own activity history (`history::mod`) or episode join-table primitives
//! (`history::episodes`).
//! Invariants: read queries use `ReadDb`; case-insensitive release/download ID matching stays
//! SQLite/PostgreSQL portable; chunked deletes stay within SQLite's 999 bind parameter cap.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use marquee_db::PgLockExt;
use marquee_db::entities::{download_blocklist, episodes, media_items, version_targets};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{BlocklistId, DownloadProtocol, EpisodeId, MediaItemId, MediaType};
use marquee_integrations::downloads::normalize_infohash;
use sea_orm::sea_query::{Expr, ExprTrait, Func, JoinType, Order, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseTransaction, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};

use super::episodes::{load_blocklist_episodes_map, record_blocklist_episodes_tx};
use crate::acquisition::AcquisitionService;
use crate::acquisition::types::{
    AddBlocklistInput, BlocklistEntryView, BlocklistFilter, BlocklistSortKey,
};
use crate::read_models::SortDirection;
use crate::acquisition::validation::{
    SQL_IN_CHUNK_SIZE, clean_opt, model_to_blocklist_view, validate_required_name,
};
use crate::error::{CoreError, is_foreign_key_violation};

/// Normalizes a release title for protocol-aware blocklist comparison:
/// trims, strips trailing `.nzb` / `.torrent` (case-insensitive), folds `.` / `_` / whitespace
/// runs into single spaces, and applies Unicode lowercasing (parity across SQLite and PostgreSQL).
pub(in crate::acquisition) fn normalize_blocklist_title(raw: &str) -> String {
    let mut s = raw.trim();
    for suffix in [".nzb", ".torrent"] {
        let sb = s.as_bytes();
        let xb = suffix.as_bytes();
        if sb.len() > xb.len() && sb[sb.len() - xb.len()..].eq_ignore_ascii_case(xb) {
            s = s[..s.len() - xb.len()].trim_end();
            break;
        }
    }
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.chars() {
        let mapped = if ch == '.' || ch == '_' || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if mapped == ' ' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lc in mapped.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Normalizes a torrent infohash (Base32 -> 40-char lowercase hex, 40/64-char hex -> lowercase)
/// or falls back to trimmed Unicode lowercasing for non-hex Usenet/external download IDs.
pub(in crate::acquisition) fn normalize_blocklist_hash(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(norm) = normalize_infohash(trimmed) {
        return Some(norm);
    }
    Some(trimmed.to_lowercase())
}

/// Matches two normalized blocklist hashes with bidirectional BitTorrent v2 64<->40 hex prefix parity.
pub(in crate::acquisition) fn blocklist_hashes_match(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let is_hex = |s: &str| s.bytes().all(|x| x.is_ascii_hexdigit());
    if a.len() == 64 && b.len() == 40 && is_hex(a) && is_hex(b) {
        return a.starts_with(b);
    }
    if b.len() == 64 && a.len() == 40 && is_hex(a) && is_hex(b) {
        return b.starts_with(a);
    }
    false
}

/// Protocol-aware in-memory matcher built from `download_blocklist` rows.
#[derive(Default)]
pub(in crate::acquisition) struct BlocklistMatcher {
    titles: HashMap<DownloadProtocol, HashSet<String>>,
    hashes: HashMap<DownloadProtocol, HashSet<String>>,
    /// 40-char truncated prefixes of 64-char BitTorrent v2 hashes for O(1) lookup.
    v2_prefixes: HashMap<DownloadProtocol, HashSet<String>>,
}

impl BlocklistMatcher {
    pub(in crate::acquisition) fn from_rows(rows: &[download_blocklist::Model]) -> Self {
        let mut matcher = Self::default();
        for b in rows {
            let Ok(proto) = b.protocol.parse::<DownloadProtocol>() else {
                continue;
            };
            matcher.insert(proto, &b.release_title, b.download_id.as_deref());
        }
        matcher
    }

    pub(in crate::acquisition) fn insert(
        &mut self,
        protocol: DownloadProtocol,
        release_title: &str,
        download_id: Option<&str>,
    ) {
        let title_norm = normalize_blocklist_title(release_title);
        if !title_norm.is_empty() {
            self.titles.entry(protocol).or_default().insert(title_norm);
        }
        if let Some(raw) = download_id
            && let Some(h) = normalize_blocklist_hash(raw)
        {
            if h.len() == 64 && h.bytes().all(|x| x.is_ascii_hexdigit()) {
                self.v2_prefixes
                    .entry(protocol)
                    .or_default()
                    .insert(h[..40].to_string());
            }
            self.hashes.entry(protocol).or_default().insert(h);
        }
    }

    pub(in crate::acquisition) fn is_blocked(
        &self,
        protocol: DownloadProtocol,
        release_title: &str,
        download_id: Option<&str>,
    ) -> bool {
        let title_norm = normalize_blocklist_title(release_title);
        if !title_norm.is_empty()
            && self
                .titles
                .get(&protocol)
                .is_some_and(|set| set.contains(&title_norm))
        {
            return true;
        }
        if let Some(raw) = download_id
            && let Some(h) = normalize_blocklist_hash(raw)
        {
            if let Some(set) = self.hashes.get(&protocol) {
                if set.contains(&h) {
                    return true;
                }
                if h.len() == 64
                    && h.bytes().all(|x| x.is_ascii_hexdigit())
                    && set.contains(&h[..40])
                {
                    return true;
                }
            }
            if h.len() == 40
                && h.bytes().all(|x| x.is_ascii_hexdigit())
                && self
                    .v2_prefixes
                    .get(&protocol)
                    .is_some_and(|set| set.contains(&h))
            {
                return true;
            }
        }
        false
    }
}

fn build_blocklist_condition(filter: &BlocklistFilter) -> Condition {
    let mut cond = Condition::all();
    if let Some(mid) = filter.media_item_id {
        cond = cond.add(download_blocklist::Column::MediaItemId.eq(mid.as_i64()));
    }
    if let Some(ref protos) = filter.protocols
        && !protos.is_empty()
    {
        let strs: Vec<&str> = protos.iter().copied().map(DownloadProtocol::as_str).collect();
        cond = cond.add(download_blocklist::Column::Protocol.is_in(strs));
    }
    if filter.library_id.is_some()
        || filter
            .media_types
            .as_ref()
            .is_some_and(|mts| !mts.is_empty())
    {
        let mut media_sub = Query::select();
        media_sub
            .column((media_items::Entity, media_items::Column::Id))
            .from(media_items::Entity);
        if let Some(lib_id) = filter.library_id {
            media_sub.join(
                JoinType::InnerJoin,
                version_targets::Entity,
                Expr::col((version_targets::Entity, version_targets::Column::MediaItemId))
                    .equals((media_items::Entity, media_items::Column::Id)),
            );
            media_sub.and_where(
                Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                    .eq(lib_id.as_i64()),
            );
        }
        if let Some(ref mts) = filter.media_types
            && !mts.is_empty()
        {
            let mt_strs: Vec<&str> = mts.iter().copied().map(MediaType::as_str).collect();
            media_sub.and_where(
                Expr::col((media_items::Entity, media_items::Column::MediaType)).is_in(mt_strs),
            );
        }
        cond = cond.add(download_blocklist::Column::MediaItemId.in_subquery(media_sub));
    }
    cond
}

pub(in crate::acquisition) async fn find_existing_blocklist_id_tx(
    tx: &DatabaseTransaction,
    media_item_id: Option<i64>,
    release_title: &str,
    download_id: Option<&str>,
) -> Result<Option<BlocklistId>, sea_orm::DbErr> {
    let trimmed_title = release_title.trim();
    let mut cond = Condition::all().add(
        Expr::expr(Func::lower(Expr::col(
            download_blocklist::Column::ReleaseTitle,
        )))
        .eq(Func::lower(Expr::val(trimmed_title))),
    );
    match media_item_id {
        Some(mid) => cond = cond.add(download_blocklist::Column::MediaItemId.eq(mid)),
        None => cond = cond.add(download_blocklist::Column::MediaItemId.is_null()),
    }
    match download_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| normalize_infohash(s).unwrap_or_else(|| s.to_string()))
    {
        Some(did) => {
            cond = cond.add(
                Expr::expr(Func::lower(Expr::col(
                    download_blocklist::Column::DownloadId,
                )))
                .eq(Func::lower(Expr::val(did))),
            );
        }
        None => cond = cond.add(download_blocklist::Column::DownloadId.is_null()),
    }
    let found = download_blocklist::Entity::find()
        .select_only()
        .column(download_blocklist::Column::Id)
        .filter(cond)
        .limit(1)
        .into_tuple::<i64>()
        .one(tx)
        .await?;
    Ok(found.map(BlocklistId::new))
}

impl AcquisitionService {
    pub async fn get_blocklist_entry(
        &self,
        id: BlocklistId,
    ) -> Result<Option<BlocklistEntryView>, CoreError> {
        let conn = self.db.read().conn();
        let Some(row) = download_blocklist::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
        else {
            return Ok(None);
        };
        let mut view = model_to_blocklist_view(row);
        if let Some(eps) = load_blocklist_episodes_map(conn, &[view.id.as_i64()])
            .await?
            .remove(&view.id.as_i64())
        {
            view.episode_ids = eps;
        }
        Ok(Some(view))
    }

    /// Batch-loads blocklist entries (with episode links) by IDs using chunked `ReadDb` queries.
    pub async fn get_blocklist_entries_by_ids(
        &self,
        ids: &[BlocklistId],
    ) -> Result<Vec<BlocklistEntryView>, CoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut raw_ids: Vec<i64> = ids.iter().map(|id| id.as_i64()).collect();
        raw_ids.sort_unstable();
        raw_ids.dedup();
        let conn = self.db.read().conn();
        let mut items = Vec::with_capacity(raw_ids.len());
        for chunk in raw_ids.chunks(SQL_IN_CHUNK_SIZE) {
            let rows = download_blocklist::Entity::find()
                .filter(download_blocklist::Column::Id.is_in(chunk.iter().copied()))
                .all(conn)
                .await?;
            items.extend(rows.into_iter().map(model_to_blocklist_view));
        }
        let bl_ids: Vec<i64> = items.iter().map(|i| i.id.as_i64()).collect();
        if !bl_ids.is_empty() {
            let mut eps_map = load_blocklist_episodes_map(conn, &bl_ids).await?;
            for item in &mut items {
                if let Some(eps) = eps_map.remove(&item.id.as_i64()) {
                    item.episode_ids = eps;
                }
            }
        }
        Ok(items)
    }

    pub async fn list_blocklist(
        &self,
        media_item_id: Option<MediaItemId>,
        page: PageRequest,
    ) -> Result<Paginated<BlocklistEntryView>, CoreError> {
        self.list_blocklist_filtered(
            BlocklistFilter {
                media_item_id,
                ..Default::default()
            },
            page,
        )
        .await
    }

    pub async fn list_blocklist_filtered(
        &self,
        filter: BlocklistFilter,
        page: PageRequest,
    ) -> Result<Paginated<BlocklistEntryView>, CoreError> {
        let conn = self.db.read().conn();
        let norm = page.normalized();
        let cond = build_blocklist_condition(&filter);
        let total = download_blocklist::Entity::find()
            .filter(cond.clone())
            .count(conn)
            .await?;
        let order = match filter.sort_direction {
            SortDirection::Asc => Order::Asc,
            SortDirection::Desc => Order::Desc,
        };
        let mut query = download_blocklist::Entity::find().filter(cond);
        query = match filter.sort_key {
            BlocklistSortKey::Date => {
                query.order_by(download_blocklist::Column::CreatedAt, order.clone())
            }
            BlocklistSortKey::SourceTitle => query.order_by(
                Expr::expr(Func::lower(Expr::col(
                    download_blocklist::Column::ReleaseTitle,
                ))),
                order.clone(),
            ),
            BlocklistSortKey::Indexer => query.order_by(
                Expr::expr(Func::lower(Func::coalesce([
                    Expr::col(download_blocklist::Column::IndexerName),
                    Expr::val(""),
                ]))),
                order.clone(),
            ),
            BlocklistSortKey::Protocol => {
                query.order_by(download_blocklist::Column::Protocol, order.clone())
            }
        };
        let rows = query
            .order_by(download_blocklist::Column::Id, order)
            .offset(norm.offset)
            .limit(norm.page_size)
            .all(conn)
            .await?;
        let mut items: Vec<BlocklistEntryView> =
            rows.into_iter().map(model_to_blocklist_view).collect();
        let bl_ids: Vec<i64> = items.iter().map(|i| i.id.as_i64()).collect();
        if !bl_ids.is_empty() {
            let mut eps_map = load_blocklist_episodes_map(conn, &bl_ids).await?;
            for item in &mut items {
                if let Some(eps) = eps_map.remove(&item.id.as_i64()) {
                    item.episode_ids = eps;
                }
            }
        }
        Ok(Paginated::new(items, norm, total))
    }

    pub async fn add_blocklist_entry(
        &self,
        input: AddBlocklistInput,
    ) -> Result<BlocklistEntryView, CoreError> {
        let title = validate_required_name(&input.release_title, 512, "release_title")?;
        let reason = validate_required_name(&input.reason, 512, "reason")?;
        let now = Utc::now().fixed_offset();

        const MAX_BLOCKLIST_EPISODE_IDS: usize = 500;
        if input.episode_ids.iter().any(|e| e.as_i64() <= 0) {
            return Err(CoreError::validation(
                "Episode IDs must be positive integers",
                Some("episode_ids"),
            ));
        }
        let mut ep_ids_raw: Vec<i64> = input.episode_ids.iter().map(|e| e.as_i64()).collect();
        ep_ids_raw.sort_unstable();
        ep_ids_raw.dedup();
        if ep_ids_raw.len() > MAX_BLOCKLIST_EPISODE_IDS {
            return Err(CoreError::validation(
                format!("episode_ids must contain at most {MAX_BLOCKLIST_EPISODE_IDS} entries"),
                Some("episode_ids"),
            ));
        }
        let saved = self
            .db
            .write_tx_retry(|tx| {
                let title = title.clone();
                let reason = reason.clone();
                let indexer_name = clean_opt(input.indexer_name.clone(), 128);
                let download_id = if input.protocol == DownloadProtocol::Torrent {
                    input
                        .download_id
                        .as_deref()
                        .and_then(normalize_infohash)
                        .or_else(|| clean_opt(input.download_id.clone(), 255))
                } else {
                    clean_opt(input.download_id.clone(), 255)
                };
                let ep_ids_raw = ep_ids_raw.clone();
                Box::pin(async move {
                    let mut effective_media_item_id = input.media_item_id.map(MediaItemId::as_i64);
                    if let Some(media_id) = effective_media_item_id
                        && media_items::Entity::find_by_id(media_id)
                            .lock_shared_pg(tx)
                            .one(tx)
                            .await?
                            .is_none()
                    {
                        return Err(CoreError::NotFound(format!(
                            "Media item {media_id} not found"
                        )));
                    }
                    if !ep_ids_raw.is_empty() {
                        let found: HashMap<i64, i64> = episodes::Entity::find()
                            .select_only()
                            .column(episodes::Column::Id)
                            .column(episodes::Column::MediaItemId)
                            .filter(episodes::Column::Id.is_in(ep_ids_raw.clone()))
                            .into_tuple::<(i64, i64)>()
                            .all(tx)
                            .await?
                            .into_iter()
                            .collect();
                        let mut inferred_media_id: Option<i64> = None;
                        for &eid in &ep_ids_raw {
                            let Some(&ep_media_id) = found.get(&eid) else {
                                return Err(CoreError::NotFound(format!("Episode {eid} not found")));
                            };
                            if let Some(media_id) = effective_media_item_id {
                                if ep_media_id != media_id {
                                    return Err(CoreError::validation(
                                        format!(
                                            "Episode {eid} does not belong to media item {media_id}"
                                        ),
                                        Some("episode_ids"),
                                    ));
                                }
                            } else if let Some(prev) = inferred_media_id {
                                if prev != ep_media_id {
                                    return Err(CoreError::validation(
                                        "Episodes must belong to a single media item",
                                        Some("episode_ids"),
                                    ));
                                }
                            } else {
                                inferred_media_id = Some(ep_media_id);
                            }
                        }
                        if effective_media_item_id.is_none() {
                            effective_media_item_id = inferred_media_id;
                        }
                    }
                    let inserted = download_blocklist::ActiveModel {
                        media_item_id: Set(effective_media_item_id),
                        indexer_name: Set(indexer_name),
                        protocol: Set(input.protocol.as_str().to_string()),
                        release_title: Set(title),
                        download_id: Set(download_id),
                        reason: Set(reason),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_foreign_key_violation(&e) {
                            CoreError::NotFound("Media item or episode not found".into())
                        } else {
                            CoreError::from(e)
                        }
                    })?;
                    record_blocklist_episodes_tx(tx, inserted.id, &ep_ids_raw)
                        .await
                        .map_err(|e| {
                            if is_foreign_key_violation(&e) {
                                CoreError::NotFound("Media item or episode not found".into())
                            } else {
                                CoreError::from(e)
                            }
                        })?;
                    Ok::<_, CoreError>(inserted)
                })
            })
            .await?;

        let mut view = model_to_blocklist_view(saved);
        view.episode_ids = ep_ids_raw.into_iter().map(EpisodeId::new).collect();
        Ok(view)
    }

    pub async fn delete_blocklist_entry(&self, id: BlocklistId) -> Result<(), CoreError> {
        self.db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    let res = download_blocklist::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Blocklist entry {} not found",
                            id.as_i64()
                        )));
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }

    /// Delete multiple blocklist entries atomically in a single chunked write transaction.
    pub async fn delete_blocklist_entries(&self, ids: &[BlocklistId]) -> Result<u64, CoreError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let raw_ids: Vec<i64> = ids.iter().map(|id| id.as_i64()).collect();
        self.db
            .write_tx_retry(|tx| {
                let raw_ids = raw_ids.clone();
                Box::pin(async move {
                    let mut deleted = 0u64;
                    for chunk in raw_ids.chunks(SQL_IN_CHUNK_SIZE) {
                        let res = download_blocklist::Entity::delete_many()
                            .filter(download_blocklist::Column::Id.is_in(chunk.iter().copied()))
                            .exec(tx)
                            .await?;
                        deleted = deleted.saturating_add(res.rows_affected);
                    }
                    Ok::<_, CoreError>(deleted)
                })
            })
            .await
    }

    pub async fn clear_blocklist(&self) -> Result<u64, CoreError> {
        self.clear_blocklist_filtered(BlocklistFilter::default())
            .await
    }

    pub async fn clear_blocklist_filtered(&self, filter: BlocklistFilter) -> Result<u64, CoreError> {
        let cond = build_blocklist_condition(&filter);
        self.db
            .write_tx_retry(|tx| {
                let cond = cond.clone();
                Box::pin(async move {
                    let res = download_blocklist::Entity::delete_many()
                        .filter(cond)
                        .exec(tx)
                        .await?;
                    Ok::<_, CoreError>(res.rows_affected)
                })
            })
            .await
    }

    pub async fn is_release_blocklisted(
        &self,
        release_title: &str,
        download_id: Option<&str>,
    ) -> Result<bool, CoreError> {
        let title = release_title.trim();
        let did = download_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| normalize_infohash(s).unwrap_or_else(|| s.to_string()));
        if title.is_empty() && did.is_none() {
            return Ok(false);
        }
        let mut cond = Condition::any();
        if !title.is_empty() {
            cond = cond.add(
                Expr::expr(Func::lower(Expr::col(
                    download_blocklist::Column::ReleaseTitle,
                )))
                .eq(Func::lower(Expr::val(title))),
            );
        }
        if let Some(ref did_norm) = did {
            let mut hash_cond = Condition::any().add(
                Expr::expr(Func::lower(Expr::col(
                    download_blocklist::Column::DownloadId,
                )))
                .eq(Func::lower(Expr::val(did_norm.as_str()))),
            );
            if did_norm.len() == 64 && did_norm.bytes().all(|x| x.is_ascii_hexdigit()) {
                hash_cond = hash_cond.add(
                    Expr::expr(Func::lower(Expr::col(
                        download_blocklist::Column::DownloadId,
                    )))
                    .eq(Func::lower(Expr::val(&did_norm[..40]))),
                );
            } else if did_norm.len() == 40 && did_norm.bytes().all(|x| x.is_ascii_hexdigit()) {
                let candidates: Vec<Option<String>> = download_blocklist::Entity::find()
                    .select_only()
                    .column(download_blocklist::Column::DownloadId)
                    .filter(download_blocklist::Column::DownloadId.is_not_null())
                    .filter(
                        Expr::expr(Func::lower(Expr::col(
                            download_blocklist::Column::DownloadId,
                        )))
                        .like(format!("{did_norm}%")),
                    )
                    .into_tuple()
                    .all(self.db.read().conn())
                    .await?;
                if candidates.into_iter().flatten().any(|bh| {
                    normalize_blocklist_hash(&bh)
                        .is_some_and(|n| blocklist_hashes_match(&n, did_norm))
                }) {
                    return Ok(true);
                }
            }
            cond = cond.add(hash_cond);
        }
        let found = download_blocklist::Entity::find()
            .select_only()
            .column(download_blocklist::Column::Id)
            .filter(cond)
            .limit(1)
            .into_tuple::<i64>()
            .one(self.db.read().conn())
            .await?;
        Ok(found.is_some())
    }

    /// Protocol-aware blocklist check scoped to a specific `media_item_id` plus global rows.
    pub(in crate::acquisition) async fn is_release_blocklisted_for_item(
        &self,
        media_item_id: i64,
        protocol: DownloadProtocol,
        release_title: &str,
        download_id: Option<&str>,
    ) -> Result<bool, CoreError> {
        let rows = download_blocklist::Entity::find()
            .filter(
                Condition::any()
                    .add(download_blocklist::Column::MediaItemId.eq(media_item_id))
                    .add(download_blocklist::Column::MediaItemId.is_null()),
            )
            .all(self.db.read().conn())
            .await?;
        if rows.is_empty() {
            return Ok(false);
        }
        Ok(BlocklistMatcher::from_rows(&rows).is_blocked(protocol, release_title, download_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocklist_matcher_is_protocol_aware_normalizes_titles_and_matches_v2_and_base32_hashes() {
        let mut m = BlocklistMatcher::default();
        // Usenet entry with Unicode, dots, and .nzb suffix
        m.insert(
            DownloadProtocol::Usenet,
            "AMÉLIE.2001.1080p.WEB-DL-GRP.nzb",
            Some("nzb-id-123"),
        );
        // Torrent entry with 32-char Base32 infohash (all 'A' -> 20 zero bytes = 40 '0' hex)
        m.insert(
            DownloadProtocol::Torrent,
            "Torrent.Only.2025.1080p-GRP",
            Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
        );
        // Torrent entry with 64-char BitTorrent v2 hash
        let v2_hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        m.insert(
            DownloadProtocol::Torrent,
            "V2.Release.2025.1080p-GRP",
            Some(v2_hash),
        );

        // Same-protocol normalized Unicode title matches (spaces, lowercase, no .nzb).
        assert!(m.is_blocked(
            DownloadProtocol::Usenet,
            "amélie 2001 1080p web-dl-grp",
            None
        ));
        // Cross-protocol title does NOT block Hybrid fallback!
        assert!(!m.is_blocked(
            DownloadProtocol::Torrent,
            "AMÉLIE.2001.1080p.WEB-DL-GRP",
            None
        ));
        assert!(!m.is_blocked(
            DownloadProtocol::Usenet,
            "Torrent.Only.2025.1080p-GRP",
            None
        ));
        // Base32 matches 40-char hex.
        assert!(m.is_blocked(
            DownloadProtocol::Torrent,
            "Renamed.Release.2025",
            Some("0000000000000000000000000000000000000000")
        ));
        // 64-char v2 hash matches 40-char truncated prefix.
        assert!(m.is_blocked(
            DownloadProtocol::Torrent,
            "Renamed.V2.2025",
            Some(&v2_hash[..40])
        ));
        // 40-char stored prefix matches incoming 64-char hash.
        let mut m2 = BlocklistMatcher::default();
        m2.insert(
            DownloadProtocol::Torrent,
            "V2.Trunc.2025",
            Some(&v2_hash[..40]),
        );
        assert!(m2.is_blocked(DownloadProtocol::Torrent, "Other", Some(v2_hash)));
        // Multi-byte UTF-8 near suffix lengths must never panic.
        assert_eq!(normalize_blocklist_title("x日本語"), "x日本語");
        assert_eq!(normalize_blocklist_title("foo.torrent.nzb"), "foo torrent");
    }
}
