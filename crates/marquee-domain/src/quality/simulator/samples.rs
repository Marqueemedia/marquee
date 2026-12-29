//! Curated release sample packs for the Quality Profile Live Simulator.
//!
//! Owns `SampleRelease` and `build_sample_pack` across `standard` (Movie/TV/Anime), `daily`
//! (talk/news broadcast), `foreign` (*Squid Game* Korean original vs 3rd-language dubs), and
//! `anime_movie` (*Suzume* mapped AniList movie in a standard Movie library).

use crate::quality::{QualityProfile, SeaDexMatch};

pub(super) struct SampleRelease {
    pub label: String,
    pub title: String,
    pub size_gb: f64,
    pub original_language: Option<&'static str>,
    pub seadex_match: Option<SeaDexMatch>,
    pub is_anime_content: bool,
    pub is_daily_series: bool,
}

pub(super) fn build_sample_pack(
    profile: &QualityProfile,
    scenario: Option<&str>,
) -> Vec<SampleRelease> {
    if let Some(sc) = scenario {
        match sc {
            "daily" => return daily_samples(),
            "foreign" => return foreign_samples(),
            "anime_movie" => return anime_movie_samples(),
            _ => {}
        }
    }

    if profile.media_type.eq_ignore_ascii_case("anime") {
        anime_series_samples()
    } else if profile.simple_config.as_ref().is_some_and(|c| {
        c.enabled && c.archetype.trim().eq_ignore_ascii_case("tv_daily")
    }) {
        daily_samples()
    } else if profile.simple_config.as_ref().is_some_and(|c| {
        c.enabled && c.archetype.trim().eq_ignore_ascii_case("anime_movie")
    }) {
        anime_movie_samples()
    } else if profile.media_type.eq_ignore_ascii_case("tv")
        || profile.media_type.eq_ignore_ascii_case("series")
    {
        tv_weekly_samples()
    } else {
        movie_samples()
    }
}

fn daily_samples() -> Vec<SampleRelease> {
    vec![
        SampleRelease {
            label: "1080p WEB-DL (Air+5h · Clean Streaming)".to_string(),
            title: "The.Daily.Show.2026.10.28.1080p.WEB-DL.AAC2.0.H.264-NTb".to_string(),
            size_gb: 1.05,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: true,
        },
        SampleRelease {
            label: "1080p HEVC (Air+35m · Compact Fast-TV)".to_string(),
            title: "The.Daily.Show.2026.10.28.1080p.WEBRip.HEVC.x265-MeGusta".to_string(),
            size_gb: 0.34,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: true,
        },
        SampleRelease {
            label: "720p HDTV Broadcast (Air+14m · SYNCOPY)".to_string(),
            title: "The.Daily.Show.2026.10.28.720p.HDTV.x264-SYNCOPY".to_string(),
            size_gb: 0.58,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: true,
        },
        SampleRelease {
            label: "SD Broadcast Fallback (480p)".to_string(),
            title: "The.Daily.Show.2026.10.28.480p.HDTV.x264-GRP".to_string(),
            size_gb: 0.28,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: true,
        },
        SampleRelease {
            label: "HDTV (Hardcoded Subs / Junk)".to_string(),
            title: "The.Daily.Show.2026.10.28.720p.HDTV.HC.KORSUB.x264-JUNK".to_string(),
            size_gb: 0.45,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: true,
        },
    ]
}

fn foreign_samples() -> Vec<SampleRelease> {
    vec![
        SampleRelease {
            label: "1080p NF WEB-DL (Original Korean + Softsubs)".to_string(),
            title: "Squid.Game.S02E01.KOREAN.1080p.NF.WEB-DL.DDP5.1.Atmos.H.264-FLUX".to_string(),
            size_gb: 2.9,
            original_language: Some("ko"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p NF WEB-DL (Multi / Dual Audio)".to_string(),
            title: "Squid.Game.S02E01.MULTi.DUAL.1080p.NF.WEB-DL.DDP5.1.H.264-NTb".to_string(),
            size_gb: 3.3,
            original_language: Some("ko"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p NF WEB-DL (3rd-Language Russian Dub)".to_string(),
            title: "Squid.Game.S02E01.RUSSIAN.DUBBED.1080p.NF.WEB-DL.DDP5.1.H.264-RUGROUP".to_string(),
            size_gb: 2.7,
            original_language: Some("ko"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p NF WEB-DL (3rd-Language French Dub)".to_string(),
            title: "Squid.Game.S02E01.FRENCH.1080p.NF.WEB-DL.DDP5.1.H.264-FRTV".to_string(),
            size_gb: 2.6,
            original_language: Some("ko"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
    ]
}

fn anime_movie_samples() -> Vec<SampleRelease> {
    vec![
        SampleRelease {
            label: "1080p Blu-ray (SeaDex Best · 10-bit HEVC Dual-Audio)".to_string(),
            title: "[Vodes] Suzume (2022) [1080p BluRay 10bit HEVC Dual-Audio FLAC 5.1]".to_string(),
            size_gb: 14.2,
            original_language: Some("ja"),
            seadex_match: Some(SeaDexMatch {
                is_best: true,
                dual_audio: true,
                release_group: Some("Vodes".to_string()),
                matched_by: "group".to_string(),
                notes: Some("Simulated SeaDex Best Anime Movie".to_string()),
            }),
            is_anime_content: true,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p CR WEB-DL (Japanese + Softsubs)".to_string(),
            title: "Suzume.2022.JAPANESE.1080p.CR.WEB-DL.AAC2.0.H.264-SubsPlease".to_string(),
            size_gb: 5.4,
            original_language: Some("ja"),
            seadex_match: None,
            is_anime_content: true,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p Blu-ray (Unsubbed [RAW])".to_string(),
            title: "[RAW] Suzume no Tojimari (2022) 1080p BluRay HEVC-BDGROUP".to_string(),
            size_gb: 16.0,
            original_language: Some("ja"),
            seadex_match: None,
            is_anime_content: true,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p Blu-ray (3rd-Language German Dub)".to_string(),
            title: "Suzume.2022.GERMAN.DUBBED.1080p.BluRay.x264-DEGROUP".to_string(),
            size_gb: 8.9,
            original_language: Some("ja"),
            seadex_match: None,
            is_anime_content: true,
            is_daily_series: false,
        },
    ]
}

fn anime_series_samples() -> Vec<SampleRelease> {
    vec![
        SampleRelease {
            label: "1080p Blu-ray (SeaDex Best · 10-bit FLAC · Dual Audio)".to_string(),
            title: "[Judas] Frieren - 01 [1080p][BluRay][10bit][FLAC][Dual-Audio].mkv".to_string(),
            size_gb: 1.45,
            original_language: Some("ja"),
            seadex_match: Some(SeaDexMatch {
                is_best: true,
                dual_audio: true,
                release_group: Some("Judas".to_string()),
                matched_by: "group".to_string(),
                notes: Some("Simulated SeaDex Best release".to_string()),
            }),
            is_anime_content: true,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p Blu-ray (Archival 10-bit FLAC · Subbed)".to_string(),
            title: "[EMBER] Frieren - 01 [1080p][BluRay][10bit][FLAC].mkv".to_string(),
            size_gb: 1.35,
            original_language: Some("ja"),
            seadex_match: None,
            is_anime_content: true,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p WEB-DL (Weekly Simulcast · SubsPlease)".to_string(),
            title: "[SubsPlease] Frieren - 01 (1080p) [ABC12345].mkv".to_string(),
            size_gb: 0.72,
            original_language: Some("ja"),
            seadex_match: None,
            is_anime_content: true,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p WEB-DL (English Dub-Only)".to_string(),
            title: "[Group] Frieren - 01 [1080p WEB-DL ENGLISH DUB].mkv".to_string(),
            size_gb: 0.68,
            original_language: Some("ja"),
            seadex_match: None,
            is_anime_content: true,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p WEBRip (Dual Audio · Compact x265)".to_string(),
            title: "[ASW] Frieren - 01 [1080p WEBRip HEVC Dual Audio].mkv".to_string(),
            size_gb: 0.48,
            original_language: Some("ja"),
            seadex_match: None,
            is_anime_content: true,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p WEB-DL (AV1 Encode)".to_string(),
            title: "[Group] Frieren - 01 [1080p WEB-DL AV1].mkv".to_string(),
            size_gb: 0.42,
            original_language: Some("ja"),
            seadex_match: None,
            is_anime_content: true,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p WEB-DL (Unsubbed RAW)".to_string(),
            title: "[Leopard-Raws] Frieren - 01 [1080p][RAW].mkv".to_string(),
            size_gb: 0.85,
            original_language: Some("ja"),
            seadex_match: None,
            is_anime_content: true,
            is_daily_series: false,
        },
    ]
}

fn tv_weekly_samples() -> Vec<SampleRelease> {
    vec![
        SampleRelease {
            label: "4K Blu-ray + DV/HDR10 + Atmos".to_string(),
            title: "Severance.S02E01.2160p.UHD.BluRay.DV.HDR10.TrueHD.Atmos.x265-DON".to_string(),
            size_gb: 9.8,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "4K WEB-DL + DV/HDR10 (Apple TV+)".to_string(),
            title: "Severance.S02E01.2160p.ATVP.WEB-DL.DDP5.1.Atmos.DV.HDR10.H.265-FLUX".to_string(),
            size_gb: 6.2,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "4K WEB-DL (Dolby Vision only, no HDR10)".to_string(),
            title: "Severance.S02E01.2160p.ATVP.WEB-DL.DDP5.1.DV.H.265-NTb".to_string(),
            size_gb: 5.9,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p Blu-ray (Season Boxset)".to_string(),
            title: "Severance.S02E01.1080p.BluRay.DDP5.1.x264-SPARKS".to_string(),
            size_gb: 4.4,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p WEB-DL (Apple TV+, H.264)".to_string(),
            title: "Severance.S02E01.1080p.ATVP.WEB-DL.DDP5.1.H.264-NTb".to_string(),
            size_gb: 2.8,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p WEBRip (Compact x265 · QxR)".to_string(),
            title: "Severance.S02E01.1080p.WEBRip.x265.10bit.AAC5.1-QxR".to_string(),
            size_gb: 1.4,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p WEB-DL (AV1 Encode)".to_string(),
            title: "Severance.S02E01.1080p.WEB-DL.AV1.DDP5.1-GRP".to_string(),
            size_gb: 1.1,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p WEB-DL (Hardcoded Subs / Junk)".to_string(),
            title: "Severance.S02E01.1080p.WEB-DL.HC.x264-GRP".to_string(),
            size_gb: 1.8,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p WEB-DL (Foreign Only · French)".to_string(),
            title: "Severance.S02E01.FRENCH.1080p.WEB-DL.DDP5.1.H.264-GRP".to_string(),
            size_gb: 2.4,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p HDTV (Air-Night Broadcast)".to_string(),
            title: "Severance.S02E01.1080p.HDTV.x264-KILLERS".to_string(),
            size_gb: 2.1,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "720p WEB-DL (Compact Encoder · MeGusta)".to_string(),
            title: "Severance.S02E01.720p.WEB-DL.x264-MeGusta".to_string(),
            size_gb: 0.7,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "720p HDTV Broadcast (KILLERS)".to_string(),
            title: "Severance.S02E01.720p.HDTV.x264-KILLERS".to_string(),
            size_gb: 0.9,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
    ]
}

fn movie_samples() -> Vec<SampleRelease> {
    vec![
        SampleRelease {
            label: "4K Remux + DV/HDR10 + TrueHD Atmos".to_string(),
            title: "Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX.DV.HDR10.TrueHD.Atmos.7.1.HEVC-FraMeSToR".to_string(),
            size_gb: 68.5,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "4K Blu-ray + DV/HDR10 + Atmos".to_string(),
            title: "Dune.Part.Two.2024.2160p.UHD.BluRay.DV.HDR10.TrueHD.Atmos.x265-DON".to_string(),
            size_gb: 26.2,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "4K WEB-DL + DV/HDR10 (Safe Hybrid · MA)".to_string(),
            title: "Dune.Part.Two.2024.2160p.MA.WEB-DL.DDP5.1.Atmos.DV.HDR10.H.265-FLUX".to_string(),
            size_gb: 17.8,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "4K WEB-DL (Dolby Vision only, no HDR10)".to_string(),
            title: "Dune.Part.Two.2024.2160p.ATVP.WEB-DL.DDP5.1.DV.H.265-NTb".to_string(),
            size_gb: 15.6,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p Blu-ray Remux (Opt-In Only)".to_string(),
            title: "Dune.Part.Two.2024.1080p.BluRay.REMUX.AVC.TrueHD.Atmos-FraMeSToR".to_string(),
            size_gb: 34.5,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p Blu-ray (IMAX, Trusted Group)".to_string(),
            title: "Dune.Part.Two.2024.IMAX.1080p.BluRay.DDP5.1.x264-SPARKS".to_string(),
            size_gb: 14.5,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p Blu-ray (Compact x265 · QxR)".to_string(),
            title: "Dune.Part.Two.2024.1080p.BluRay.x265.10bit.AAC5.1-QxR".to_string(),
            size_gb: 4.8,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p WEB-DL (Amazon, Repack)".to_string(),
            title: "Dune.Part.Two.2024.1080p.AMZN.WEB-DL.DDP5.1.H.264-NTb.REPACK".to_string(),
            size_gb: 9.2,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p WEB-DL (AV1 Encode)".to_string(),
            title: "Dune.Part.Two.2024.1080p.WEB-DL.AV1.DDP5.1-GRP".to_string(),
            size_gb: 3.8,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p Blu-ray (3D HSBS / Hardcoded Subs)".to_string(),
            title: "Dune.Part.Two.2024.1080p.BluRay.3D.HSBS.HC.x264-GRP".to_string(),
            size_gb: 9.5,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p WEB-DL (Foreign Only · French)".to_string(),
            title: "Dune.Part.Two.2024.FRENCH.1080p.WEB-DL.DDP5.1.H.264-GRP".to_string(),
            size_gb: 8.4,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "1080p WEBRip (Micro-encode / YTS)".to_string(),
            title: "Dune.Part.Two.2024.1080p.WEBRip.x264-YTS".to_string(),
            size_gb: 1.6,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "Telesync / Screener".to_string(),
            title: "Dune.Part.Two.2024.HDTS.x264-COLLECTiVE".to_string(),
            size_gb: 1.8,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
        SampleRelease {
            label: "CAM / Workprint".to_string(),
            title: "Dune.Part.Two.2024.HDCAM.x264-COLLECTiVE".to_string(),
            size_gb: 1.3,
            original_language: Some("en"),
            seadex_match: None,
            is_anime_content: false,
            is_daily_series: false,
        },
    ]
}
