use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;
use reqwest::header::{ETAG, IF_NONE_MATCH};
use url::Url;

use crate::http::HttpClientFactory;
use crate::resilience::HttpResilience;

pub const DEFAULT_IMDB_RATINGS_URL: &str = "https://datasets.imdbws.com/title.ratings.tsv.gz";
const MAX_DATASET_BYTES: usize = 64 * 1024 * 1024; // 64 MiB safety cap (~8 MiB typical)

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
    http: reqwest::Client,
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
        crate::http::reject_cloud_metadata_url(url_str)?;
        let http = factory.build(false, None)?;
        Ok(Self {
            http,
            dataset_url: url_str.to_string(),
            resilience: None,
        })
    }

    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = Some(resilience);
        self
    }

    /// Downloads `title.ratings.tsv.gz` (with optional `If-None-Match` ETag) and extracts only
    /// ratings matching `target_imdb_ids` (normalized lowercase `tt...`).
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

        let etag_hdr = cached_etag
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let make_req = || {
            let mut req = self
                .http
                .get(&self.dataset_url)
                .timeout(Duration::from_secs(120));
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
                .context("IMDb ratings dataset request failed")?
        };
        if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
            return Ok(ImdbRatingsSyncResult::NotModified);
        }
        if !resp.status().is_success() {
            bail!(
                "IMDb ratings dataset returned HTTP {}",
                resp.status().as_u16()
            );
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

/// Decompresses gzipped (or plain TSV fallback) IMDb `title.ratings.tsv` and extracts rows matching `targets`.
pub fn parse_ratings_tsv_gz(
    bytes: &[u8],
    targets: &HashSet<String>,
) -> Result<(usize, ImdbRatingsMap)> {
    let is_gzip = bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b;
    if is_gzip {
        let decoder = GzDecoder::new(bytes);
        parse_ratings_reader(BufReader::new(decoder), targets)
    } else {
        parse_ratings_reader(BufReader::new(bytes), targets)
    }
}

fn parse_ratings_reader<R: BufRead>(
    mut reader: R,
    targets: &HashSet<String>,
) -> Result<(usize, ImdbRatingsMap)> {
    let mut matched = HashMap::with_capacity(targets.len().min(4096));
    let mut line = String::new();
    let mut total_rows = 0usize;
    let mut is_header = true;

    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .context("Failed reading IMDb ratings TSV stream")?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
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
        let key = tconst.trim().to_ascii_lowercase();
        if !targets.contains(&key) {
            continue;
        }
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
            if matched.len() == targets.len() {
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
}
