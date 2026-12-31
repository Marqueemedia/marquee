//! Pure-Rust deterministic subtitle domain engine (zero I/O, zero DB, zero HTTP).
//!
//! Owns canonical BCP-47 language mapping & provider codes (`lang`), OSDB 64 KiB `moviehash`
//! (`moviehash`), candidate scoring & audio-mismatch gating (`scorer`), UTF-8/ad/SDH scrubbing
//! and SRT/VTT/ASS parsing (`scrubber`), and clean-room DP split/offset/FPS alignment (`align`).
//! Does *not* own provider HTTP clients (`marquee-integrations::subtitles`) or persistence
//! (`marquee-core::subtitles`).

pub mod align;
pub mod lang;
pub mod moviehash;
pub mod scrubber;
pub mod scorer;

#[cfg(test)]
mod tests;

pub use self::align::{
    AlignOptions, AlignmentResult, AlignmentSegment, TimeSpan, align_spans,
    apply_alignment_to_ass, apply_alignment_to_cues,
};
pub use self::lang::{
    canonicalize_subtitle_language, format_subtitle_sidecar_filename, subtitle_languages_match,
    to_opensubtitles_lang_code, to_subdl_lang_code, to_subsource_lang_name,
    to_subvault_iso639_2b,
};
pub use self::moviehash::{
    OSDB_HASH_CHUNK_BYTES, OSDB_MIN_FILE_BYTES, compute_osdb_moviehash_from_chunks,
    compute_osdb_moviehash_reader,
};
pub use self::scrubber::{
    SubtitleCue, decode_subtitle_to_utf8, parse_ass_dialogue_spans, parse_srt, parse_vtt,
    sanitize_subtitle_text, serialize_srt, serialize_vtt, shift_ass_timestamps,
    validate_subtitle_text,
};
pub use self::scorer::{
    SubtitleCandidateMeta, SubtitleProfileItemRule, SubtitleScoreResult, SubtitleTargetContext,
    has_hardcoded_subtitle_tag, is_subtitle_upgradeable, score_subtitle_candidate,
    should_skip_slot_for_audio,
};
