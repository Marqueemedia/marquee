//! Input normalization, validation, and foreign-key checks for `QualityService` mutations.
//!
//! Owns the validation facade for quality profiles (`validation::profiles`), custom formats,
//! release/delay profiles, and FK existence checks (`validation::rules`). Does *not* own DB
//! persistence (`quality::{profiles,custom_formats,release_profiles,delay_profiles}`).
//! Invariants: pure input checks run before `write_tx`; FK existence checks execute inside `tx`.

mod profiles;
mod rules;
#[cfg(test)]
mod tests;

pub(in crate::quality) use self::profiles::{
    sanitize_tiers, serialize_simple_config, validate_and_normalize_simple_config,
    validate_contiguous_groups, validate_profile_input,
};
pub(in crate::quality) use self::rules::{
    validate_custom_format_input, validate_delay_profile_input,
    validate_release_profile_input, verify_custom_formats_exist, verify_tags_exist,
};
