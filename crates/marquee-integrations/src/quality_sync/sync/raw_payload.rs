//! Pure offline parser for pasted Profilarr YAML and TRaSH Guides JSON payloads.
//!
//! Owns `QualitySyncClient::parse_raw_payload` and enforces a 256 KiB payload size cap at the
//! library boundary. Performs zero network or database I/O.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Result, bail};

use super::dto::{
    CatalogKind, ParsedRawPayload, ProfilarrCustomFormat, ProfilarrQualityProfile,
    TrashCustomFormat, TrashQualityProfile,
};
use super::mapper::{
    convert_profilarr_cf, convert_profilarr_profile, convert_trash_cf, convert_trash_profile,
    is_sonarr_media_type, slugify,
};
use super::QualitySyncClient;

const MAX_RAW_PAYLOAD_BYTES: usize = 256 * 1024;

impl QualitySyncClient {
    /// Parse a pasted Profilarr YAML or TRaSH JSON payload purely without database access.
    pub fn parse_raw_payload(
        kind: &str,
        media_type: &str,
        payload: &str,
    ) -> Result<ParsedRawPayload> {
        if payload.len() > MAX_RAW_PAYLOAD_BYTES {
            bail!("Quality sync payload exceeds maximum size of {MAX_RAW_PAYLOAD_BYTES} bytes");
        }
        let is_sonarr = is_sonarr_media_type(media_type);
        match CatalogKind::parse(kind)? {
            CatalogKind::Profilarr => {
                if let Ok(cf) = serde_saphyr::from_str::<ProfilarrCustomFormat>(payload)
                    && !cf.conditions.is_empty()
                {
                    let slug = slugify(&cf.name);
                    let ext_id = format!("profilarr:{slug}");
                    let converted = convert_profilarr_cf(&cf, &ext_id, &HashMap::new())
                        .map_err(anyhow::Error::msg)?;
                    return Ok(ParsedRawPayload::CustomFormat(converted));
                }
                if let Ok(prof) = serde_saphyr::from_str::<ProfilarrQualityProfile>(payload)
                    && (!prof.qualities.is_empty()
                        || prof.cutoff_quality.is_some()
                        || !prof.effective_custom_formats(is_sonarr).is_empty())
                {
                    let slug = slugify(&prof.name);
                    let ext_id = format!("profilarr:{slug}");
                    return Ok(ParsedRawPayload::QualityProfile(convert_profilarr_profile(
                        &prof,
                        media_type,
                        is_sonarr,
                        &ext_id,
                        Some(slug),
                        &BTreeMap::new(),
                    )));
                }
                bail!(
                    "Could not parse payload as a Profilarr Custom Format or Quality Profile YAML"
                );
            }
            CatalogKind::Trash => {
                if let Ok(cf) = serde_json::from_str::<TrashCustomFormat>(payload)
                    && !cf.specifications.is_empty()
                {
                    let converted = convert_trash_cf(&cf, is_sonarr).map_err(anyhow::Error::msg)?;
                    return Ok(ParsedRawPayload::CustomFormat(converted));
                }
                if let Ok(prof) = serde_json::from_str::<TrashQualityProfile>(payload)
                    && (!prof.items.is_empty()
                        || prof.cutoff.is_some()
                        || !prof.format_items.is_empty()
                        || !prof.format_scores.is_empty())
                {
                    let slug = slugify(&prof.name);
                    return Ok(ParsedRawPayload::QualityProfile(convert_trash_profile(
                        &prof,
                        media_type,
                        (!slug.is_empty()).then_some(slug),
                        &BTreeMap::new(),
                        &BTreeMap::new(),
                        &BTreeMap::new(),
                    )));
                }
                bail!(
                    "Could not parse payload as a TRaSH Guides Custom Format or Quality Profile JSON"
                );
            }
        }
    }
}
