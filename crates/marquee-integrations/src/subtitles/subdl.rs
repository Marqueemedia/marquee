//! SubDL REST v1 provider adapter.
//!
//! Quirks: passes `unpack=1` and `hi=1|0` on `/subtitles`, and sends `x-api-key` on `dl.subdl.com`
//! downloads to avoid anonymous throttling; supports both direct unpacked files and season-pack
//! `.zip` extraction via `unpack::extract_subtitle_payload`.

use async_trait::async_trait;
use reqwest::Method;
use secrecy::ExposeSecret;
use serde::Deserialize;
use url::Url;

use marquee_domain::enums::{
    HearingImpairedPolicy, MediaType, SubtitleFormat, SubtitleProviderType,
};
use marquee_domain::subtitles::{canonicalize_subtitle_language, to_subdl_lang_code};

use crate::http::{HttpClientFactory, same_url_origin};
use crate::resilience::HttpResilience;

use super::{
    DownloadedSubtitle, MAX_SUBTITLE_DOWNLOAD_BYTES, MAX_SUBTITLE_JSON_BYTES,
    ProviderSubtitleHit, SubtitleProvider, SubtitleProviderCapabilities, SubtitleProviderConfig,
    SubtitleProviderError, SubtitleSearchQuery, allow_loopback, build_rate_limit_key,
    build_std_headers, client_for_config, ensure_tt_imdb, extract_subtitle_payload_async,
    infer_subtitle_format_from_name, insert_header_secret, map_common_error_status,
    parse_json_body, send_with_manual_redirects, subtitle_provider_capabilities,
    validate_provider_download_url, validate_provider_url,
};

const DEFAULT_SUBDL_DOWNLOAD_BASE: &str = "https://dl.subdl.com";

/// SubDL REST v1 client.
pub struct SubDlProvider {
    cfg: SubtitleProviderConfig,
    api_base_url: Url,
    download_base_url: Url,
    http_factory: HttpClientFactory,
    resilience: HttpResilience,
}

#[derive(Deserialize)]
struct SubDlSearchResponse {
    #[serde(default)]
    status: bool,
    #[serde(default)]
    subtitles: Vec<SubDlEntry>,
}

#[derive(Deserialize)]
struct SubDlEntry {
    #[serde(default)]
    release_name: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    lang: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    hi: Option<bool>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    subtitle_page: Option<String>,
    #[serde(default)]
    n_id: Option<i64>,
    #[serde(default)]
    season: Option<u32>,
    #[serde(default)]
    episode: Option<u32>,
}

impl SubDlProvider {
    pub fn new(
        cfg: SubtitleProviderConfig,
        http_factory: HttpClientFactory,
        resilience: HttpResilience,
    ) -> Result<Self, SubtitleProviderError> {
        let caps = subtitle_provider_capabilities(SubtitleProviderType::SubDl);
        let raw_base = if cfg.base_url.trim().is_empty() {
            caps.default_base_url
        } else {
            cfg.base_url.trim()
        };
        let api_base_url = validate_provider_url(raw_base, allow_loopback(&cfg))?;
        let download_base_url = if allow_loopback(&cfg) && raw_base != caps.default_base_url {
            api_base_url.clone()
        } else {
            validate_provider_url(DEFAULT_SUBDL_DOWNLOAD_BASE, false)?
        };
        if cfg
            .api_key
            .as_ref()
            .is_none_or(|k| k.expose_secret().trim().is_empty())
        {
            return Err(SubtitleProviderError::InvalidConfig(
                "SubDL requires an API key".to_string(),
            ));
        }
        Ok(Self {
            cfg,
            api_base_url,
            download_base_url,
            http_factory,
            resilience,
        })
    }

    fn api_key(&self) -> &str {
        self.cfg
            .api_key
            .as_ref()
            .map(|s| s.expose_secret().trim())
            .unwrap_or("")
    }
}

#[async_trait]
impl SubtitleProvider for SubDlProvider {
    fn provider_type(&self) -> SubtitleProviderType {
        SubtitleProviderType::SubDl
    }

    fn capabilities(&self) -> SubtitleProviderCapabilities {
        subtitle_provider_capabilities(SubtitleProviderType::SubDl)
    }

    async fn test_connection(&self) -> Result<String, SubtitleProviderError> {
        let q = SubtitleSearchQuery {
            media_type: Some(MediaType::Movie),
            imdb_id: Some("tt0133093".to_string()),
            languages: vec!["en".to_string()],
            ..Default::default()
        };
        let hits = self.search(&q).await?;
        Ok(format!("Connected ({} sample hits)", hits.len()))
    }

    async fn search(
        &self,
        query: &SubtitleSearchQuery,
    ) -> Result<Vec<ProviderSubtitleHit>, SubtitleProviderError> {
        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        let mut url = Url::parse(&format!(
            "{}/subtitles",
            self.api_base_url.as_str().trim_end_matches('/')
        ))
        .map_err(|_| SubtitleProviderError::InvalidConfig("Invalid SubDL URL".to_string()))?;

        let is_tv = !matches!(query.media_type, Some(MediaType::Movie))
            && (query.season.is_some() || query.episode.is_some());
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("api_key", self.api_key());
            pairs.append_pair("type", if is_tv { "tv" } else { "movie" });
            pairs.append_pair("subs_per_page", "30");
            pairs.append_pair("unpack", "1");
            if let Some(ref imdb) = query.imdb_id
                && let Some(tt) = ensure_tt_imdb(imdb)
            {
                pairs.append_pair("imdb_id", &tt);
            }
            if let Some(tmdb) = query.tmdb_id {
                pairs.append_pair("tmdb_id", &tmdb.to_string());
            }
            if is_tv {
                if let Some(s) = query.season {
                    pairs.append_pair("season_number", &s.to_string());
                }
                if let Some(e) = query.episode {
                    pairs.append_pair("episode_number", &e.to_string());
                }
            }
            if !query.languages.is_empty() {
                let langs: Vec<String> = query.languages.iter().map(|l| to_subdl_lang_code(l)).collect();
                pairs.append_pair("languages", &langs.join(","));
            }
            match query.hearing_impaired {
                HearingImpairedPolicy::Only => {
                    pairs.append_pair("hi", "1");
                }
                HearingImpairedPolicy::Exclude => {
                    pairs.append_pair("hi", "0");
                }
                _ => {}
            }
        }

        let headers = build_std_headers(&self.cfg.user_agent);
        let rate_key = build_rate_limit_key(SubtitleProviderType::SubDl, self.api_base_url.as_str());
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
            return Err(map_common_error_status(status, &resp_headers, "SubDL"));
        }
        let parsed: SubDlSearchResponse = parse_json_body(&bytes, "SubDL")?;
        if !parsed.status {
            return Ok(Vec::new());
        }

        let mut hits = Vec::new();
        for entry in parsed.subtitles {
            let Some(rel_url) = entry.url.as_deref().filter(|s| !s.trim().is_empty()) else {
                continue;
            };
            let full_dl = if rel_url.starts_with("http://") || rel_url.starts_with("https://") {
                rel_url.to_string()
            } else {
                format!(
                    "{}/{}",
                    self.download_base_url.as_str().trim_end_matches('/'),
                    rel_url.trim_start_matches('/')
                )
            };
            let lang = entry
                .lang
                .as_deref()
                .or(entry.language.as_deref())
                .and_then(canonicalize_subtitle_language)
                .unwrap_or_else(|| "und".to_string());
            let release_name = entry
                .release_name
                .or(entry.name)
                .unwrap_or_default();
            let sub_id = entry
                .n_id
                .map(|id| id.to_string())
                .or(entry.subtitle_page)
                .unwrap_or_else(|| rel_url.to_string());
            let format = infer_subtitle_format_from_name(&release_name)
                .unwrap_or(SubtitleFormat::Srt);
            hits.push(ProviderSubtitleHit {
                provider_type: SubtitleProviderType::SubDl,
                provider_sub_id: sub_id,
                language: lang,
                format,
                release_name,
                forced: false,
                hearing_impaired: entry.hi.unwrap_or(false),
                moviehash_match: false,
                matched_by_id: query.imdb_id.is_some() || query.tmdb_id.is_some(),
                season: entry.season,
                episode: entry.episode,
                download_token: full_dl,
                uploader: entry.author,
                download_count: None,
            });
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
            &[&self.download_base_url, &self.api_base_url],
            &["subdl.com"],
            allow_loopback(&self.cfg),
        )?;
        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        let mut headers = build_std_headers(&self.cfg.user_agent);
        let trusted_subdl_host = same_url_origin(dl_url.as_str(), self.download_base_url.as_str())
            || dl_url.host_str().is_some_and(|h| {
                let lower = h.to_ascii_lowercase();
                lower == "dl.subdl.com" || lower.ends_with(".subdl.com")
            });
        if trusted_subdl_host {
            insert_header_secret(&mut headers, "x-api-key", self.api_key())?;
        }
        let rate_key = build_rate_limit_key(SubtitleProviderType::SubDl, self.download_base_url.as_str());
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
            return Err(map_common_error_status(status, &resp_headers, "SubDL download"));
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
