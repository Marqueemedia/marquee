//! Strictly read-only (`ReadDb`) calendar projection for upcoming episode airings and movie releases.
//!
//! Owns `ReadModelService::calendar` and iCalendar feed entry assembly across `episodes`,
//! `movie_details`, `version_targets`, and `version_target_episodes`. Does *not* own calendar
//! feed token management (`auth::calendar_tokens`) or HTTP iCal rendering (`marquee-server`).
//! Invariants: queries start from indexed date-range filters and chunk `IN` lookups by `IN_CHUNK_SIZE`.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use chrono::{Days, NaiveDate, Utc};
use marquee_db::entities::{episodes, movie_details, version_target_episodes, version_targets};
use marquee_domain::{EpisodeId, LibraryId, MediaItemId, MediaType, VersionTargetId};
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter};

use super::types::CalendarEntryView;
use super::{IN_CHUNK_SIZE, ReadModelService, fetch_media_items_by_ids};
use crate::error::CoreError;

const MAX_CALENDAR_SPAN_DAYS: i64 = 366;

impl ReadModelService {
    pub async fn calendar(
        &self,
        start: NaiveDate,
        end: NaiveDate,
        include_unmonitored: bool,
    ) -> Result<Vec<CalendarEntryView>, CoreError> {
        if start > end {
            return Ok(Vec::new());
        }
        if (end - start).num_days() > MAX_CALENDAR_SPAN_DAYS {
            return Err(CoreError::validation(
                format!("Calendar range cannot exceed {MAX_CALENDAR_SPAN_DAYS} days"),
                Some("end"),
            ));
        }

        let conn = self.db.read().conn();
        let start_s = start.format("%Y-%m-%d").to_string();
        let end_s = end.format("%Y-%m-%d").to_string();

        // 1. Start from indexed date-range queries on episodes (`idx_episodes_air_date`) and
        //    movie_details (`idx_movie_details_{cinemas,digital,physical}`) so calendar and
        //    dashboard never scan the entire library.
        let ep_rows = episodes::Entity::find()
            .filter(episodes::Column::AirDate.gte(start_s.clone()))
            .filter(episodes::Column::AirDate.lte(end_s.clone()))
            .all(conn)
            .await?;

        let md_date_cond = Condition::any()
            .add(
                Condition::all()
                    .add(movie_details::Column::InCinemasDate.gte(start_s.clone()))
                    .add(movie_details::Column::InCinemasDate.lte(end_s.clone())),
            )
            .add(
                Condition::all()
                    .add(movie_details::Column::DigitalReleaseDate.gte(start_s.clone()))
                    .add(movie_details::Column::DigitalReleaseDate.lte(end_s.clone())),
            )
            .add(
                Condition::all()
                    .add(movie_details::Column::PhysicalReleaseDate.gte(start_s.clone()))
                    .add(movie_details::Column::PhysicalReleaseDate.lte(end_s.clone())),
            );
        let md_rows = movie_details::Entity::find()
            .filter(md_date_cond)
            .all(conn)
            .await?;

        if ep_rows.is_empty() && md_rows.is_empty() {
            return Ok(Vec::new());
        }

        let candidate_item_ids: Vec<i64> = ep_rows
            .iter()
            .map(|e| e.media_item_id)
            .chain(md_rows.iter().map(|m| m.media_item_id))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        // Load only targets belonging to items that actually have events in [start, end].
        let mut targets: Vec<version_targets::Model> = Vec::new();
        for chunk in candidate_item_ids.chunks(IN_CHUNK_SIZE) {
            let mut q = version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.is_in(chunk.to_vec()));
            if !include_unmonitored {
                q = q.filter(version_targets::Column::Monitored.eq(true));
            }
            targets.extend(q.all(conn).await?);
        }
        if targets.is_empty() {
            return Ok(Vec::new());
        }

        let active_item_ids: Vec<i64> = targets
            .iter()
            .map(|t| t.media_item_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let item_map = fetch_media_items_by_ids(conn, &active_item_ids).await?;

        let mut targets_by_item: HashMap<i64, Vec<&version_targets::Model>> = HashMap::new();
        for t in &targets {
            targets_by_item.entry(t.media_item_id).or_default().push(t);
        }

        let mut entries: Vec<CalendarEntryView> = Vec::new();

        // 2. Episode calendar entries
        let relevant_eps: Vec<episodes::Model> = ep_rows
            .into_iter()
            .filter(|e| targets_by_item.contains_key(&e.media_item_id))
            .collect();
        if !relevant_eps.is_empty() {
            let ep_ids: Vec<i64> = relevant_eps.iter().map(|e| e.id).collect();
            let target_id_set: HashSet<i64> = targets.iter().map(|t| t.id).collect();
            let mut vte_map: HashMap<(i64, i64), version_target_episodes::Model> = HashMap::new();
            for chunk in ep_ids.chunks(IN_CHUNK_SIZE) {
                let rows = version_target_episodes::Entity::find()
                    .filter(version_target_episodes::Column::EpisodeId.is_in(chunk.to_vec()))
                    .all(conn)
                    .await?;
                for r in rows {
                    if target_id_set.contains(&r.version_target_id) {
                        vte_map.insert((r.version_target_id, r.episode_id), r);
                    }
                }
            }

            for ep in relevant_eps {
                let Some(air_date) = ep.air_date.clone() else {
                    continue;
                };
                let Some(item) = item_map.get(&ep.media_item_id) else {
                    continue;
                };
                let mt = MediaType::from_str(&item.media_type).unwrap_or(MediaType::Series);
                if let Some(item_targets) = targets_by_item.get(&ep.media_item_id) {
                    for t in item_targets {
                        let vte = vte_map.get(&(t.id, ep.id));
                        let monitored = vte
                            .map(|v| v.monitored)
                            .unwrap_or(t.monitored && ep.season_number > 0);
                        if !include_unmonitored && !monitored {
                            continue;
                        }
                        entries.push(CalendarEntryView {
                            event_kind: "episode_air".to_string(),
                            date: air_date.clone(),
                            media_item_id: MediaItemId::new(item.id),
                            version_target_id: VersionTargetId::new(t.id),
                            library_id: LibraryId::new(t.library_id),
                            media_type: mt,
                            title: item.title.clone(),
                            poster_url: item.poster_url.clone(),
                            poster_rev: None,
                            episode_id: Some(EpisodeId::new(ep.id)),
                            season_number: Some(ep.season_number),
                            episode_number: Some(ep.episode_number),
                            episode_title: ep.title.clone(),
                            monitored,
                            has_file: vte.map(|v| v.has_file).unwrap_or(false),
                        });
                    }
                }
            }
        }

        // 3. Movie release calendar entries
        for md in md_rows {
            let Some(item) = item_map.get(&md.media_item_id) else {
                continue;
            };
            if item.media_type != MediaType::Movie.as_str() {
                continue;
            }
            let Some(item_targets) = targets_by_item.get(&md.media_item_id) else {
                continue;
            };
            let candidates = [
                ("in_cinemas", md.in_cinemas_date.as_deref()),
                ("digital_release", md.digital_release_date.as_deref()),
                ("physical_release", md.physical_release_date.as_deref()),
            ];
            for t in item_targets {
                for (kind, date_opt) in candidates {
                    if let Some(d) = date_opt
                        && d >= start_s.as_str()
                        && d <= end_s.as_str()
                    {
                        entries.push(CalendarEntryView {
                            event_kind: kind.to_string(),
                            date: d.to_string(),
                            media_item_id: MediaItemId::new(item.id),
                            version_target_id: VersionTargetId::new(t.id),
                            library_id: LibraryId::new(t.library_id),
                            media_type: MediaType::Movie,
                            title: item.title.clone(),
                            poster_url: item.poster_url.clone(),
                            poster_rev: None,
                            episode_id: None,
                            season_number: None,
                            episode_number: None,
                            episode_title: None,
                            monitored: t.monitored,
                            has_file: t.file_count > 0,
                        });
                    }
                }
            }
        }

        entries.sort_by_cached_key(|e| {
            (
                e.date.clone(),
                e.title.to_lowercase(),
                e.season_number,
                e.episode_number,
            )
        });

        let mut media_ids: Vec<i64> = entries.iter().map(|e| e.media_item_id.as_i64()).collect();
        media_ids.sort_unstable();
        media_ids.dedup();
        if let Ok(revs) = crate::artwork::load_media_artwork_revs_conn(conn, &media_ids).await {
            for entry in &mut entries {
                entry.poster_rev = revs
                    .get(&entry.media_item_id.as_i64())
                    .and_then(|r| r.poster_rev.clone());
            }
        }

        Ok(entries)
    }

    pub async fn calendar_ics(
        &self,
        start: NaiveDate,
        end: NaiveDate,
        include_unmonitored: bool,
    ) -> Result<String, CoreError> {
        let entries = self.calendar(start, end, include_unmonitored).await?;
        let dtstamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let mut out = String::new();
        out.push_str("BEGIN:VCALENDAR\r\n");
        out.push_str("VERSION:2.0\r\n");
        out.push_str("PRODID:-//Marquee//Calendar//EN\r\n");
        out.push_str("X-WR-CALNAME:Marquee Calendar\r\n");

        for entry in entries {
            let Ok(date) = NaiveDate::parse_from_str(&entry.date, "%Y-%m-%d") else {
                continue;
            };
            let dtstart = date.format("%Y%m%d").to_string();
            let Some(next_day) = date.checked_add_days(Days::new(1)) else {
                continue;
            };
            let dtend = next_day.format("%Y%m%d").to_string();
            let uid = match entry.episode_id {
                Some(ep_id) => format!(
                    "marquee-ep-{}-target-{}@marquee",
                    ep_id.as_i64(),
                    entry.version_target_id.as_i64()
                ),
                None => format!(
                    "marquee-movie-{}-{}-target-{}@marquee",
                    entry.media_item_id.as_i64(),
                    entry.event_kind,
                    entry.version_target_id.as_i64()
                ),
            };
            let summary = match (entry.season_number, entry.episode_number) {
                (Some(s), Some(e)) => {
                    let ep_t = entry
                        .episode_title
                        .as_deref()
                        .map(|t| format!(" - {t}"))
                        .unwrap_or_default();
                    format!("{} S{:02}E{:02}{}", entry.title, s, e, ep_t)
                }
                _ => format!("{} ({})", entry.title, entry.event_kind.replace('_', " ")),
            };
            out.push_str("BEGIN:VEVENT\r\n");
            out.push_str(&format!("UID:{uid}\r\n"));
            out.push_str(&format!("DTSTAMP:{dtstamp}\r\n"));
            out.push_str(&format!("DTSTART;VALUE=DATE:{dtstart}\r\n"));
            out.push_str(&format!("DTEND;VALUE=DATE:{dtend}\r\n"));
            out.push_str(&format!("SUMMARY:{}\r\n", ics_fold_line(&format!("SUMMARY:{}", ics_escape(&summary)))
                .strip_prefix("SUMMARY:")
                .unwrap_or_default()));
            out.push_str("END:VEVENT\r\n");
        }

        out.push_str("END:VCALENDAR\r\n");
        Ok(out)
    }
}

fn ics_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Folds an iCalendar content line at 75 UTF-8 octets per RFC 5545 §3.1.
fn ics_fold_line(line: &str) -> String {
    const MAX_OCTETS: usize = 75;
    if line.len() <= MAX_OCTETS {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len() + (line.len() / MAX_OCTETS) * 3);
    let mut line_bytes = 0usize;
    for ch in line.chars() {
        let ch_len = ch.len_utf8();
        let limit = if out.is_empty() || line_bytes > 0 {
            MAX_OCTETS
        } else {
            MAX_OCTETS - 1
        };
        if line_bytes + ch_len > limit && !out.is_empty() {
            out.push_str("\r\n ");
            line_bytes = 1;
        }
        out.push(ch);
        line_bytes += ch_len;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ics_escape_handles_special_and_control_characters() {
        assert_eq!(
            ics_escape("Show; Name, Vol\\2\r\nLine2\0"),
            "Show\\; Name\\, Vol\\\\2\\nLine2"
        );
    }

    #[test]
    fn ics_fold_line_respects_75_octet_limit_on_utf8_boundaries() {
        let long = format!("SUMMARY:{}", "é".repeat(60));
        let folded = ics_fold_line(&long);
        for segment in folded.split("\r\n") {
            assert!(segment.len() <= 75, "segment exceeded 75 octets: {}", segment.len());
        }
        assert!(folded.contains("\r\n "));
    }
}
