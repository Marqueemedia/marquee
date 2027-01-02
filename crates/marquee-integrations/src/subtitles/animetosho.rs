//! AnimeTosho zero-key JSON feed subtitle adapter (primary English & multi-language anime source).
//!
//! Queries `https://feed.animetosho.org/json?aid={anidb_id}` (using `anime_id_mappings.anidb_id`,
//! since per-episode `anidb_eid` is not stored), filters entries and subtitle `attachments[]`
//! by episode number and language, and decompresses standalone `.ass.xz`/`.srt.xz` files via
//! pure-Rust `lzma-rust2` (`unpack::extract_subtitle_payload`).

use async_trait::async_trait;
use reqwest::Method;
use serde::Deserialize;
use url::Url;

use marquee_domain::enums::{SubtitleFormat, SubtitleProviderType};
use marquee_domain::parser::parse_release_name;
use marquee_domain::subtitles::{canonicalize_subtitle_language, subtitle_languages_match};

use crate::http::HttpClientFactory;
use crate::resilience::HttpResilience;

use super::{
    DownloadedSubtitle, MAX_SUBTITLE_DOWNLOAD_BYTES, MAX_SUBTITLE_JSON_BYTES,
    ProviderSubtitleHit, SubtitleProvider, SubtitleProviderCapabilities, SubtitleProviderConfig,
    SubtitleProviderError, SubtitleSearchQuery, allow_loopback, build_rate_limit_key,
    build_std_headers, client_for_config, extract_subtitle_payload_async,
    infer_subtitle_format_from_name, map_common_error_status, parse_json_body,
    send_with_manual_redirects, subtitle_provider_capabilities, validate_provider_download_url,
    validate_provider_url,
};

/// AnimeTosho zero-key JSON feed adapter.
pub struct AnimeToshoProvider {
    cfg: SubtitleProviderConfig,
    api_base_url: Url,
    http_factory: HttpClientFactory,
    resilience: HttpResilience,
}

#[derive(Deserialize)]
struct ToshoEntry {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    attachments: Vec<ToshoAttachment>,
}

#[derive(Deserialize)]
struct ToshoAttachment {
    #[serde(default)]
    id: Option<i64>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, rename = "type")]
    att_type: Option<String>,
    #[serde(default)]
    lang: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

impl AnimeToshoProvider {
    pub fn new(
        cfg: SubtitleProviderConfig,
        http_factory: HttpClientFactory,
        resilience: HttpResilience,
    ) -> Result<Self, SubtitleProviderError> {
        let caps = subtitle_provider_capabilities(SubtitleProviderType::AnimeTosho);
        let raw_base = if cfg.base_url.trim().is_empty() {
            caps.default_base_url
        } else {
            cfg.base_url.trim()
        };
        let api_base_url = validate_provider_url(raw_base, allow_loopback(&cfg))?;
        Ok(Self {
            cfg,
            api_base_url,
            http_factory,
            resilience,
        })
    }
}

fn entry_matches_episode(title: &str, att_name: &str, target_ep: Option<u32>) -> bool {
    let Some(te) = target_ep else {
        return true;
    };
    let check = |s: &str| -> Option<bool> {
        let p = parse_release_name(s);
        let ep = p
            .episode
            .or(p.absolute_episode)
            .and_then(|v| u32::try_from(v).ok())?;
        Some(ep == te)
    };
    check(att_name).or_else(|| check(title)).unwrap_or(false)
}

#[async_trait]
impl SubtitleProvider for AnimeToshoProvider {
    fn provider_type(&self) -> SubtitleProviderType {
        SubtitleProviderType::AnimeTosho
    }

    fn capabilities(&self) -> SubtitleProviderCapabilities {
        subtitle_provider_capabilities(SubtitleProviderType::AnimeTosho)
    }

    async fn test_connection(&self) -> Result<String, SubtitleProviderError> {
        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        let mut url = self.api_base_url.clone();
        url.query_pairs_mut().append_pair("only_tor", "1");
        let headers = build_std_headers(&self.cfg.user_agent);
        let rate_key = build_rate_limit_key(SubtitleProviderType::AnimeTosho, self.api_base_url.as_str());
        let (status, resp_headers, _) = send_with_manual_redirects(
            &client,
            &self.resilience,
            &rate_key,
            self.capabilities().default_rps,
            Method::GET,
            url,
            &headers,
            None,
            allow_loopback(&self.cfg),
            MAX_SUBTITLE_JSON_BYTES,
        )
        .await?;
        if !status.is_success() {
            return Err(map_common_error_status(status, &resp_headers, "AnimeTosho"));
        }
        Ok("Connected to AnimeTosho JSON feed".to_string())
    }

    async fn search(
        &self,
        query: &SubtitleSearchQuery,
    ) -> Result<Vec<ProviderSubtitleHit>, SubtitleProviderError> {
        let Some(anidb_id) = query.anidb_id else {
            return Ok(Vec::new());
        };
        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        let mut url = self.api_base_url.clone();
        url.query_pairs_mut().append_pair("aid", &anidb_id.to_string());
        let headers = build_std_headers(&self.cfg.user_agent);
        let rate_key = build_rate_limit_key(SubtitleProviderType::AnimeTosho, self.api_base_url.as_str());
        let (status, resp_headers, bytes) = send_with_manual_redirects(
            &client,
            &self.resilience,
            &rate_key,
            self.capabilities().default_rps,
            Method::GET,
            url,
            &headers,
            None,
            allow_loopback(&self.cfg),
            MAX_SUBTITLE_JSON_BYTES,
        )
        .await?;
        if !status.is_success() {
            return Err(map_common_error_status(status, &resp_headers, "AnimeTosho"));
        }
        let entries: Vec<ToshoEntry> = parse_json_body(&bytes, "AnimeTosho")?;
        let mut hits = Vec::new();
        for entry in entries {
            let title = entry.title.unwrap_or_default();
            for att in entry.attachments {
                if !att
                    .att_type
                    .as_deref()
                    .is_some_and(|t| t.eq_ignore_ascii_case("subtitle"))
                {
                    continue;
                }
                let Some(att_url) = att.url.as_deref().filter(|s| !s.trim().is_empty()) else {
                    continue;
                };
                let att_name = att.name.unwrap_or_default();
                if !entry_matches_episode(&title, &att_name, query.episode) {
                    continue;
                }
                let lang = att
                    .lang
                    .as_deref()
                    .and_then(canonicalize_subtitle_language)
                    .unwrap_or_else(|| "en".to_string());
                if !query.languages.is_empty()
                    && !query.languages.iter().any(|w| subtitle_languages_match(w, &lang))
                {
                    continue;
                }
                let format = infer_subtitle_format_from_name(&att_name)
                    .unwrap_or(SubtitleFormat::Ass);
                let sub_id = att
                    .id
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| att_url.to_string());
                hits.push(ProviderSubtitleHit {
                    provider_type: SubtitleProviderType::AnimeTosho,
                    provider_sub_id: sub_id,
                    language: lang,
                    format,
                    release_name: if !title.is_empty() { title.clone() } else { att_name },
                    forced: false,
                    hearing_impaired: false,
                    moviehash_match: false,
                    matched_by_id: true,
                    season: None,
                    episode: None,
                    download_token: att_url.to_string(),
                    uploader: None,
                    download_count: None,
                });
            }
        }
        Ok(hits)
    }

    async fn download(
        &self,
        hit: &ProviderSubtitleHit,
        target_season: Option<u32>,
        target_episode: Option<u32>,
    ) -> Result<DownloadedSubtitle, SubtitleProviderError> {
        let dl_url = validate_provider_download_url(
            &hit.download_token,
            &[&self.api_base_url],
            &["animetosho.org"],
            allow_loopback(&self.cfg),
        )?;
        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        let headers = build_std_headers(&self.cfg.user_agent);
        let rate_key = build_rate_limit_key(SubtitleProviderType::AnimeTosho, self.api_base_url.as_str());
        let (status, resp_headers, bytes) = send_with_manual_redirects(
            &client,
            &self.resilience,
            &rate_key,
            self.capabilities().default_rps,
            Method::GET,
            dl_url,
            &headers,
            None,
            allow_loopback(&self.cfg),
            MAX_SUBTITLE_DOWNLOAD_BYTES,
        )
        .await?;
        if !status.is_success() {
            return Err(map_common_error_status(status, &resp_headers, "AnimeTosho download"));
        }
        let (raw_bytes, format, filename) = extract_subtitle_payload_async(
            bytes,
            Some(hit.release_name.clone()),
            target_season,
            target_episode,
        )
        .await?;
        Ok(DownloadedSubtitle {
            raw_bytes,
            format,
            filename,
            quota_remaining: None,
            quota_reset_at: None,
        })
    }
}
