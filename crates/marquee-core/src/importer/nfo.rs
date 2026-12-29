//! Kodi/Emby/Jellyfin sidecar `.nfo` metadata XML generation and atomic writer.
//!
//! Owns pure XML builders (`render_movie_nfo`, `render_tvshow_nfo`, `render_episode_nfo`) and
//! root-confined atomic writes (`write_nfo_atomic`). Does *not* own media file transfers
//! (`importer::transfer`) or database persistence (`importer::import_flow`).
//! Invariants: escapes all interpolated XML text/attributes, confines destination inside `root_path`
//! via `ensure_within_root`, and never fails the parent media import on best-effort write errors.

use std::io::Write;
use std::path::Path;

use uuid::Uuid;

use crate::error::CoreError;
use crate::media_fs::{
    apply_file_permissions, apply_group_ownership, ensure_within_root, resolve_chown_group,
    resolve_target_base_dir_async, sync_parent_dir,
};
use marquee_db::entities::episodes;

use super::TargetImportContext;

fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() && !matches!(c, '\n' | '\r' | '\t') => {}
            c => out.push(c),
        }
    }
    out
}

fn push_opt_tag(buf: &mut String, tag: &str, value: Option<&str>) {
    if let Some(v) = value.map(str::trim).filter(|s| !s.is_empty()) {
        buf.push_str(&format!("  <{tag}>{}</{tag}>\n", xml_escape(v)));
    }
}

fn push_unique_ids(buf: &mut String, tmdb_id: Option<i32>, tvdb_id: Option<i32>, imdb_id: Option<&str>) {
    if let Some(id) = tmdb_id {
        buf.push_str(&format!(
            "  <uniqueid type=\"tmdb\" default=\"true\">{id}</uniqueid>\n"
        ));
    }
    if let Some(id) = tvdb_id {
        buf.push_str(&format!(
            "  <uniqueid type=\"tvdb\" default=\"{}\">{id}</uniqueid>\n",
            if tmdb_id.is_none() { "true" } else { "false" }
        ));
    }
    if let Some(id) = imdb_id.map(str::trim).filter(|s| !s.is_empty()) {
        buf.push_str(&format!(
            "  <uniqueid type=\"imdb\" default=\"{}\">{}</uniqueid>\n",
            if tmdb_id.is_none() && tvdb_id.is_none() {
                "true"
            } else {
                "false"
            },
            xml_escape(id)
        ));
    }
}

/// Render a Kodi/Jellyfin-compatible `<movie>` `.nfo` document.
pub fn render_movie_nfo(
    title: &str,
    year: Option<i32>,
    plot: Option<&str>,
    certification: Option<&str>,
    runtime_mins: Option<i32>,
    tmdb_id: Option<i32>,
    imdb_id: Option<&str>,
) -> String {
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<movie>\n");
    push_opt_tag(&mut xml, "title", Some(title));
    if let Some(y) = year {
        xml.push_str(&format!("  <year>{y}</year>\n"));
    }
    push_opt_tag(&mut xml, "plot", plot);
    push_opt_tag(&mut xml, "mpaa", certification);
    if let Some(r) = runtime_mins.filter(|&m| m > 0) {
        xml.push_str(&format!("  <runtime>{r}</runtime>\n"));
    }
    push_unique_ids(&mut xml, tmdb_id, None, imdb_id);
    xml.push_str("</movie>\n");
    xml
}

/// Render a Kodi/Jellyfin-compatible `<tvshow>` `.nfo` document.
pub fn render_tvshow_nfo(
    title: &str,
    year: Option<i32>,
    plot: Option<&str>,
    certification: Option<&str>,
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
    imdb_id: Option<&str>,
) -> String {
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<tvshow>\n");
    push_opt_tag(&mut xml, "title", Some(title));
    if let Some(y) = year {
        xml.push_str(&format!("  <year>{y}</year>\n"));
    }
    push_opt_tag(&mut xml, "plot", plot);
    push_opt_tag(&mut xml, "mpaa", certification);
    push_unique_ids(&mut xml, tmdb_id, tvdb_id, imdb_id);
    xml.push_str("</tvshow>\n");
    xml
}

/// Render a Kodi/Jellyfin-compatible `<episodedetails>` `.nfo` document.
pub fn render_episode_nfo(
    title: Option<&str>,
    season: i32,
    episode: i32,
    aired: Option<&str>,
    plot: Option<&str>,
) -> String {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<episodedetails>\n",
    );
    push_opt_tag(&mut xml, "title", title);
    xml.push_str(&format!("  <season>{season}</season>\n"));
    xml.push_str(&format!("  <episode>{episode}</episode>\n"));
    push_opt_tag(&mut xml, "aired", aired);
    push_opt_tag(&mut xml, "plot", plot);
    xml.push_str("</episodedetails>\n");
    xml
}

/// Atomically write an `.nfo` sidecar inside `root_path`, refusing symlink escapes.
/// Applies optional `chmod_file` and `chown_group` on the staged temp file before renaming.
pub fn write_nfo_atomic(
    root_path: &Path,
    dest_nfo: &Path,
    xml: &str,
    perms: Option<(&str, &str)>,
    chown_group: Option<&str>,
) -> Result<(), CoreError> {
    let safe_dest = ensure_within_root(root_path, dest_nfo)?;
    if let Ok(meta) = std::fs::symlink_metadata(&safe_dest)
        && meta.file_type().is_symlink()
    {
        return Err(CoreError::validation(
            format!("Refusing to overwrite symlink NFO '{}'", safe_dest.display()),
            Some("nfo_path"),
        ));
    }
    let Some(parent) = safe_dest.parent() else {
        return Err(CoreError::Internal(anyhow::anyhow!(
            "NFO destination '{}' has no parent directory",
            safe_dest.display()
        )));
    };
    let tmp = parent.join(format!(".marquee-nfo-{}", Uuid::new_v4().simple()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(xml.as_bytes())?;
        f.sync_all()?;
        drop(f);
        apply_file_permissions(&tmp, perms);
        apply_group_ownership(&tmp, chown_group);
        std::fs::rename(&tmp, &safe_dest)?;
        let _ = sync_parent_dir(&safe_dest);
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(CoreError::Internal(anyhow::anyhow!(
            "Failed writing NFO sidecar '{}': {err}",
            safe_dest.display()
        )));
    }
    Ok(())
}

/// Best-effort sidecar `.nfo` export executed after a successful import DB commit.
pub(super) async fn write_import_nfo_sidecars(
    cfg: &marquee_domain::naming::MediaManagementConfig,
    ctx: &TargetImportContext,
    matched_episodes: &[episodes::Model],
    root_path: &Path,
    dest_abs: &Path,
) {
    let mut tmdb_id = None;
    let mut tvdb_id = None;
    let mut imdb_id = None;
    for ext in &ctx.external_ids {
        match ext.provider.as_str() {
            "tmdb_movie" | "tmdb_tv" => tmdb_id = ext.external_id.parse::<i32>().ok(),
            "tvdb" => tvdb_id = ext.external_id.parse::<i32>().ok(),
            "imdb" => imdb_id = Some(ext.external_id.clone()),
            _ => {}
        }
    }

    let mut writes: Vec<(std::path::PathBuf, String)> = Vec::new();
    if ctx.media_item.media_type == "movie" {
        if cfg.metadata_nfo_movies {
            let xml = render_movie_nfo(
                &ctx.media_item.title,
                ctx.media_item.year,
                ctx.media_item.overview.as_deref(),
                ctx.media_item.content_rating.as_deref(),
                ctx.media_item.runtime_mins,
                tmdb_id,
                imdb_id.as_deref(),
            );
            writes.push((dest_abs.with_extension("nfo"), xml));
        }
    } else {
        if cfg.metadata_nfo_series
            && let Ok((target_dir, is_standalone)) =
                resolve_target_base_dir_async(root_path.to_path_buf(), ctx.target.folder_path.clone())
                    .await
            && !is_standalone
        {
            let tvshow_nfo = target_dir.join("tvshow.nfo");
            let xml = render_tvshow_nfo(
                &ctx.media_item.title,
                ctx.media_item.year,
                ctx.media_item.overview.as_deref(),
                ctx.media_item.content_rating.as_deref(),
                tmdb_id,
                tvdb_id,
                imdb_id.as_deref(),
            );
            writes.push((tvshow_nfo, xml));
        }
        if cfg.metadata_nfo_episodes
            && let Some(ep) = matched_episodes.first()
        {
            let xml = render_episode_nfo(
                ep.title.as_deref(),
                ep.season_number,
                ep.episode_number,
                ep.air_date.as_deref(),
                ep.overview.as_deref(),
            );
            writes.push((dest_abs.with_extension("nfo"), xml));
        }
    }

    if writes.is_empty() {
        return;
    }
    let root_buf = root_path.to_path_buf();
    let perms_owned = cfg
        .set_permissions
        .then(|| (cfg.chmod_folder.clone(), cfg.chmod_file.clone()));
    let chown_group_owned = resolve_chown_group(cfg).map(str::to_string);
    let _ = tokio::task::spawn_blocking(move || {
        let perms = perms_owned
            .as_ref()
            .map(|(d, f)| (d.as_str(), f.as_str()));
        for (path, xml) in writes {
            if let Err(err) = write_nfo_atomic(
                &root_buf,
                &path,
                &xml,
                perms,
                chown_group_owned.as_deref(),
            ) {
                tracing::warn!(
                    nfo_path = %path.display(),
                    error = %err,
                    "Failed writing sidecar NFO file (import succeeded)"
                );
            }
        }
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_escaped_movie_tvshow_and_episode_nfo_xml() {
        let movie = render_movie_nfo(
            "Tom & Jerry <Classic>",
            Some(2024),
            Some("Plot with \"quotes\" & 'apos'"),
            Some("PG-13"),
            Some(105),
            Some(42),
            Some("tt0123456"),
        );
        assert!(movie.contains("<title>Tom &amp; Jerry &lt;Classic&gt;</title>"));
        assert!(movie.contains("<plot>Plot with &quot;quotes&quot; &amp; &apos;apos&apos;</plot>"));
        assert!(movie.contains("<uniqueid type=\"tmdb\" default=\"true\">42</uniqueid>"));
        assert!(movie.contains("<uniqueid type=\"imdb\" default=\"false\">tt0123456</uniqueid>"));

        let tv = render_tvshow_nfo("Show", Some(2020), None, Some("TV-MA"), None, Some(77), None);
        assert!(tv.contains("<uniqueid type=\"tvdb\" default=\"true\">77</uniqueid>"));

        let ep = render_episode_nfo(Some("Pilot"), 1, 1, Some("2020-01-01"), None);
        assert!(ep.contains("<season>1</season>"));
        assert!(ep.contains("<episode>1</episode>"));
        assert!(ep.contains("<aired>2020-01-01</aired>"));
    }

    #[test]
    fn write_nfo_atomic_writes_inside_root() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("movie.nfo");
        write_nfo_atomic(tmp.path(), &dest, "<movie/>", Some(("755", "640")), None).unwrap();
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "<movie/>");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o640);
        }
    }
}
