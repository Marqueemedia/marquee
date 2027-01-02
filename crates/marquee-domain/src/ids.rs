//! Strongly typed integer and UUID identifier newtypes for every Marquee domain entity.
//!
//! Owns all `*Id` newtypes (such as `LibraryId`, `MediaItemId`, `VersionTargetId`, `UserId`),
//! string-or-integer `/api/v1/*` JSON codecs, and `arr_int_serde` / `arr_opt_int_serde` helpers
//! for Arr v3 integer wire compatibility. Does *not* own SeaORM column bindings (`marquee-db`).
//! Invariant: serializes `i64` IDs as decimal strings in `/api/v1/*` while accepting either JSON integers or strings.

use std::fmt;
use std::num::ParseIntError;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use utoipa::ToSchema;
use uuid::Uuid;

/// Serde helpers for serializing/deserializing typed `i64` IDs as raw JSON integers
/// in the Arr v3 compatibility layer (`/api/v3/*`).
pub mod arr_int_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<T, S>(value: &T, serializer: S) -> Result<S::Ok, S::Error>
    where
        T: Copy + Into<i64>,
        S: Serializer,
    {
        serializer.serialize_i64((*value).into())
    }

    pub fn deserialize<'de, T, D>(deserializer: D) -> Result<T, D::Error>
    where
        T: From<i64>,
        D: Deserializer<'de>,
    {
        let raw = i64::deserialize(deserializer)?;
        Ok(T::from(raw))
    }
}

/// Serde helper for optional typed `i64` IDs in `/api/v3/*` DTOs.
pub mod arr_opt_int_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<T, S>(value: &Option<T>, serializer: S) -> Result<S::Ok, S::Error>
    where
        T: Copy + Into<i64>,
        S: Serializer,
    {
        match value {
            Some(v) => serializer.serialize_i64((*v).into()),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
    where
        T: From<i64>,
        D: Deserializer<'de>,
    {
        let raw = Option::<i64>::deserialize(deserializer)?;
        Ok(raw.map(T::from))
    }
}

fn deserialize_i64_or_string<'de, D>(deserializer: D) -> Result<i64, D::Error>
where
    D: Deserializer<'de>,
{
    struct IdVisitor;

    impl<'de> de::Visitor<'de> for IdVisitor {
        type Value = i64;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a signed 64-bit integer or its decimal string representation")
        }

        fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
            Ok(v)
        }

        fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            i64::try_from(v).map_err(|_| E::custom(format!("integer ID {v} overflows i64")))
        }

        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            v.trim()
                .parse::<i64>()
                .map_err(|e| E::custom(format!("invalid integer ID '{v}': {e}")))
        }
    }

    deserializer.deserialize_any(IdVisitor)
}

macro_rules! define_id {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, ToSchema)]
        #[schema(value_type = String, example = "1")]
        pub struct $name(pub i64);

        impl $name {
            pub const fn new(id: i64) -> Self {
                Self(id)
            }

            pub const fn as_i64(self) -> i64 {
                self.0
            }
        }

        impl From<i64> for $name {
            fn from(value: i64) -> Self {
                Self(value)
            }
        }

        impl From<$name> for i64 {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0)
            }
        }

        impl FromStr for $name {
            type Err = ParseIntError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                s.trim().parse::<i64>().map(Self)
            }
        }

        impl Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: Serializer,
            {
                serializer.collect_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                deserialize_i64_or_string(deserializer).map(Self)
            }
        }
    };
}

// Group A — Auth & IAM
define_id!(RoleId);
define_id!(ApiKeyId);
define_id!(UserIdentityId);
define_id!(AuditLogId);

// Group B — Catalog
define_id!(CollectionId);
define_id!(MediaItemId);
define_id!(MediaExternalId);
define_id!(MediaAliasId);
define_id!(GenreId);
define_id!(PersonId);
define_id!(SeasonId);
define_id!(EpisodeId);
define_id!(AnimeMappingId);

// Group C — Libraries, Targets & Files
define_id!(LibraryId);
define_id!(RootFolderId);
define_id!(VirtualLibraryId);
define_id!(VersionTargetId);
define_id!(MediaFileId);
define_id!(ImportExclusionId);
define_id!(RoutingRuleId);

// Group D — Tags
define_id!(TagId);

// Group E — Quality & Policies
define_id!(QualityDefinitionId);
define_id!(QualityProfileId);
define_id!(QualityProfileItemId);
define_id!(CustomFormatId);
define_id!(ProfileSyncSourceId);
define_id!(DelayProfileId);
define_id!(ReleaseProfileId);

// Group F — Acquisition & History
define_id!(DownloadClientId);
define_id!(RemotePathMappingId);
define_id!(IndexerId);
define_id!(TrackedDownloadId);
define_id!(PendingDelayedGrabId);
define_id!(BlocklistId);
define_id!(ActivityHistoryId);

// Group G — Integrations, Jobs & Outbox
define_id!(MediaServerId);
define_id!(ActivityMonitorId);
define_id!(NotificationChannelId);
define_id!(JobId);
define_id!(OutboxEventId);

// Group H — Requests, Watchlist & Invites
define_id!(MediaRequestId);
define_id!(MediaRequestSeasonId);
define_id!(WatchlistItemId);
define_id!(RoleRequestProfileGrantId);
define_id!(UserRequestProfileGrantId);
define_id!(UserInviteId);

// Group I — Import Lists & Ratings
define_id!(ImportListId);

/// Non-enumerable UUIDv7 identifier for users.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema)]
#[serde(transparent)]
pub struct UserId(pub Uuid);

impl UserId {
    pub const fn new(id: Uuid) -> Self {
        Self(id)
    }

    pub fn new_v7() -> Self {
        Self(Uuid::now_v7())
    }

    pub const fn as_uuid(self) -> Uuid {
        self.0
    }
}

impl From<Uuid> for UserId {
    fn from(value: Uuid) -> Self {
        Self(value)
    }
}

impl From<UserId> for Uuid {
    fn from(value: UserId) -> Self {
        value.0
    }
}

impl fmt::Display for UserId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for UserId {
    type Err = uuid::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(s.trim()).map(Self)
    }
}

/// Random UUIDv4 identifier for browser/API sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema)]
#[serde(transparent)]
pub struct SessionId(pub Uuid);

impl SessionId {
    pub const fn new(id: Uuid) -> Self {
        Self(id)
    }

    pub fn new_v4() -> Self {
        Self(Uuid::new_v4())
    }

    pub const fn as_uuid(self) -> Uuid {
        self.0
    }
}

impl From<Uuid> for SessionId {
    fn from(value: Uuid) -> Self {
        Self(value)
    }
}

impl From<SessionId> for Uuid {
    fn from(value: SessionId) -> Self {
        value.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for SessionId {
    type Err = uuid::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(s.trim()).map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Serialize, Deserialize, Debug, PartialEq)]
    struct ArrDto {
        #[serde(with = "arr_int_serde")]
        id: MediaItemId,
    }

    #[test]
    fn api_v1_ids_serialize_as_string_and_accept_string_or_int() {
        let id = LibraryId::new(42);
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"42\"");

        let from_str: LibraryId = serde_json::from_str("\"42\"").unwrap();
        let from_int: LibraryId = serde_json::from_str("42").unwrap();
        assert_eq!(from_str, id);
        assert_eq!(from_int, id);
    }

    #[test]
    fn arr_v3_ids_serialize_as_raw_integers() {
        let dto = ArrDto {
            id: MediaItemId::new(1337),
        };
        let json = serde_json::to_string(&dto).unwrap();
        assert_eq!(json, "{\"id\":1337}");
        let roundtrip: ArrDto = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip, dto);
    }

    #[test]
    fn user_and_session_ids_generate_distinct_uuids() {
        let u1 = UserId::new_v7();
        let u2 = UserId::new_v7();
        assert_ne!(u1, u2);
        assert_eq!(u1.0.get_version_num(), 7);

        let s1 = SessionId::new_v4();
        assert_eq!(s1.0.get_version_num(), 4);

        assert_eq!(
            UserId::from_str(&format!("  {u1}  ")).unwrap(),
            u1
        );
        assert_eq!(
            SessionId::from_str(&format!("  {s1}  ")).unwrap(),
            s1
        );
    }

    #[test]
    fn arr_opt_int_serde_and_u64_overflow_rejected() {
        #[derive(Serialize, Deserialize, Debug, PartialEq)]
        struct OptDto {
            #[serde(with = "arr_opt_int_serde")]
            id: Option<QualityProfileId>,
        }
        let some_dto = OptDto {
            id: Some(QualityProfileId::new(7)),
        };
        assert_eq!(serde_json::to_string(&some_dto).unwrap(), "{\"id\":7}");
        assert_eq!(serde_json::from_str::<OptDto>("{\"id\":7}").unwrap(), some_dto);

        let none_dto = OptDto { id: None };
        assert_eq!(serde_json::to_string(&none_dto).unwrap(), "{\"id\":null}");
        assert_eq!(serde_json::from_str::<OptDto>("{\"id\":null}").unwrap(), none_dto);

        assert!(serde_json::from_str::<LibraryId>(&u64::MAX.to_string()).is_err());
        assert!(serde_json::from_str::<LibraryId>("\"not-a-number\"").is_err());
    }
}
