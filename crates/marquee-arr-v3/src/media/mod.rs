//! Arr v3 media resource bridge (`/movie`, `/series`, `/episode`, `/moviefile`, `/episodefile`, `/credit`, `*/lookup`).
//!
//! Owns module wiring and re-exports across `formatting`, `mappers`, `scope_queries`, and resource
//! handler submodules (`movies`, `series`, `episodes`, `files`, `lookup`, `credits`, `mediacover`).
//! Does *not* own catalog persistence or filesystem scanning (`marquee-core::catalog` / `targets`).
//! Invariant: every submodule enforces `ArrScope` boundaries and delegates strictly to `marquee-core`.

mod credits;
mod episodes;
mod files;
mod formatting;
mod lookup;
mod mappers;
mod mediacover;
mod movies;
mod scope_queries;
mod series;

pub use credits::list_credits;
pub(crate) use episodes::{format_single_episode_arr, format_target_episodes_arr};
pub use episodes::{get_episode, list_episodes, monitor_episodes, update_episode};
pub use files::{
    bulk_delete_episode_files, bulk_delete_movie_files, delete_episode_file, delete_movie_file,
    get_episode_file, get_movie_file, list_episode_files, list_extra_files, list_movie_files,
};
pub(crate) use formatting::{
    arr_languages_from_parsed, arr_languages_from_release_title, arr_original_language,
    arr_quality_payload, ext_id_int, format_arr_utc_datetime, join_abs_path, make_clean_title,
    make_title_slug, normalize_radarr_status, normalize_sonarr_status, root_folder_path_map,
};
pub use lookup::{lookup_movie_by_imdb, lookup_movie_by_tmdb, lookup_movies, lookup_series};
pub(crate) use mappers::{
    MediaCoverCtx, episode_file_to_arr_json, movie_file_to_arr_json, movie_to_arr_json,
    series_to_arr_json,
};
pub(crate) use mediacover::{
    arr_collection_images_json, arr_lookup_images_json, arr_scope_prefix_with_base,
    extract_public_base_path, load_mediacover_ctx,
};
pub use mediacover::{
    get_collection_mediacover, get_mediacover, get_mediacover_proxy, serve_collection_mediacover,
    serve_proxy_mediacover, serve_scoped_mediacover,
};
pub use movies::{
    add_movie, bulk_delete_movies, bulk_edit_movies, delete_movie, get_movie, list_movies,
    update_movie_by_path, update_movie_from_body,
};
pub(crate) use scope_queries::{
    find_scoped_episode_target, list_scoped_targets, list_targets_with_filter,
    load_scoped_target_and_item, load_target_detail_and_item_map, parse_arr_apply_tags,
    parse_arr_min_availability_opt, resolve_exact_scoped_root_folder,
    resolve_routed_target_placement, resolve_scoped_root_folder, validate_arr_path_and_folder,
    validate_arr_quality_profile, validate_arr_tags_exist,
};
pub use series::{
    add_series, bulk_delete_series, bulk_edit_series, delete_series, get_series, list_series,
    update_series_by_path, update_series_from_body,
};

#[cfg(test)]
mod tests {
    use super::formatting::{
        arr_languages_from_audio, format_media_info_languages, make_title_slug,
        normalize_radarr_status, normalize_sonarr_status,
    };
    use serde_json::json;

    #[test]
    fn status_normalization_matches_radarr_and_sonarr_enums() {
        assert_eq!(normalize_radarr_status("Released"), "released");
        assert_eq!(normalize_radarr_status("In Production"), "inCinemas");
        assert_eq!(normalize_radarr_status("Post Production"), "announced");
        assert_eq!(normalize_radarr_status("Planned"), "announced");
        assert_eq!(normalize_radarr_status("Canceled"), "deleted");
        assert_eq!(normalize_radarr_status("unknown"), "tba");

        assert_eq!(normalize_sonarr_status("Returning Series"), "continuing");
        assert_eq!(normalize_sonarr_status("Ended"), "ended");
        assert_eq!(normalize_sonarr_status("Canceled"), "ended");
        assert_eq!(normalize_sonarr_status("Planned"), "upcoming");
        assert_eq!(normalize_sonarr_status("Deleted"), "deleted");
    }

    #[test]
    fn audio_and_subtitle_languages_format_for_bazarr() {
        let langs = arr_languages_from_audio(Some("eng, jpn"));
        assert_eq!(
            langs,
            vec![
                json!({ "id": 1, "name": "English" }),
                json!({ "id": 8, "name": "Japanese" }),
            ]
        );
        assert_eq!(
            arr_languages_from_audio(None),
            vec![json!({ "id": 1, "name": "English" })]
        );
        assert_eq!(format_media_info_languages(Some("eng, jpn")), "eng/jpn");
        assert_eq!(format_media_info_languages(Some("eng/spa, fre")), "eng/spa/fre");
        assert_eq!(format_media_info_languages(None), "");
    }

    #[test]
    fn title_slug_generation_is_clean() {
        assert_eq!(make_title_slug("Dune: Part Two"), "dune-part-two");
        assert_eq!(make_title_slug("  Severance!  "), "severance");
    }

    #[test]
    fn arr_languages_from_parsed_normalizes_regional_dialects_and_dual_audio() {
        use super::formatting::{arr_languages_from_parsed, arr_languages_from_release_title};
        use marquee_domain::parser::ParsedRelease;

        let parsed = ParsedRelease {
            languages: vec![
                "Portuguese (Brazil)".to_string(),
                "Spanish (Latino)".to_string(),
                "Mandarin".to_string(),
                "Cantonese".to_string(),
                "Multi".to_string(),
            ],
            dual_audio: true,
            ..Default::default()
        };
        let langs = arr_languages_from_parsed(&parsed);
        assert_eq!(
            langs,
            vec![
                json!({ "id": 18, "name": "Portuguese" }),
                json!({ "id": 3, "name": "Spanish" }),
                json!({ "id": 10, "name": "Chinese" }),
                json!({ "id": 1, "name": "English" }),
            ]
        );
        // Empty / Multi-only falls back to English.
        assert_eq!(
            arr_languages_from_parsed(&ParsedRelease {
                languages: vec!["Multi".to_string()],
                ..Default::default()
            }),
            vec![json!({ "id": 1, "name": "English" })]
        );
        let from_title = arr_languages_from_release_title("Show.S01E01.1080p.GERMAN.WEB-DL-GRP");
        assert_eq!(from_title, vec![json!({ "id": 4, "name": "German" })]);
    }
}
