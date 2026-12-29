//! Unit and regression tests for `scanner::discovery`.
//!
//! Covers flat-folder/multi-version grouping, incremental standalone-parent handling, multi-part
//! splits, daily air-date precedence, show-folder short-circuiting, and walk-error capping.

use std::collections::HashSet;
use std::path::Path;

use marquee_db::entities::episodes;
use marquee_domain::parser::parse_release_name;
use marquee_domain::{EpisodeId, MediaType, RootFolderId};
use tokio_util::sync::CancellationToken;

use super::super::types::UnmatchedFile;
use super::walk::MAX_DISCOVERY_WALK_ERRORS;
use super::{discover_unmatched_files, group_discovered_candidates, match_episodes_for_file};

fn uf(rel: &str, title: &str, year: Option<i32>) -> UnmatchedFile {
    UnmatchedFile {
        root_folder_id: RootFolderId::new(1),
        relative_path: rel.to_string(),
        size_bytes: 1_000_000,
        parsed_title: title.to_string(),
        parsed_year: year,
        parsed_season: None,
        parsed_episodes: Vec::new(),
    }
}

#[test]
fn flat_folder_same_title_different_years_are_not_multi_version_siblings() {
    let found = vec![
        uf("Movies/Gold (2016).mkv", "Gold", Some(2016)),
        uf("Movies/Gold (2022).mkv", "Gold", Some(2022)),
        uf("Dune (2021)/Dune (2021) 1080p.mkv", "Dune", Some(2021)),
        uf("Dune (2021)/Dune (2021) 2160p.mkv", "Dune", Some(2021)),
    ];
    let mut unmatched = Vec::new();
    let candidates = group_discovered_candidates(
        RootFolderId::new(1),
        Path::new("/movies"),
        MediaType::Movie,
        found,
        &HashSet::new(),
        &mut unmatched,
    );

    let gold_2016 = candidates
        .iter()
        .find(|c| c.folder_rel.contains("Gold (2016)"))
        .unwrap();
    let gold_2022 = candidates
        .iter()
        .find(|c| c.folder_rel.contains("Gold (2022)"))
        .unwrap();
    assert!(!gold_2016.is_multi_version_sibling);
    assert!(!gold_2022.is_multi_version_sibling);

    let dune_1080 = candidates
        .iter()
        .find(|c| c.folder_rel.contains("1080p"))
        .unwrap();
    let dune_2160 = candidates
        .iter()
        .find(|c| c.folder_rel.contains("2160p"))
        .unwrap();
    assert!(dune_1080.is_multi_version_sibling);
    assert!(dune_2160.is_multi_version_sibling);
}

#[test]
fn incremental_multi_version_file_in_owned_standalone_parent_stays_standalone() {
    let found = vec![uf(
        "Dune (2021)/Dune (2021) 2160p.mkv",
        "Dune",
        Some(2021),
    )];
    let owned_parents = HashSet::from([Path::new("/movies/Dune (2021)").to_path_buf()]);
    let mut unmatched = Vec::new();
    let candidates = group_discovered_candidates(
        RootFolderId::new(1),
        Path::new("/movies"),
        MediaType::Movie,
        found,
        &owned_parents,
        &mut unmatched,
    );
    assert_eq!(candidates.len(), 1);
    assert!(candidates[0].is_standalone_file);
    assert!(candidates[0].is_multi_version_sibling);
    assert_eq!(candidates[0].folder_rel, "Dune (2021)/Dune (2021) 2160p.mkv");
}

#[test]
fn daily_air_date_takes_precedence_over_bare_number_in_year_season_folder() {
    let mk = |id: i64, season: i32, ep: i32, air_date: &str| episodes::Model {
        id,
        media_item_id: 1,
        season_id: season as i64,
        season_number: season,
        episode_number: ep,
        absolute_number: None,
        scene_season_number: None,
        scene_episode_number: None,
        scene_absolute_number: None,
        tvdb_id: None,
        title: None,
        overview: None,
        air_date: Some(air_date.to_string()),
        air_timestamp: None,
        runtime_mins: None,
    };
    let eps = vec![
        mk(15, 2026, 15, "2026-01-20"),
        mk(42, 2026, 42, "2026-03-15"),
    ];

    let fname = "The Daily Show - 2026-03-15 - Episode 15.mkv";
    let parsed = parse_release_name(fname);
    let matched = match_episodes_for_file("series", &parsed, fname, Some("Season 2026"), &eps);
    assert_eq!(matched, vec![EpisodeId::new(42)]);
}

#[test]
fn multi_part_grouping_splits_sequels_and_groups_genuine_cd_splits() {
    let found = vec![
        uf(
            "Dune Collection/Dune Part 1 (2021).mkv",
            "Dune Part 1",
            Some(2021),
        ),
        uf(
            "Dune Collection/Dune Part 2 (2024).mkv",
            "Dune Part 2",
            Some(2024),
        ),
        uf(
            "HP/Harry Potter and the Deathly Hallows Part 1 (2010).mkv",
            "Harry Potter and the Deathly Hallows Part 1",
            Some(2010),
        ),
        uf(
            "HP/Harry Potter and the Deathly Hallows Part 2 (2011).mkv",
            "Harry Potter and the Deathly Hallows Part 2",
            Some(2011),
        ),
        uf(
            "LOTR (2001)/Lord of the Rings (2001) - CD1.mkv",
            "Lord of the Rings CD1",
            Some(2001),
        ),
        uf(
            "LOTR (2001)/Lord of the Rings (2001) - CD2.mkv",
            "Lord of the Rings CD2",
            Some(2001),
        ),
    ];
    let mut unmatched = Vec::new();
    let candidates = group_discovered_candidates(
        RootFolderId::new(1),
        Path::new("/movies"),
        MediaType::Movie,
        found,
        &HashSet::new(),
        &mut unmatched,
    );

    assert_eq!(candidates.len(), 5);
    assert!(
        candidates
            .iter()
            .any(|c| c.folder_rel == "Dune Collection/Dune Part 1 (2021).mkv")
    );
    assert!(
        candidates
            .iter()
            .any(|c| c.folder_rel == "Dune Collection/Dune Part 2 (2024).mkv")
    );
    let lotr = candidates
        .iter()
        .find(|c| c.folder_rel == "LOTR (2001)")
        .unwrap();
    assert!(!lotr.is_standalone_file);
    assert_eq!(lotr.files.len(), 2);
}

#[tokio::test]
async fn discover_unmatched_short_circuits_series_show_folders_and_filters_extras() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("tv");
    std::fs::create_dir_all(root.join("Show A/Season 01")).unwrap();
    std::fs::write(root.join("Show A/Season 01/Show.A.S01E01.mkv"), b"ep1").unwrap();
    std::fs::write(root.join("Show A/Season 01/Show.A.S01E02.mkv"), b"ep2").unwrap();
    std::fs::write(root.join("Show A/Season 01/Show.A.S01E03.mkv"), b"ep3").unwrap();
    std::fs::write(root.join("Show A/Show.A-trailer.mkv"), b"trailer").unwrap();
    std::fs::create_dir_all(root.join("Show B/Season 01")).unwrap();
    std::fs::write(root.join("Show B/Season 01/Show.B.S01E01.mkv"), b"ep1").unwrap();
    std::fs::write(root.join("Show B/sample.mkv"), b"sample").unwrap();

    let outcome = discover_unmatched_files(
        RootFolderId::new(1),
        MediaType::Series,
        root,
        HashSet::new(),
        None,
        100,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert!(!outcome.hit_cap);
    assert!(outcome.walk_errors.is_empty());
    assert_eq!(outcome.files.len(), 2);
    const { assert!(MAX_DISCOVERY_WALK_ERRORS == 50); }
}
