//! Unit and regression tests for `scanner::tmdb_match`.
//!
//! Covers same-title/different-year gating, subtitle and Roman-numeral matching, diacritic
//! folding, Unicode lookalikes, vulgar fractions, and time-colon query variants.

use marquee_domain::parser::parse_release_name;
use marquee_integrations::metadata::TmdbSearchResult;

use super::normalize::build_tmdb_search_queries;
use super::scoring::select_best_tmdb_hit;

fn hit(tmdb_id: i32, title: &str, year: Option<i32>) -> TmdbSearchResult {
    TmdbSearchResult {
        tmdb_id,
        title: title.to_string(),
        original_title: None,
        year,
        overview: None,
        poster_url: None,
        backdrop_url: None,
        vote_average: None,
    }
}

#[test]
fn distinguishes_same_title_different_year_movies() {
    let hits = vec![
        hit(334524, "Gold", Some(2016)),
        hit(760926, "Gold", Some(2022)),
    ];
    assert_eq!(
        select_best_tmdb_hit(&hits, "Gold", Some(2016)),
        Some(334524)
    );
    assert_eq!(
        select_best_tmdb_hit(&hits, "Gold", Some(2022)),
        Some(760926)
    );

    let only_2016 = vec![hit(334524, "Gold", Some(2016))];
    assert_eq!(select_best_tmdb_hit(&only_2016, "Gold", Some(2022)), None);
}

#[test]
fn never_groups_home_2014_with_home_alone_1990() {
    let hits = vec![
        hit(771, "Home Alone", Some(1990)),
        hit(772, "Home Alone 2: Lost in New York", Some(1992)),
    ];
    assert_eq!(select_best_tmdb_hit(&hits, "Home", Some(2014)), None);
    let same_year_wrong_title = vec![hit(999999, "Home Alone", Some(2014))];
    assert_eq!(
        select_best_tmdb_hit(&same_year_wrong_title, "Home", Some(2014)),
        None
    );

    let with_exact = vec![
        hit(771, "Home Alone", Some(1990)),
        hit(228161, "Home", Some(2015)),
        hit(280000, "Home", Some(2014)),
    ];
    assert_eq!(
        select_best_tmdb_hit(&with_exact, "Home", Some(2014)),
        Some(280000)
    );
    assert_eq!(
        select_best_tmdb_hit(&with_exact, "Home Alone", Some(1990)),
        Some(771)
    );
}

#[test]
fn never_groups_the_ring_with_lord_of_the_rings() {
    let hits = vec![
        hit(121, "The Lord of the Rings: The Two Towers", Some(2002)),
        hit(565, "The Ring", Some(2002)),
    ];
    assert_eq!(
        select_best_tmdb_hit(&hits, "The Ring", Some(2002)),
        Some(565)
    );
    assert_eq!(
        select_best_tmdb_hit(&hits, "The Lord of the Rings - The Two Towers", Some(2002)),
        Some(121)
    );

    let only_lotr = vec![hit(
        121,
        "The Lord of the Rings: The Two Towers",
        Some(2002),
    )];
    assert_eq!(
        select_best_tmdb_hit(&only_lotr, "The Ring", Some(2002)),
        None
    );

    let only_ring = vec![hit(565, "The Ring", Some(2002))];
    assert_eq!(
        select_best_tmdb_hit(
            &only_ring,
            "The Lord of the Rings: The Two Towers",
            Some(2002)
        ),
        None
    );
}

#[test]
fn supports_valid_subtitles_roman_numerals_diacritics_original_title_and_off_by_one_year() {
    let lotr = vec![hit(
        120,
        "The Lord of the Rings: The Fellowship of the Ring",
        Some(2001),
    )];
    assert_eq!(
        select_best_tmdb_hit(&lotr, "The Fellowship of the Ring", Some(2001)),
        Some(120)
    );

    let borat = vec![hit(
        496,
        "Borat: Cultural Learnings of America for Make Benefit Glorious Nation of Kazakhstan",
        Some(2006),
    )];
    assert_eq!(select_best_tmdb_hit(&borat, "Borat", Some(2006)), Some(496));

    let mi3 = vec![hit(956, "Mission: Impossible III", Some(2006))];
    assert_eq!(
        select_best_tmdb_hit(&mi3, "Mission Impossible 3", Some(2006)),
        Some(956)
    );

    let amelie = vec![hit(194, "Amélie", Some(2001))];
    assert_eq!(
        select_best_tmdb_hit(&amelie, "Amelie", Some(2001)),
        Some(194)
    );

    let mut ringu = hit(2671, "The Ring", Some(1998));
    ringu.original_title = Some("Ringu".to_string());
    assert_eq!(
        select_best_tmdb_hit(&[ringu], "Ringu", Some(1998)),
        Some(2671)
    );

    let gold_split = vec![
        hit(334524, "Gold", Some(2016)),
        hit(760926, "Gold", Some(2022)),
    ];
    assert_eq!(
        select_best_tmdb_hit(&gold_split, "Gold", Some(2017)),
        Some(334524)
    );
}

#[test]
fn handles_special_characters_colons_superscripts_fractions_and_nfd_accents() {
    let yuma = vec![hit(5176, "3:10 to Yuma", Some(2007))];
    for disk_name in [
        "3:10 to Yuma (2007)",
        "3-10 to Yuma (2007)",
        "3 10 to Yuma (2007)",
        "310 to Yuma (2007)",
        "3.10.to.Yuma.2007.1080p.BluRay.mkv",
        "3\u{A789}10 to Yuma (2007)",
        "3\u{02D0}10 to Yuma (2007)",
        "3\u{FF1A}10 to Yuma (2007)",
    ] {
        let parsed = parse_release_name(disk_name);
        assert_eq!(parsed.year, Some(2007), "year parse failed for {disk_name}");
        assert_eq!(
            select_best_tmdb_hit(&yuma, &parsed.title, parsed.year),
            Some(5176),
            "expected match for {disk_name} (parsed title: {:?})",
            parsed.title
        );
    }
    assert!(
        build_tmdb_search_queries("3-10 to Yuma")
            .iter()
            .any(|q| q == "3:10 to yuma")
    );
    assert!(
        build_tmdb_search_queries("310 to Yuma")
            .iter()
            .any(|q| q == "3:10 to yuma")
    );
    assert!(
        build_tmdb_search_queries("11-14")
            .iter()
            .any(|q| q == "11:14")
    );

    let alien3 = vec![hit(8077, "Alien³", Some(1992))];
    for disk_name in [
        "Alien³ (1992)",
        "Alien 3 (1992)",
        "Alien3 (1992)",
        "Alien^3 (1992)",
        "Alien³.1992.1080p.BluRay.mkv",
    ] {
        let parsed = parse_release_name(disk_name);
        assert_eq!(parsed.year, Some(1992), "year parse failed for {disk_name}");
        assert_eq!(
            select_best_tmdb_hit(&alien3, &parsed.title, parsed.year),
            Some(8077),
            "expected match for {disk_name} (parsed title: {:?})",
            parsed.title
        );
    }
    assert!(
        build_tmdb_search_queries("Alien³")
            .iter()
            .any(|q| q == "alien 3")
    );
    assert!(
        build_tmdb_search_queries("Alien3")
            .iter()
            .any(|q| q == "alien 3")
    );

    let deja_vu = vec![hit(7551, "Déjà Vu", Some(2006))];
    for disk_name in [
        "Déjà Vu (2006)",
        "De\u{0301}ja\u{0300} Vu (2006)",
        "Deja Vu (2006)",
        "Déjà.Vu.2006.1080p.BluRay.mkv",
    ] {
        let parsed = parse_release_name(disk_name);
        assert_eq!(
            parsed.year,
            Some(2006),
            "year parse failed for {disk_name:?}"
        );
        assert_eq!(
            select_best_tmdb_hit(&deja_vu, &parsed.title, parsed.year),
            Some(7551),
            "expected match for {disk_name:?} (parsed title: {:?})",
            parsed.title
        );
    }
    assert!(
        build_tmdb_search_queries("De\u{0301}ja\u{0300} Vu")
            .iter()
            .any(|q| q == "deja vu")
    );

    let walle = vec![hit(10681, "WALL·E", Some(2008))];
    assert_eq!(
        select_best_tmdb_hit(&walle, "WALL-E", Some(2008)),
        Some(10681)
    );
    assert_eq!(
        select_best_tmdb_hit(&walle, "WALLE", Some(2008)),
        Some(10681)
    );

    let naked_gun_2 = vec![hit(
        36597,
        "The Naked Gun 2½: The Smell of Fear",
        Some(1991),
    )];
    assert_eq!(
        select_best_tmdb_hit(&naked_gun_2, "The Naked Gun 2 1-2", Some(1991)),
        Some(36597)
    );
    let naked_gun_3 = vec![hit(
        36593,
        "The Naked Gun 33⅓: The Final Insult",
        Some(1994),
    )];
    assert_eq!(
        select_best_tmdb_hit(&naked_gun_3, "The Naked Gun 33 1-3", Some(1994)),
        Some(36593)
    );
    let eight_half = vec![hit(422, "8½", Some(1963))];
    assert_eq!(
        select_best_tmdb_hit(&eight_half, "8 1-2", Some(1963)),
        Some(422)
    );

    let schindler = vec![hit(424, "Schindler's List", Some(1993))];
    assert_eq!(
        select_best_tmdb_hit(&schindler, "Schindler\u{02BC}s List", Some(1993)),
        Some(424)
    );
}
