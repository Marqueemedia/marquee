//! Arr v3 `/notification` and Radarr `/collection` compatibility handlers.
//!
//! Owns Radarr v5 / Sonarr v4 DTO translation for notification channels and movie collections.
//! Does *not* own DB persistence, encryption, or notification delivery (`marquee-core::notifications`).
//! Invariants: all notification endpoints enforce `system.settings` pre-body; `custom_script`
//! channels additionally enforce an interactive effective-`Admin` session via
//! `NotificationService::require_custom_script_admin_gate` (matching `/api/v1/notifications/*`).

use super::*;
use crate::ArrRequireSystemSettings;

// ---------------------------------------------------------------------------
// Notifications (/notification)
// ---------------------------------------------------------------------------

fn notification_type_to_arr(ct: NotificationChannelType) -> (&'static str, &'static str, &'static str) {
    match ct {
        NotificationChannelType::Discord => ("Discord", "Discord", "DiscordSettings"),
        NotificationChannelType::Ntfy => ("Ntfy", "ntfy.sh", "NtfySettings"),
        NotificationChannelType::Gotify => ("Gotify", "Gotify", "GotifySettings"),
        NotificationChannelType::Pushover => ("Pushover", "Pushover", "PushoverSettings"),
        NotificationChannelType::Telegram => ("Telegram", "Telegram", "TelegramSettings"),
        NotificationChannelType::Webhook => ("Webhook", "Webhook", "WebhookSettings"),
        NotificationChannelType::Apprise => ("Apprise", "Apprise", "AppriseSettings"),
        NotificationChannelType::CustomScript => {
            ("CustomScript", "Custom Script", "CustomScriptSettings")
        }
        NotificationChannelType::Email => ("Email", "Email", "EmailSettings"),
    }
}

fn notification_to_arr_json(n: &NotificationChannelView) -> Value {
    let (implementation, impl_name, contract) = notification_type_to_arr(n.channel_type);
    let mut fields = Vec::new();
    if let Some(ref url) = n.config.url {
        fields.push(arr_field("url", json!(url)));
    }
    if let Some(ref username) = n.config.username {
        fields.push(arr_field("username", json!(username)));
    }
    if let Some(ref chat_id) = n.config.chat_id {
        fields.push(arr_field("chatId", json!(chat_id)));
    }
    if let Some(priority) = n.config.priority {
        fields.push(arr_field("priority", json!(priority)));
    }
    if let Some(ref tags) = n.config.apprise_tags {
        fields.push(arr_field("tags", json!(tags)));
    }
    if let Some(ref format) = n.config.apprise_format {
        fields.push(arr_field("format", json!(format)));
    }
    if let Some(ref path) = n.config.script_path {
        fields.push(arr_field("path", json!(path)));
    }
    if let Some(ref args) = n.config.script_args {
        fields.push(arr_field("arguments", json!(args.join(" "))));
    }
    if let Some(timeout) = n.config.timeout_secs {
        fields.push(arr_field("timeoutSecs", json!(timeout)));
    }
    if let Some(ref recipients) = n.config.recipients {
        fields.push(arr_field("to", json!(recipients.join(","))));
    }
    json!({
        "id": n.id.as_i64(),
        "name": n.name,
        "onGrab": n.on_grab,
        "onDownload": n.on_import,
        "onUpgrade": n.on_upgrade,
        "onRename": n.on_rename,
        "onMovieDelete": n.on_delete,
        "onSeriesDelete": n.on_delete,
        "onHealthIssue": n.on_health_issue,
        "implementation": implementation,
        "implementationName": impl_name,
        "configContract": contract,
        "fields": fields,
        "tags": n.tag_ids.iter().map(|t| t.as_i64()).collect::<Vec<_>>(),
    })
}

fn parse_arr_notification_input(body: &Value) -> Result<SaveNotificationChannelInput, ArrError> {
    let obj = body
        .as_object()
        .ok_or_else(|| ArrError::bad_request("Expected JSON object"))?;
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ArrError::bad_request("Notification name is required"))?
        .to_string();
    let impl_lower = obj
        .get("implementation")
        .and_then(Value::as_str)
        .unwrap_or("webhook")
        .to_ascii_lowercase();
    let channel_type = if impl_lower.contains("discord") {
        NotificationChannelType::Discord
    } else if impl_lower.contains("ntfy") {
        NotificationChannelType::Ntfy
    } else if impl_lower.contains("gotify") {
        NotificationChannelType::Gotify
    } else if impl_lower.contains("pushover") {
        NotificationChannelType::Pushover
    } else if impl_lower.contains("telegram") {
        NotificationChannelType::Telegram
    } else if impl_lower.contains("apprise") {
        NotificationChannelType::Apprise
    } else if impl_lower.contains("customscript")
        || impl_lower.contains("custom_script")
        || impl_lower.contains("custom script")
    {
        NotificationChannelType::CustomScript
    } else if impl_lower.contains("email") || impl_lower.contains("smtp") {
        NotificationChannelType::Email
    } else {
        NotificationChannelType::Webhook
    };

    let script_args = field_str(obj, "arguments")
        .or_else(|| field_str(obj, "scriptArgs"))
        .map(|raw| {
            raw.split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty());

    let recipients = field_str(obj, "to")
        .or_else(|| field_str(obj, "recipients"))
        .map(|raw| {
            raw.split([',', ';', '\n'])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty());

    let config = ChannelPublicConfig {
        url: field_str(obj, "url").or_else(|| field_str(obj, "serverUrl")),
        username: field_str(obj, "username"),
        chat_id: field_str(obj, "chatId"),
        priority: field_i32(obj, "priority"),
        apprise_tags: field_str(obj, "tags").or_else(|| field_str(obj, "appriseTags")),
        apprise_format: field_str(obj, "format").or_else(|| field_str(obj, "appriseFormat")),
        script_path: field_str(obj, "path").or_else(|| field_str(obj, "scriptPath")),
        script_args,
        timeout_secs: field_i32(obj, "timeoutSecs")
            .and_then(|v| u64::try_from(v).ok()),
        recipients,
    };
    let webhook_url = field_str(obj, "webHookUrl")
        .or_else(|| field_str(obj, "webhookUrl"))
        .filter(|s| !s.chars().all(|c| c == '*'));
    let password = field_str(obj, "password").filter(|s| !s.chars().all(|c| c == '*'));
    let token = field_str(obj, "token")
        .or_else(|| field_str(obj, "appToken"))
        .or_else(|| field_str(obj, "botToken"))
        .or_else(|| field_str(obj, "apiKey"))
        .or_else(|| {
            matches!(
                channel_type,
                NotificationChannelType::Apprise | NotificationChannelType::Ntfy
            )
            .then(|| password.clone())
            .flatten()
        })
        .filter(|s| !s.chars().all(|c| c == '*'));
    let user_key = field_str(obj, "userKey").filter(|s| !s.chars().all(|c| c == '*'));
    let signing_secret = field_str(obj, "signingSecret")
        .or_else(|| {
            (!matches!(
                channel_type,
                NotificationChannelType::Apprise | NotificationChannelType::Ntfy
            ))
            .then_some(password)
            .flatten()
        })
        .filter(|s| !s.chars().all(|c| c == '*'));
    let apprise_urls = field_str(obj, "statelessUrls")
        .or_else(|| field_str(obj, "appriseUrls"))
        .or_else(|| field_str(obj, "urls"))
        .filter(|s| !s.chars().all(|c| c == '*'));
    let apprise_config_key = field_str(obj, "configurationKey")
        .or_else(|| field_str(obj, "configKey"))
        .or_else(|| field_str(obj, "appriseConfigKey"))
        .filter(|s| !s.chars().all(|c| c == '*'));
    let has_secrets = webhook_url.is_some()
        || token.is_some()
        || user_key.is_some()
        || signing_secret.is_some()
        || apprise_urls.is_some()
        || apprise_config_key.is_some();

    let on_delete = obj
        .get("onMovieDelete")
        .or_else(|| obj.get("onSeriesDelete"))
        .or_else(|| obj.get("onDelete"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let tag_ids: Vec<marquee_domain::TagId> = obj
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_i64)
                .filter(|v| *v > 0)
                .map(marquee_domain::TagId::new)
                .collect()
        })
        .unwrap_or_default();

    Ok(SaveNotificationChannelInput {
        name,
        channel_type,
        enabled: true,
        allow_insecure_tls: false,
        on_grab: obj.get("onGrab").and_then(Value::as_bool).unwrap_or(false),
        on_import: obj
            .get("onDownload")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        on_upgrade: obj
            .get("onUpgrade")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        on_rename: obj
            .get("onRename")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        on_delete,
        on_download_failed: true,
        on_health_issue: obj
            .get("onHealthIssue")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        on_request_pending: false,
        on_request_approved: false,
        on_request_declined: false,
        on_request_available: false,
        tag_ids,
        config,
        secrets: has_secrets.then_some(ChannelSecretConfig {
            webhook_url,
            token,
            user_key,
            signing_secret,
            apprise_urls,
            apprise_config_key,
        }),
    })
}

pub async fn list_notifications(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
) -> Result<Json<Value>, ArrError> {
    let rows = runtime.notifications.list().await?;
    Ok(Json(Value::Array(
        rows.iter().map(notification_to_arr_json).collect(),
    )))
}

pub async fn get_notification(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    let row = runtime
        .notifications
        .get(NotificationChannelId::new(id))
        .await?;
    Ok(Json(notification_to_arr_json(&row)))
}

pub async fn create_notification(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let input = parse_arr_notification_input(&body)?;
    runtime
        .notifications
        .require_custom_script_admin_gate(&principal, Some(input.channel_type), None)
        .await?;
    let saved = runtime.notifications.create(input).await?;
    Ok((StatusCode::CREATED, Json(notification_to_arr_json(&saved))))
}

pub async fn update_notification(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let input = parse_arr_notification_input(&body)?;
    let channel_id = NotificationChannelId::new(id);
    runtime
        .notifications
        .require_custom_script_admin_gate(&principal, Some(input.channel_type), Some(channel_id))
        .await?;
    let saved = runtime.notifications.update(channel_id, input).await?;
    Ok(Json(notification_to_arr_json(&saved)))
}

pub async fn delete_notification(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    let channel_id = NotificationChannelId::new(id);
    runtime
        .notifications
        .require_custom_script_admin_gate(&principal, None, Some(channel_id))
        .await?;
    runtime.notifications.delete(channel_id).await?;
    Ok(StatusCode::OK)
}

pub async fn test_notification(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let existing_id = body
        .get("id")
        .and_then(Value::as_i64)
        .filter(|&id| id > 0)
        .map(NotificationChannelId::new);
    if let Some(id) = existing_id {
        runtime
            .notifications
            .require_custom_script_admin_gate(&principal, None, Some(id))
            .await?;
        runtime.notifications.test_channel(id).await?;
    } else {
        let input = parse_arr_notification_input(&body)?;
        runtime
            .notifications
            .require_custom_script_admin_gate(&principal, Some(input.channel_type), None)
            .await?;
        runtime.notifications.test_unsaved(input, None).await?;
    }
    Ok(Json(json!({})))
}

pub async fn notification_schema(
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let all = [
        NotificationChannelType::Webhook,
        NotificationChannelType::Discord,
        NotificationChannelType::Ntfy,
        NotificationChannelType::Gotify,
        NotificationChannelType::Pushover,
        NotificationChannelType::Telegram,
        NotificationChannelType::Apprise,
        NotificationChannelType::CustomScript,
        NotificationChannelType::Email,
    ];
    let items: Vec<Value> = all
        .into_iter()
        .map(|ct| {
            let (imp, name, contract) = notification_type_to_arr(ct);
            json!({
                "implementation": imp,
                "implementationName": name,
                "configContract": contract,
                "fields": [arr_field("url", json!(""))]
            })
        })
        .collect();
    Ok(Json(Value::Array(items)))
}

// ---------------------------------------------------------------------------
// Radarr Collections (/collection)
// ---------------------------------------------------------------------------

fn min_availability_to_arr(v: MinimumAvailability) -> &'static str {
    match v {
        MinimumAvailability::Announced => "announced",
        MinimumAvailability::InCinemas => "inCinemas",
        MinimumAvailability::Released => "released",
    }
}

fn parse_arr_min_availability(raw: &str) -> Option<MinimumAvailability> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "announced" => Some(MinimumAvailability::Announced),
        "incinemas" | "in_cinemas" => Some(MinimumAvailability::InCinemas),
        "released" => Some(MinimumAvailability::Released),
        _ => None,
    }
}

fn collection_summary_to_arr_json(c: &CollectionSummary) -> Value {
    json!({
        "id": c.id.as_i64(),
        "title": c.title,
        "sortTitle": c.title.to_ascii_lowercase(),
        "tmdbId": c.tmdb_id,
        "overview": c.overview.as_deref().unwrap_or(""),
        "monitored": c.monitored,
        "qualityProfileId": c.quality_profile_id.map(|id| id.as_i64()).unwrap_or(0),
        "searchOnAdd": c.search_on_add,
        "minimumAvailability": min_availability_to_arr(c.minimum_availability),
        "images": c.poster_url.as_ref().map(|u| vec![json!({"coverType": "poster", "remoteUrl": u})]).unwrap_or_default(),
        "missingMovies": c.missing_count,
    })
}

fn collection_detail_to_arr_json(c: &CollectionDetail) -> Value {
    let mut base = collection_summary_to_arr_json(&c.summary);
    if let Some(obj) = base.as_object_mut() {
        let movies: Vec<Value> = c
            .parts
            .iter()
            .map(|p| {
                json!({
                    "tmdbId": p.tmdb_movie_id,
                    "title": p.title,
                    "year": p.year.unwrap_or(0),
                    "inLibrary": p.media_item_id.is_some(),
                })
            })
            .collect();
        obj.insert("movies".to_string(), Value::Array(movies));
    }
    base
}

pub async fn list_collections(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    query: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let tmdb_filter = query.get_i32("tmdbId");
    let page = runtime
        .catalog
        .list_collections(marquee_core::PageRequest {
            page: Some(1),
            page_size: Some(250),
        })
        .await?;
    let items: Vec<Value> = page
        .items
        .iter()
        .filter(|c| tmdb_filter.is_none_or(|t| c.tmdb_id == t))
        .map(collection_summary_to_arr_json)
        .collect();
    Ok(Json(Value::Array(items)))
}

pub async fn get_collection(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let detail = runtime.catalog.get_collection(CollectionId::new(id)).await?;
    Ok(Json(collection_detail_to_arr_json(&detail)))
}

pub async fn update_collection(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    let obj = body
        .as_object()
        .ok_or_else(|| ArrError::bad_request("Expected JSON object"))?;
    let min_avail = obj
        .get("minimumAvailability")
        .and_then(Value::as_str)
        .and_then(parse_arr_min_availability);
    let quality_profile_id = obj
        .get("qualityProfileId")
        .and_then(Value::as_i64)
        .map(|pid| (pid > 0).then(|| QualityProfileId::new(pid)));
    let library_id = obj
        .get("libraryId")
        .and_then(Value::as_i64)
        .map(|lid| (lid > 0).then(|| LibraryId::new(lid)));
    let root_folder_id = obj
        .get("rootFolderId")
        .and_then(Value::as_i64)
        .map(|rfid| (rfid > 0).then(|| RootFolderId::new(rfid)));

    let updated = runtime
        .catalog
        .update_collection(
            CollectionId::new(id),
            UpdateCollectionInput {
                monitored: obj.get("monitored").and_then(Value::as_bool),
                library_id,
                root_folder_id,
                quality_profile_id,
                minimum_availability: min_avail,
                search_on_add: obj.get("searchOnAdd").and_then(Value::as_bool),
            },
        )
        .await?;
    Ok(Json(collection_detail_to_arr_json(&updated)))
}
