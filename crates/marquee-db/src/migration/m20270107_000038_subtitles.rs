use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const PROVIDER_TYPE_CHECK: &str =
    "provider_type IN ('opensubtitles', 'subdl', 'subsource', 'subvault', 'animetosho', 'jimaku')";
const PROVIDER_PRIORITY_CHECK: &str = "priority >= 0 AND priority <= 10000";
const PROFILE_UPGRADE_SCORE_CHECK: &str = "upgrade_until_score >= 0 AND upgrade_until_score <= 120";
const PROFILE_UPGRADE_WINDOW_CHECK: &str =
    "upgrade_window_days >= 0 AND upgrade_window_days <= 3650";
const PROFILE_HI_TAG_CHECK: &str = "hi_tag_style IN ('sdh', 'hi', 'cc')";
const PROFILE_ITEM_HI_CHECK: &str = "hearing_impaired IN ('exclude', 'prefer', 'only', 'any')";
const PROFILE_ITEM_MIN_SCORE_CHECK: &str = "min_score >= 0 AND min_score <= 120";
const ASSIGN_SCOPE_CHECK: &str = "scope_type IN ('library', 'media_item', 'version_target')";
const ASSIGN_TARGET_XOR_CHECK: &str = "(\
    (scope_type = 'library' AND library_id IS NOT NULL AND media_item_id IS NULL AND version_target_id IS NULL) OR \
    (scope_type = 'media_item' AND library_id IS NULL AND media_item_id IS NOT NULL AND version_target_id IS NULL) OR \
    (scope_type = 'version_target' AND library_id IS NULL AND media_item_id IS NULL AND version_target_id IS NOT NULL)\
)";
const ASSIGN_DISABLED_CHECK: &str = "(NOT disabled OR subtitle_profile_id IS NULL)";
const MEDIA_SUB_SOURCE_CHECK: &str =
    "source IN ('embedded', 'sidecar', 'provider', 'manual', 'extracted')";
const MEDIA_SUB_FORMAT_CHECK: &str =
    "format IN ('srt', 'ass', 'vtt', 'pgs', 'vobsub', 'cc', 'other')";
const HISTORY_ACTION_CHECK: &str =
    "action IN ('downloaded', 'upgraded', 'synced', 'extracted', 'uploaded', 'deleted', 'blocklisted')";

fn pk_big_id(col: &'static str) -> ColumnDef {
    ColumnDef::new(Alias::new(col)).big_integer().not_null().auto_increment().primary_key().take()
}
fn col_ts(col: &'static str) -> ColumnDef {
    ColumnDef::new(Alias::new(col)).timestamp_with_time_zone().not_null().take()
}
fn col_ts_null(col: &'static str) -> ColumnDef {
    ColumnDef::new(Alias::new(col)).timestamp_with_time_zone().null().take()
}
fn col_bool(col: &'static str, default: bool) -> ColumnDef {
    ColumnDef::new(Alias::new(col)).boolean().not_null().default(default).take()
}
fn col_int(col: &'static str, default: i32) -> ColumnDef {
    ColumnDef::new(Alias::new(col)).integer().not_null().default(default).take()
}
fn col_int_null(col: &'static str) -> ColumnDef {
    ColumnDef::new(Alias::new(col)).integer().null().take()
}
fn col_big_null(col: &'static str) -> ColumnDef {
    ColumnDef::new(Alias::new(col)).big_integer().null().take()
}
fn col_big_req(col: &'static str) -> ColumnDef {
    ColumnDef::new(Alias::new(col)).big_integer().not_null().take()
}
fn col_str(col: &'static str, len: u32) -> ColumnDef {
    ColumnDef::new(Alias::new(col)).string_len(len).not_null().take()
}
fn col_str_default(col: &'static str, len: u32, default: &'static str) -> ColumnDef {
    ColumnDef::new(Alias::new(col)).string_len(len).not_null().default(default).take()
}
fn col_str_null(col: &'static str, len: u32) -> ColumnDef {
    ColumnDef::new(Alias::new(col)).string_len(len).null().take()
}
fn fk(name: &'static str, from_tbl: &'static str, from_col: &'static str, to_tbl: &'static str, action: ForeignKeyAction) -> ForeignKeyCreateStatement {
    ForeignKey::create()
        .name(name)
        .from(Alias::new(from_tbl), Alias::new(from_col))
        .to(Alias::new(to_tbl), Alias::new("id"))
        .on_delete(action)
        .to_owned()
}
async fn create_idx(manager: &SchemaManager<'_>, name: &'static str, table: &'static str, cols: &[&'static str], unique: bool) -> Result<(), DbErr> {
    let mut stmt = Index::create();
    stmt.name(name).table(Alias::new(table)).if_not_exists();
    for c in cols {
        stmt.col(Alias::new(*c));
    }
    if unique {
        stmt.unique();
    }
    manager.create_index(stmt.to_owned()).await
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 1. subtitle_providers
        manager
            .create_table(
                Table::create()
                    .table(Alias::new("subtitle_providers"))
                    .if_not_exists()
                    .col(pk_big_id("id"))
                    .col(col_str("name", 128).unique_key().take())
                    .col(col_str("provider_type", 32))
                    .col(col_bool("enabled", true))
                    .col(col_int("priority", 100))
                    .col(ColumnDef::new(Alias::new("base_url")).text().not_null())
                    .col(ColumnDef::new(Alias::new("config_json")).text().not_null().default("{}"))
                    .col(ColumnDef::new(Alias::new("secret_enc")).text().null())
                    .col(col_bool("allow_insecure_tls", false))
                    .col(col_int("consecutive_failures", 0))
                    .col(col_ts_null("backoff_until"))
                    .col(col_int_null("quota_remaining"))
                    .col(col_ts_null("quota_reset_at"))
                    .col(ColumnDef::new(Alias::new("last_error")).text().null())
                    .col(col_ts("created_at"))
                    .col(col_ts("updated_at"))
                    .check(Expr::cust(PROVIDER_TYPE_CHECK))
                    .check(Expr::cust(PROVIDER_PRIORITY_CHECK))
                    .to_owned(),
            )
            .await?;

        // 2. subtitle_profiles
        manager
            .create_table(
                Table::create()
                    .table(Alias::new("subtitle_profiles"))
                    .if_not_exists()
                    .col(pk_big_id("id"))
                    .col(col_str("name", 128).unique_key().take())
                    .col(col_bool("ignore_embedded_pgs", true))
                    .col(col_bool("auto_sync_timing", true))
                    .col(col_bool("strip_sdh_when_standard", false))
                    .col(col_int("upgrade_until_score", 100))
                    .col(col_int("upgrade_window_days", 30))
                    .col(col_str_default("hi_tag_style", 16, "sdh"))
                    .col(col_bool("mark_default_flag", false))
                    .col(col_bool("utf8_bom", false))
                    .col(col_ts("created_at"))
                    .col(col_ts("updated_at"))
                    .check(Expr::cust(PROFILE_UPGRADE_SCORE_CHECK))
                    .check(Expr::cust(PROFILE_UPGRADE_WINDOW_CHECK))
                    .check(Expr::cust(PROFILE_HI_TAG_CHECK))
                    .to_owned(),
            )
            .await?;

        // 3. subtitle_profile_items
        manager
            .create_table(
                Table::create()
                    .table(Alias::new("subtitle_profile_items"))
                    .if_not_exists()
                    .col(pk_big_id("id"))
                    .col(col_big_req("profile_id"))
                    .col(col_str("language", 16))
                    .col(col_bool("forced", false))
                    .col(col_str_default("hearing_impaired", 16, "exclude"))
                    .col(col_bool("only_when_audio_mismatch", false))
                    .col(col_int("min_score", 70))
                    .foreign_key(&mut fk("fk_subtitle_profile_items_profile", "subtitle_profile_items", "profile_id", "subtitle_profiles", ForeignKeyAction::Cascade))
                    .check(Expr::cust(PROFILE_ITEM_HI_CHECK))
                    .check(Expr::cust(PROFILE_ITEM_MIN_SCORE_CHECK))
                    .to_owned(),
            )
            .await?;
        create_idx(manager, "uq_subtitle_profile_items_slot", "subtitle_profile_items", &["profile_id", "language", "forced"], true).await?;
        create_idx(manager, "idx_subtitle_profile_items_profile", "subtitle_profile_items", &["profile_id"], false).await?;

        // 4. subtitle_profile_assignments (3-level inheritance: target -> item -> library)
        manager
            .create_table(
                Table::create()
                    .table(Alias::new("subtitle_profile_assignments"))
                    .if_not_exists()
                    .col(pk_big_id("id"))
                    .col(col_str("scope_type", 16))
                    .col(col_big_null("library_id"))
                    .col(col_big_null("media_item_id"))
                    .col(col_big_null("version_target_id"))
                    .col(col_big_null("subtitle_profile_id"))
                    .col(col_bool("disabled", false))
                    .col(col_ts("updated_at"))
                    .foreign_key(&mut fk("fk_subtitle_assign_library", "subtitle_profile_assignments", "library_id", "libraries", ForeignKeyAction::Cascade))
                    .foreign_key(&mut fk("fk_subtitle_assign_media_item", "subtitle_profile_assignments", "media_item_id", "media_items", ForeignKeyAction::Cascade))
                    .foreign_key(&mut fk("fk_subtitle_assign_target", "subtitle_profile_assignments", "version_target_id", "version_targets", ForeignKeyAction::Cascade))
                    .foreign_key(&mut fk("fk_subtitle_assign_profile", "subtitle_profile_assignments", "subtitle_profile_id", "subtitle_profiles", ForeignKeyAction::SetNull))
                    .check(Expr::cust(ASSIGN_SCOPE_CHECK))
                    .check(Expr::cust(ASSIGN_TARGET_XOR_CHECK))
                    .check(Expr::cust(ASSIGN_DISABLED_CHECK))
                    .to_owned(),
            )
            .await?;
        create_idx(manager, "uq_subtitle_assign_library", "subtitle_profile_assignments", &["library_id"], true).await?;
        create_idx(manager, "uq_subtitle_assign_media_item", "subtitle_profile_assignments", &["media_item_id"], true).await?;
        create_idx(manager, "uq_subtitle_assign_target", "subtitle_profile_assignments", &["version_target_id"], true).await?;
        create_idx(manager, "idx_subtitle_assign_profile", "subtitle_profile_assignments", &["subtitle_profile_id"], false).await?;

        // 5. media_subtitles
        manager
            .create_table(
                Table::create()
                    .table(Alias::new("media_subtitles"))
                    .if_not_exists()
                    .col(pk_big_id("id"))
                    .col(col_big_req("media_file_id"))
                    .col(col_str("source", 16))
                    .col(col_int_null("stream_index"))
                    .col(ColumnDef::new(Alias::new("relative_path")).text().null())
                    .col(col_str("language", 16))
                    .col(col_str("format", 16))
                    .col(col_bool("forced", false))
                    .col(col_bool("hearing_impaired", false))
                    .col(col_str_null("provider_type", 32))
                    .col(col_str_null("provider_sub_id", 128))
                    .col(col_int_null("match_score"))
                    .col(col_bool("is_upgradeable", false))
                    .col(col_bool("timing_synced", false))
                    .col(col_ts("discovered_at"))
                    .foreign_key(&mut fk("fk_media_subtitles_file", "media_subtitles", "media_file_id", "media_files", ForeignKeyAction::Cascade))
                    .check(Expr::cust(MEDIA_SUB_SOURCE_CHECK))
                    .check(Expr::cust(MEDIA_SUB_FORMAT_CHECK))
                    .to_owned(),
            )
            .await?;
        create_idx(manager, "idx_media_subtitles_file", "media_subtitles", &["media_file_id"], false).await?;
        create_idx(manager, "idx_media_subtitles_file_lang", "media_subtitles", &["media_file_id", "language", "forced"], false).await?;
        create_idx(manager, "uq_media_subtitles_embedded", "media_subtitles", &["media_file_id", "stream_index"], true).await?;
        create_idx(manager, "uq_media_subtitles_sidecar_path", "media_subtitles", &["media_file_id", "relative_path"], true).await?;

        // 6. subtitle_history
        manager
            .create_table(
                Table::create()
                    .table(Alias::new("subtitle_history"))
                    .if_not_exists()
                    .col(pk_big_id("id"))
                    .col(col_big_null("media_file_id"))
                    .col(col_big_null("media_item_id"))
                    .col(col_str("action", 32))
                    .col(col_str("language", 16))
                    .col(col_bool("forced", false))
                    .col(col_bool("hearing_impaired", false))
                    .col(col_str_null("provider_type", 32))
                    .col(col_str_null("provider_sub_id", 128))
                    .col(ColumnDef::new(Alias::new("release_name")).text().null())
                    .col(col_int_null("match_score"))
                    .col(ColumnDef::new(Alias::new("details_json")).text().not_null().default("{}"))
                    .col(col_ts("created_at"))
                    .foreign_key(&mut fk("fk_subtitle_history_file", "subtitle_history", "media_file_id", "media_files", ForeignKeyAction::SetNull))
                    .foreign_key(&mut fk("fk_subtitle_history_item", "subtitle_history", "media_item_id", "media_items", ForeignKeyAction::SetNull))
                    .check(Expr::cust(HISTORY_ACTION_CHECK))
                    .to_owned(),
            )
            .await?;
        create_idx(manager, "idx_subtitle_history_created", "subtitle_history", &["created_at"], false).await?;
        create_idx(manager, "idx_subtitle_history_item", "subtitle_history", &["media_item_id"], false).await?;
        create_idx(manager, "idx_subtitle_history_file", "subtitle_history", &["media_file_id"], false).await?;

        // 7. subtitle_blocklist
        manager
            .create_table(
                Table::create()
                    .table(Alias::new("subtitle_blocklist"))
                    .if_not_exists()
                    .col(pk_big_id("id"))
                    .col(col_big_req("media_file_id"))
                    .col(col_str("provider_type", 32))
                    .col(col_str("provider_sub_id", 128))
                    .col(col_str("language", 16))
                    .col(ColumnDef::new(Alias::new("reason")).text().null())
                    .col(col_ts("created_at"))
                    .foreign_key(&mut fk("fk_subtitle_blocklist_file", "subtitle_blocklist", "media_file_id", "media_files", ForeignKeyAction::Cascade))
                    .to_owned(),
            )
            .await?;
        create_idx(manager, "uq_subtitle_blocklist_entry", "subtitle_blocklist", &["media_file_id", "provider_type", "provider_sub_id"], true).await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in [
            "subtitle_blocklist",
            "subtitle_history",
            "media_subtitles",
            "subtitle_profile_assignments",
            "subtitle_profile_items",
            "subtitle_profiles",
            "subtitle_providers",
        ] {
            manager
                .drop_table(Table::drop().table(Alias::new(table)).if_exists().to_owned())
                .await?;
        }
        Ok(())
    }
}
