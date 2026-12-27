//! IMDb public ratings dataset (`title.ratings.tsv.gz`) streaming downloader and parser.
//!
//! Owns ETag-conditioned fetching with SSRF-safe manual redirects and bounded gzip TSV parsing
//! matched against a target `imdb_id` set. Does *not* own DB persistence (`marquee-core`).
//! Invariant: uses `get_or_build_no_redirects` and validates every redirect hop against
//! cloud-metadata SSRF and public→private host transitions.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;
use reqwest::StatusCode;
use reqwest::header::{ETAG, IF_NONE_MATCH, LOCATION};
use url::Url;

use crate::http::{
    HttpClientFactory, is_public_origin_url, reject_cloud_metadata_url, reject_url_credentials,
    validate_redirect_target,
};
use crate::resilience::{ClassifiedHttpError, HttpResilience};

pub const DEFAULT_IMDB_RATINGS_URL: &str = "https://datasets.imdbws.com/title.ratings.tsv.gz";
const MAX_DATASET_BYTES: usize = 64 * 1024 * 1024; // 64 MiB safety cap (~8 MiB typical)
const MAX_IMDB_REDIRECTS: usize = 5;

pub type ImdbRatingsMap = HashMap<String, (f64, i32)>;

#[derive(Debug, Clone)]
pub enum ImdbRatingsSyncResult {
    NotModified,
    Updated {
        etag: Option<String>,
        total_rows: usize,
        /// `imdb_id` (`tt...`) -> `(rating, votes)`
        matched: ImdbRatingsMap,
    },
}

#[derive(Clone)]
pub struct ImdbRatingsClient {
    factory: HttpClientFactory,
    dataset_url: String,
    resilience: Option<HttpResilience>,
}

impl ImdbRatingsClient {
    pub fn new(factory: HttpClientFactory, dataset_url: &str) -> Result<Self> {
        let url_str = if dataset_url.trim().is_empty() {
            DEFAULT_IMDB_RATINGS_URL
        } else {
            dataset_url.trim()
        };
        let parsed = Url::parse(url_str).context("Invalid IMDb ratings dataset URL")?;
        if !matches!(parsed.scheme(), "http" | "https") {
            bail!("IMDb ratings dataset URL must use http or https");
        }
        reject_cloud_metadata_url(url_str)?;
        reject_url_credentials(&parsed)?;
        Ok(Self {
            factory,
            dataset_url: url_str.to_string(),
            resilience: None,
        })
    }

    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = Some(resilience);
        self
    }

    /// Downloads `title.ratings.tsv.gz` (with optional `If-None-Match` ETag and manual SSRF-safe
    /// redirects) and extracts only ratings matching `target_imdb_ids` (normalized lowercase `tt...`).
    pub async fn sync_ratings(
        &self,
        target_imdb_ids: &HashSet<String>,
        cached_etag: Option<&str>,
    ) -> Result<ImdbRatingsSyncResult> {
        if target_imdb_ids.is_empty() {
            return Ok(ImdbRatingsSyncResult::Updated {
                etag: cached_etag.map(ToString::to_string),
                total_rows: 0,
                matched: HashMap::new(),
            });
        }

        let initial_url = Url::parse(&self.dataset_url).context("Invalid IMDb dataset URL")?;
        let mut entered_public = is_public_origin_url(&initial_url);
        let mut current_url = initial_url;
        let etag_hdr = cached_etag
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let resp = 'redir: {
            for hop in 0..=MAX_IMDB_REDIRECTS {
                reject_cloud_metadata_url(current_url.as_str())?;
                let client = if entered_public {
                    self.factory
                        .get_or_build_public_only_no_redirects(false, None)
                        .await?
                } else {
                    self.factory.get_or_build_no_redirects(false, None).await?
                };
                let req_url = current_url.to_string();
                let make_req = || {
                    let mut req = client.get(&req_url).timeout(Duration::from_secs(120));
                    if let Some(ref etag) = etag_hdr {
                        req = req.header(IF_NONE_MATCH, etag);
                    }
                    req
                };
                let resp = if let Some(ref resilience) = self.resilience {
                    resilience
                        .send_with_retry("imdb_ratings", make_req)
                        .await
                        .context("IMDb ratings dataset request failed")?
                } else {
                    make_req()
                        .send()
                        .await
                        .map_err(|e| e.without_url())
                        .context("IMDb ratings dataset request failed")?
                };

                if matches!(
                    resp.status(),
                    StatusCode::MOVED_PERMANENTLY
                        | StatusCode::FOUND
                        | StatusCode::SEE_OTHER
                        | StatusCode::TEMPORARY_REDIRECT
                        | StatusCode::PERMANENT_REDIRECT
                ) {
                    if hop == MAX_IMDB_REDIRECTS {
                        bail!(
                            "IMDb ratings dataset exceeded maximum safe redirect hops ({MAX_IMDB_REDIRECTS})"
                        );
                    }
                    let location = resp
                        .headers()
                        .get(LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .context("IMDb ratings redirect missing Location header")?;
                    current_url =
                        validate_redirect_target(&current_url, location, entered_public)
                            .await
                            .context("Blocked unsafe IMDb ratings redirect")?;
                    entered_public |= is_public_origin_url(&current_url);
                    continue;
                }

                break 'redir resp;
            }
            unreachable!("IMDb redirect loop always breaks or returns Err")
        };

        if resp.status() == StatusCode::NOT_MODIFIED {
            return Ok(ImdbRatingsSyncResult::NotModified);
        }
        if !resp.status().is_success() {
            let status = resp.status();
            return Err(ClassifiedHttpError::from_status_and_headers(
                status,
                resp.headers(),
                format!("IMDb ratings dataset returned HTTP {}", status.as_u16()),
            )
            .into());
        }
        let etag = resp
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let bytes = crate::http::read_limited_bytes(resp, MAX_DATASET_BYTES)
            .await
            .context("Failed reading IMDb ratings dataset body")?;

        let targets: HashSet<String> = target_imdb_ids
            .iter()
            .map(|id| id.trim().to_ascii_lowercase())
            .filter(|id| !id.is_empty())
            .collect();

        let (total_rows, matched) = tokio::task::spawn_blocking(move || {
            parse_ratings_tsv_gz(&bytes, &targets)
        })
        .await
        .context("IMDb ratings parser task failed")??;

        Ok(ImdbRatingsSyncResult::Updated {
            etag,
            total_rows,
            matched,
        })
    }
}

/// Maximum uncompressed TSV bytes accepted when streaming a gzipped IMDb dataset (guards against gzip bombs).
const MAX_DECOMPRESSED_DATASET_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum single TSV line length (a valid IMDb ratings row is < 64 bytes).
const MAX_TSV_LINE_BYTES: usize = 16 * 1024;

/// Decompresses gzipped (or plain TSV fallback) IMDb `title.ratings.tsv` and extracts rows matching `targets`.
pub fn parse_ratings_tsv_gz(
    bytes: &[u8],
    targets: &HashSet<String>,
) -> Result<(usize, ImdbRatingsMap)> {
    parse_ratings_tsv_gz_with_limit(bytes, targets, MAX_DECOMPRESSED_DATASET_BYTES)
}

fn parse_ratings_tsv_gz_with_limit(
    bytes: &[u8],
    targets: &HashSet<String>,
    max_decompressed_bytes: u64,
) -> Result<(usize, ImdbRatingsMap)> {
    let is_gzip = bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b;
    if is_gzip {
        let decoder = GzDecoder::new(bytes).take(max_decompressed_bytes.saturating_add(1));
        parse_ratings_reader(BufReader::new(decoder), targets, max_decompressed_bytes)
    } else {
        let limited = bytes.take(max_decompressed_bytes.saturating_add(1));
        parse_ratings_reader(BufReader::new(limited), targets, max_decompressed_bytes)
    }
}

fn parse_ratings_reader<R: BufRead>(
    mut reader: R,
    targets: &HashSet<String>,
    max_decompressed_bytes: u64,
) -> Result<(usize, ImdbRatingsMap)> {
    // Normalize target IDs only if caller passed uppercase/whitespace entries.
    let owned_targets: Option<HashSet<String>> = if targets
        .iter()
        .any(|id| id.bytes().any(|b| b.is_ascii_uppercase() || b.is_ascii_whitespace()))
    {
        Some(
            targets
                .iter()
                .map(|id| id.trim().to_ascii_lowercase())
                .filter(|id| !id.is_empty())
                .collect(),
        )
    } else {
        None
    };
    let lookup_targets = owned_targets.as_ref().unwrap_or(targets);

    let mut matched = HashMap::with_capacity(lookup_targets.len().min(4096));
    let mut line_buf: Vec<u8> = Vec::with_capacity(128);
    let mut total_rows = 0usize;
    let mut total_bytes: u64 = 0;
    let mut is_header = true;

    loop {
        line_buf.clear();
        let n = (&mut reader)
            .take((MAX_TSV_LINE_BYTES + 1) as u64)
            .read_until(b'\n', &mut line_buf)
            .context("Failed reading IMDb ratings TSV stream")?;
        if n == 0 {
            break;
        }
        if line_buf.len() > MAX_TSV_LINE_BYTES {
            bail!(
                "IMDb ratings TSV line exceeded maximum allowed length ({MAX_TSV_LINE_BYTES} bytes)"
            );
        }
        total_bytes = total_bytes.saturating_add(n as u64);
        if total_bytes > max_decompressed_bytes {
            bail!(
                "IMDb ratings dataset exceeded maximum decompressed size ({max_decompressed_bytes} bytes)"
            );
        }
        // Zero-alloc ASCII fast path avoids 1.5M per-line String heap allocations.
        let line_cow = match std::str::from_utf8(&line_buf) {
            Ok(s) => std::borrow::Cow::Borrowed(s),
            Err(_) => String::from_utf8_lossy(&line_buf),
        };
        let trimmed = line_cow.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }
        if is_header {
            is_header = false;
            if trimmed.starts_with("tconst\t") {
                continue;
            }
        }
        total_rows += 1;
        let mut parts = trimmed.split('\t');
        let Some(tconst) = parts.next() else {
            continue;
        };
        let tconst_trimmed = tconst.trim();
        let hit_key: Option<String> = if tconst_trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
            let low = tconst_trimmed.to_ascii_lowercase();
            lookup_targets.contains(&low).then_some(low)
        } else if lookup_targets.contains(tconst_trimmed) {
            Some(tconst_trimmed.to_string())
        } else {
            None
        };
        let Some(key) = hit_key else {
            continue;
        };
        let (Some(avg_str), Some(votes_str)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Ok(rating) = avg_str.trim().parse::<f64>() else {
            continue;
        };
        let Ok(votes) = votes_str.trim().parse::<i32>() else {
            continue;
        };
        if rating.is_finite() && (0.0..=10.0).contains(&rating) && votes >= 0 {
            matched.insert(key, (rating, votes));
            if matched.len() == lookup_targets.len() {
                // Fast exit once every library title has been matched!
                break;
            }
        }
    }

    Ok((total_rows, matched))
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::*;

    #[test]
    fn parses_gzipped_imdb_tsv_and_matches_only_requested_ids() {
        let tsv = "tconst\taverageRating\tnumVotes\n\
                   tt0111161\t9.3\t2900000\n\
                   tt1375666\t8.8\t2550000\n\
                   tt9999999\t5.1\t100\n";
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(tsv.as_bytes()).unwrap();
        let gz = enc.finish().unwrap();

        let targets: HashSet<String> = ["tt1375666".to_string()].into_iter().collect();
        let (rows, matched) = parse_ratings_tsv_gz(&gz, &targets).unwrap();
        assert_eq!(rows, 2); // fast-exited after matching tt1375666
        assert_eq!(matched.len(), 1);
        assert_eq!(matched.get("tt1375666"), Some(&(8.8, 2_550_000)));
        assert!(!matched.contains_key("tt0111161"));
    }

    #[tokio::test]
    async fn sync_ratings_follows_safe_redirect_and_blocks_metadata_ssrf() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/safe-start"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("Location", format!("{}/final.tsv", srv.uri())),
            )
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/final.tsv"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("ETag", "\"imdb-v1\"")
                    .set_body_string("tconst\taverageRating\tnumVotes\ntt0111161\t9.3\t2900000\n"),
            )
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/ssrf-redirect"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("Location", "http://169.254.169.254/latest/meta-data/"),
            )
            .mount(&srv)
            .await;

        let targets: HashSet<String> = ["tt0111161".to_string()].into_iter().collect();
        let client = ImdbRatingsClient::new(
            HttpClientFactory::new_default(),
            &format!("{}/safe-start", srv.uri()),
        )
        .unwrap();
        let ImdbRatingsSyncResult::Updated { etag, matched, .. } =
            client.sync_ratings(&targets, None).await.unwrap()
        else {
            panic!("expected Updated");
        };
        assert_eq!(etag.as_deref(), Some("\"imdb-v1\""));
        assert_eq!(matched.get("tt0111161"), Some(&(9.3, 2_900_000)));

        let ssrf_client = ImdbRatingsClient::new(
            HttpClientFactory::new_default(),
            &format!("{}/ssrf-redirect", srv.uri()),
        )
        .unwrap();
        assert!(
            ssrf_client.sync_ratings(&targets, None).await.is_err(),
            "redirect to cloud metadata endpoint must be blocked"
        );
    }

    #[test]
    fn rejects_gzip_bomb_and_overlong_lines() {
        let targets: HashSet<String> = ["tt0111161".to_string()].into_iter().collect();

        // 1. Repetitive newline-delimited gzip stream exceeding total decompressed cap
        let mut enc = GzEncoder::new(Vec::new(), Compression::best());
        for _ in 0..200 {
            enc.write_all(b"tt9999999\t5.0\t10\n").unwrap();
        }
        let bomb_gz = enc.finish().unwrap();
        let err = parse_ratings_tsv_gz_with_limit(&bomb_gz, &targets, 1024).unwrap_err();
        assert!(
            err.to_string().contains("exceeded maximum decompressed size"),
            "unexpected error: {err}"
        );

        // 2. Single line without newlines exceeding MAX_TSV_LINE_BYTES
        let mut enc_line = GzEncoder::new(Vec::new(), Compression::best());
        enc_line
            .write_all(&vec![b'A'; MAX_TSV_LINE_BYTES + 64])
            .unwrap();
        let overlong_gz = enc_line.finish().unwrap();
        let err = parse_ratings_tsv_gz(&overlong_gz, &targets).unwrap_err();
        assert!(
            err.to_string().contains("exceeded maximum allowed length"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn parse_ratings_reader_matches_mixed_case_target_ids_via_ascii_fast_path() {
        let tsv = b"tconst\taverageRating\tnumVotes\nTT0111161\t9.3\t2900000\ntt0068646\t9.2\t2000000\ntt9999999\t1.0\t5\n";
        let targets: HashSet<String> = ["tt0111161".to_string(), "tt0068646".to_string()]
            .into_iter()
            .collect();
        let (_, parsed) = parse_ratings_reader(&tsv[..], &targets, 4096).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed.get("tt0111161"), Some(&(9.3, 2_900_000)));
        assert_eq!(parsed.get("tt0068646"), Some(&(9.2, 2_000_000)));
    }
}
