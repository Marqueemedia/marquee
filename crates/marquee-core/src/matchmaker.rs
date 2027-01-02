//! Ephemeral instance-owned Movie Night Matchmaker swipe-room coordinator (`MatchmakerService`).
//!
//! Owns bounded Moka TTL cache of live swipe rooms (`max_capacity = 64`, `30m` idle TTL),
//! participant join/leave lifecycle, blind Yes/Maybe/Pass voting, unanimous match detection,
//! SSE event broadcasts (`matchmaker.room_updated`, `matchmaker.matched`), and best-effort
//! `matchmaker_invite` push fan-out.
//! Does *not* own persistent DB tables (zero new tables), `ReadDb` overlap queries
//! (`read_models::matchmaker`), or process-global `OnceLock` state.
//! Invariants: lives strictly on `AppRuntime`; enforces `MAX_CONCURRENT_ROOMS = 64` and
//! `MAX_ROOM_PARTICIPANTS = 8`; rejects non-participants from reading or voting in a room.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use marquee_db::DbPools;
use marquee_domain::{MediaItemId, UserId};
use moka::future::Cache;
use rand::RngExt;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::auth::AuthPrincipal;
use crate::error::CoreError;
use crate::events::{DomainEvent, EventBus};
use crate::mobile_push::{
    MobileNotificationInput, MobileNotificationMetadata, enqueue_mobile_notification_for_users_tx,
    resolve_live_user_permissions_conn,
};
use crate::read_models::{MatchmakerOverlapItem, ReadModelService};

pub const MAX_CONCURRENT_ROOMS: usize = 64;
pub const MAX_ACTIVE_ROOMS_PER_HOST: usize = 3;
pub const MAX_ROOM_PARTICIPANTS: usize = 8;
const ROOM_IDLE_TTL_SECS: u64 = 30 * 60;
const ROOM_MAX_TTL_SECS: u64 = 4 * 60 * 60;
const ROOM_CODE_LEN: usize = 6;
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchmakerVoteChoice {
    Yes,
    Maybe,
    Pass,
}

#[derive(Debug, Clone, Default)]
pub struct CreateMatchmakerRoomInput {
    pub seed_user_ids: Vec<UserId>,
    pub media_type: Option<String>,
    pub available_only: bool,
    pub max_runtime_mins: Option<i32>,
    pub genre: Option<String>,
    pub deck_size: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchmakerParticipantView {
    pub user_id: UserId,
    pub username: String,
    pub is_host: bool,
    pub votes_cast: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchmakerMatchView {
    pub media_type: String,
    pub tmdb_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub media_item_id: Option<MediaItemId>,
    pub is_available_now: bool,
    pub matched_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchmakerRoomView {
    pub code: String,
    pub host_user_id: UserId,
    pub created_at: DateTime<Utc>,
    pub closed: bool,
    pub participants: Vec<MatchmakerParticipantView>,
    pub deck: Vec<MatchmakerOverlapItem>,
    pub my_votes: HashMap<String, MatchmakerVoteChoice>,
    pub matches: Vec<MatchmakerMatchView>,
}

struct MatchmakerRoom {
    code: String,
    host_user_id: UserId,
    created_at: DateTime<Utc>,
    closed: bool,
    participants: BTreeMap<UserId, String>,
    deck: Vec<MatchmakerOverlapItem>,
    deck_index: HashMap<(String, i32), usize>,
    votes: HashMap<(String, i32), HashMap<UserId, MatchmakerVoteChoice>>,
    matches: Vec<MatchmakerMatchView>,
    matched_keys: HashSet<(String, i32)>,
}

impl MatchmakerRoom {
    fn participant_ids(&self) -> Vec<UserId> {
        self.participants.keys().copied().collect()
    }

    fn to_view(&self, viewer_id: UserId) -> MatchmakerRoomView {
        let mut vote_counts: HashMap<UserId, u32> = HashMap::new();
        let mut my_votes: HashMap<String, MatchmakerVoteChoice> = HashMap::new();
        for ((mt, tid), user_votes) in &self.votes {
            for (&uid, &choice) in user_votes {
                *vote_counts.entry(uid).or_insert(0) += 1;
                if uid == viewer_id {
                    my_votes.insert(format!("{mt}:{tid}"), choice);
                }
            }
        }
        let mut participants: Vec<MatchmakerParticipantView> = self
            .participants
            .iter()
            .map(|(&uid, username)| MatchmakerParticipantView {
                user_id: uid,
                username: username.clone(),
                is_host: uid == self.host_user_id,
                votes_cast: vote_counts.get(&uid).copied().unwrap_or(0),
            })
            .collect();
        participants.sort_by(|a, b| {
            b.is_host
                .cmp(&a.is_host)
                .then_with(|| a.username.to_ascii_lowercase().cmp(&b.username.to_ascii_lowercase()))
        });
        MatchmakerRoomView {
            code: self.code.clone(),
            host_user_id: self.host_user_id,
            created_at: self.created_at,
            closed: self.closed,
            participants,
            deck: self.deck.clone(),
            my_votes,
            matches: self.matches.clone(),
        }
    }
}

fn normalize_room_code(raw: &str) -> Result<String, CoreError> {
    let code: String = raw
        .trim()
        .chars()
        .filter(|c| !matches!(c, '-' | ' '))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if code.len() != ROOM_CODE_LEN || !code.bytes().all(|b| CODE_ALPHABET.contains(&b)) {
        return Err(CoreError::validation(
            "Invalid room code format (expected 6 alphanumeric characters)",
            Some("code"),
        ));
    }
    Ok(code)
}

fn generate_room_code() -> String {
    let mut rng = rand::rng();
    let mut out = String::with_capacity(ROOM_CODE_LEN);
    for _ in 0..ROOM_CODE_LEN {
        out.push(CODE_ALPHABET[rng.random_range(0..CODE_ALPHABET.len())] as char);
    }
    out
}

fn normalize_media_type(raw: &str) -> Result<&'static str, CoreError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "movie" | "movies" => Ok("movie"),
        "tv" | "series" | "anime" => Ok("tv"),
        other => Err(CoreError::validation(
            format!("Invalid media_type '{other}' (expected movie or tv)"),
            Some("media_type"),
        )),
    }
}

struct MatchmakerServiceInner {
    db: DbPools,
    read_models: ReadModelService,
    events: EventBus,
    rooms: Cache<String, Arc<RwLock<MatchmakerRoom>>>,
    create_gate: tokio::sync::Mutex<()>,
}

/// Ephemeral instance-owned swipe-room coordinator (single `Arc` pointer inside `AppRuntime`
/// to keep debug stack frames small).
#[derive(Clone)]
pub struct MatchmakerService {
    inner: Arc<MatchmakerServiceInner>,
}

impl MatchmakerService {
    pub fn new(db: DbPools, read_models: ReadModelService, events: EventBus) -> Self {
        let rooms = Cache::builder()
            .time_to_idle(Duration::from_secs(ROOM_IDLE_TTL_SECS))
            .time_to_live(Duration::from_secs(ROOM_MAX_TTL_SECS))
            .build();
        Self {
            inner: Arc::new(MatchmakerServiceInner {
                db,
                read_models,
                events,
                rooms,
                create_gate: tokio::sync::Mutex::new(()),
            }),
        }
    }

    /// Creates a new ephemeral swipe room seeded from the selected household users and dispatches
    /// best-effort `matchmaker_invite` mobile notifications to invited peers.
    pub async fn create_room(
        &self,
        actor: &AuthPrincipal,
        input: CreateMatchmakerRoomInput,
    ) -> Result<MatchmakerRoomView, CoreError> {
        self.inner.rooms.run_pending_tasks().await;
        if self.inner.rooms.entry_count() >= MAX_CONCURRENT_ROOMS as u64 {
            return Err(CoreError::TooManyRequests(
                "Maximum number of active Matchmaker rooms reached; please try again later"
                    .to_string(),
            ));
        }

        let deck_size = if input.deck_size == 0 {
            18
        } else {
            input.deck_size
        };
        let (seed_participants, deck) = self
            .inner.read_models
            .build_matchmaker_deck(
                actor,
                &input.seed_user_ids,
                input.media_type.as_deref(),
                input.available_only,
                input.max_runtime_mins,
                input.genre.as_deref(),
                deck_size,
            )
            .await?;

        if deck.is_empty() {
            return Err(CoreError::validation(
                "No unwatched titles matched the selected filters to build a swipe deck",
                Some("filters"),
            ));
        }

        let mut participants = BTreeMap::new();
        participants.insert(actor.user_id, actor.username.clone());

        let deck_index: HashMap<(String, i32), usize> = deck
            .iter()
            .enumerate()
            .map(|(idx, item)| ((item.media_type.clone(), item.tmdb_id), idx))
            .collect();

        // Serialize capacity check, per-host cap, unique code allocation, and insert to prevent
        // TOCTOU eviction or single-user slot exhaustion (never held across DB queries).
        let (code, room) = {
            let _gate = self.inner.create_gate.lock().await;
            self.inner.rooms.run_pending_tasks().await;
            if self.inner.rooms.entry_count() >= MAX_CONCURRENT_ROOMS as u64 {
                return Err(CoreError::TooManyRequests(
                    "Maximum number of active Matchmaker rooms reached; please try again later"
                        .to_string(),
                ));
            }
            let mut host_active = 0usize;
            for (_code, existing) in self.inner.rooms.iter() {
                let guard = existing.read().await;
                if !guard.closed && guard.host_user_id == actor.user_id {
                    host_active += 1;
                }
            }
            if host_active >= MAX_ACTIVE_ROOMS_PER_HOST {
                return Err(CoreError::TooManyRequests(format!(
                    "You already have {MAX_ACTIVE_ROOMS_PER_HOST} active Matchmaker rooms; close one before creating another"
                )));
            }
            let mut chosen = None;
            for _ in 0..16 {
                let candidate = generate_room_code();
                if !self.inner.rooms.contains_key(&candidate) {
                    chosen = Some(candidate);
                    break;
                }
            }
            let Some(code) = chosen else {
                return Err(CoreError::TooManyRequests(
                    "Unable to allocate a unique Matchmaker room code; please try again".to_string(),
                ));
            };
            let room = Arc::new(RwLock::new(MatchmakerRoom {
                code: code.clone(),
                host_user_id: actor.user_id,
                created_at: Utc::now(),
                closed: false,
                participants,
                deck,
                deck_index,
                votes: HashMap::new(),
                matches: Vec::new(),
                matched_keys: HashSet::new(),
            }));
            self.inner.rooms.insert(code.clone(), room.clone()).await;
            (code, room)
        };

        let mut invited_ids: Vec<UserId> = seed_participants
            .into_iter()
            .filter(|p| p.user_id != actor.user_id && p.share_watch_profile_in_household)
            .map(|p| p.user_id)
            .collect();
        invited_ids.sort_unstable();
        invited_ids.dedup();
        if !invited_ids.is_empty() {
            let host_name = actor.username.clone();
            let invite_code = code.clone();
            let db = self.inner.db.clone();
            let notif = MobileNotificationInput {
                category: "matchmaker_invite".to_string(),
                title: "Movie Night Matchmaker".to_string(),
                body: format!("{host_name} invited you to swipe on room {invite_code}."),
                deep_link: Some(format!("marquee://matchmaker/{invite_code}")),
                metadata: MobileNotificationMetadata::default(),
            };
            let _ = db
                .write_tx_retry(move |tx| {
                    let invited_ids = invited_ids.clone();
                    let notif = notif.clone();
                    Box::pin(async move {
                        let mut permitted = Vec::with_capacity(invited_ids.len());
                        for uid in invited_ids {
                            if let Some(perms) = resolve_live_user_permissions_conn(tx, uid).await?
                                && (perms.contains("library.view")
                                    || perms.contains("requests.create"))
                            {
                                permitted.push(uid);
                            }
                        }
                        if !permitted.is_empty() {
                            enqueue_mobile_notification_for_users_tx(tx, &permitted, None, &notif)
                                .await?;
                        }
                        Ok::<(), CoreError>(())
                    })
                })
                .await;
        }

        let guard = room.read().await;
        let view = guard.to_view(actor.user_id);
        let p_ids = guard.participant_ids();
        drop(guard);

        self.inner.events.publish(DomainEvent::MatchmakerRoomUpdated {
            room_code: code,
            participant_user_ids: p_ids,
            participant_count: view.participants.len() as u32,
            match_count: view.matches.len() as u32,
            closed: false,
        });
        Ok(view)
    }

    /// Reads the current room snapshot for a joined participant (`403` for non-participants).
    pub async fn get_room(
        &self,
        actor: &AuthPrincipal,
        raw_code: &str,
    ) -> Result<MatchmakerRoomView, CoreError> {
        let code = normalize_room_code(raw_code)?;
        let Some(room) = self.inner.rooms.get(&code).await else {
            return Err(CoreError::NotFound("Matchmaker room not found or expired".to_string()));
        };
        let guard = room.read().await;
        if guard.closed || !guard.participants.contains_key(&actor.user_id) {
            return Err(CoreError::NotFound(
                "Matchmaker room not found or expired".to_string(),
            ));
        }
        Ok(guard.to_view(actor.user_id))
    }

    /// Joins an active room by its 6-character code (idempotent for already-joined members).
    pub async fn join_room(
        &self,
        actor: &AuthPrincipal,
        raw_code: &str,
    ) -> Result<MatchmakerRoomView, CoreError> {
        let code = normalize_room_code(raw_code)?;
        let Some(room) = self.inner.rooms.get(&code).await else {
            return Err(CoreError::NotFound("Matchmaker room not found or expired".to_string()));
        };
        let mut guard = room.write().await;
        if guard.closed {
            return Err(CoreError::NotFound("Matchmaker room has ended".to_string()));
        }
        let added = if guard.participants.contains_key(&actor.user_id) {
            false
        } else {
            if guard.participants.len() >= MAX_ROOM_PARTICIPANTS {
                return Err(CoreError::Conflict(format!(
                    "Matchmaker room is full (maximum {MAX_ROOM_PARTICIPANTS} participants)"
                )));
            }
            guard.participants.insert(actor.user_id, actor.username.clone());
            true
        };
        let view = guard.to_view(actor.user_id);
        let p_ids = guard.participant_ids();
        drop(guard);

        if added {
            self.inner.events.publish(DomainEvent::MatchmakerRoomUpdated {
                room_code: code,
                participant_user_ids: p_ids,
                participant_count: view.participants.len() as u32,
                match_count: view.matches.len() as u32,
                closed: false,
            });
        }
        Ok(view)
    }

    /// Records the caller's vote on a deck card and broadcasts `matchmaker.matched` if every
    /// participant (minimum 2) has voted `Yes`.
    pub async fn cast_vote(
        &self,
        actor: &AuthPrincipal,
        raw_code: &str,
        raw_media_type: &str,
        tmdb_id: i32,
        choice: MatchmakerVoteChoice,
    ) -> Result<MatchmakerRoomView, CoreError> {
        let code = normalize_room_code(raw_code)?;
        let mt = normalize_media_type(raw_media_type)?.to_string();
        if tmdb_id <= 0 {
            return Err(CoreError::validation("tmdb_id must be a positive integer", Some("tmdb_id")));
        }

        let Some(room) = self.inner.rooms.get(&code).await else {
            return Err(CoreError::NotFound("Matchmaker room not found or expired".to_string()));
        };

        let mut guard = room.write().await;
        if guard.closed || !guard.participants.contains_key(&actor.user_id) {
            return Err(CoreError::NotFound(
                "Matchmaker room not found or expired".to_string(),
            ));
        }
        let key = (mt.clone(), tmdb_id);
        let Some(&idx) = guard.deck_index.get(&key) else {
            return Err(CoreError::NotFound("Card is not in this room's deck".to_string()));
        };

        guard
            .votes
            .entry(key.clone())
            .or_default()
            .insert(actor.user_id, choice);

        let mut new_match: Option<MatchmakerMatchView> = None;
        if choice == MatchmakerVoteChoice::Yes
            && guard.participants.len() >= 2
            && !guard.matched_keys.contains(&key)
        {
            let all_yes = guard.votes.get(&key).is_some_and(|card_votes| {
                guard
                    .participants
                    .keys()
                    .all(|uid| card_votes.get(uid) == Some(&MatchmakerVoteChoice::Yes))
            });
            if all_yes {
                let card = &guard.deck[idx];
                let m = MatchmakerMatchView {
                    media_type: card.media_type.clone(),
                    tmdb_id: card.tmdb_id,
                    title: card.title.clone(),
                    year: card.year,
                    poster_url: card.poster_url.clone(),
                    media_item_id: card.media_item_id,
                    is_available_now: card.is_available_now,
                    matched_at: Utc::now(),
                };
                guard.matched_keys.insert(key);
                guard.matches.push(m.clone());
                new_match = Some(m);
            }
        }

        let view = guard.to_view(actor.user_id);
        let p_ids = guard.participant_ids();
        drop(guard);

        if let Some(m) = new_match {
            self.inner.events.publish(DomainEvent::MatchmakerMatched {
                room_code: code.clone(),
                participant_user_ids: p_ids.clone(),
                media_type: m.media_type,
                tmdb_id: m.tmdb_id,
                title: m.title,
                media_item_id: m.media_item_id,
            });
        }
        self.inner.events.publish(DomainEvent::MatchmakerRoomUpdated {
            room_code: code,
            participant_user_ids: p_ids,
            participant_count: view.participants.len() as u32,
            match_count: view.matches.len() as u32,
            closed: false,
        });
        Ok(view)
    }

    /// Removes the caller from a room. If the host leaves or the room becomes empty, closes the
    /// room and evicts it from the cache.
    pub async fn leave_room(
        &self,
        actor: &AuthPrincipal,
        raw_code: &str,
    ) -> Result<(), CoreError> {
        let code = normalize_room_code(raw_code)?;
        let Some(room) = self.inner.rooms.get(&code).await else {
            return Err(CoreError::NotFound("Matchmaker room not found or expired".to_string()));
        };

        let mut guard = room.write().await;
        if guard.closed || !guard.participants.contains_key(&actor.user_id) {
            return Err(CoreError::NotFound(
                "Matchmaker room not found or expired".to_string(),
            ));
        }

        let notify_ids = guard.participant_ids();
        let host_leaving = guard.host_user_id == actor.user_id;
        guard.participants.remove(&actor.user_id);
        for card_votes in guard.votes.values_mut() {
            card_votes.remove(&actor.user_id);
        }
        let should_close = host_leaving || guard.participants.is_empty();
        if should_close {
            guard.closed = true;
        }

        // Re-check pending cards for unanimous Yes among remaining participants (min 2).
        let mut new_matches: Vec<MatchmakerMatchView> = Vec::new();
        if !should_close && guard.participants.len() >= 2 {
            let remaining_ids: Vec<UserId> = guard.participants.keys().copied().collect();
            let pending: Vec<MatchmakerMatchView> = guard
                .deck
                .iter()
                .filter_map(|card| {
                    let key = (card.media_type.clone(), card.tmdb_id);
                    if guard.matched_keys.contains(&key) {
                        return None;
                    }
                    let all_yes = guard.votes.get(&key).is_some_and(|card_votes| {
                        remaining_ids
                            .iter()
                            .all(|uid| card_votes.get(uid) == Some(&MatchmakerVoteChoice::Yes))
                    });
                    all_yes.then(|| MatchmakerMatchView {
                        media_type: card.media_type.clone(),
                        tmdb_id: card.tmdb_id,
                        title: card.title.clone(),
                        year: card.year,
                        poster_url: card.poster_url.clone(),
                        media_item_id: card.media_item_id,
                        is_available_now: card.is_available_now,
                        matched_at: Utc::now(),
                    })
                })
                .collect();
            for m in pending {
                guard
                    .matched_keys
                    .insert((m.media_type.clone(), m.tmdb_id));
                guard.matches.push(m.clone());
                new_matches.push(m);
            }
        }

        let remaining_notify_ids = guard.participant_ids();
        let participant_count = guard.participants.len() as u32;
        let match_count = guard.matches.len() as u32;
        drop(guard);

        if should_close {
            self.inner.rooms.invalidate(&code).await;
        }

        for m in new_matches {
            self.inner.events.publish(DomainEvent::MatchmakerMatched {
                room_code: code.clone(),
                participant_user_ids: remaining_notify_ids.clone(),
                media_type: m.media_type,
                tmdb_id: m.tmdb_id,
                title: m.title,
                media_item_id: m.media_item_id,
            });
        }

        self.inner.events.publish(DomainEvent::MatchmakerRoomUpdated {
            room_code: code,
            participant_user_ids: notify_ids,
            participant_count,
            match_count,
            closed: should_close,
        });
        Ok(())
    }
}
