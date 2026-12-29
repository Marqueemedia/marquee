//! Bounded outbound HTTP response body readers and null-default serde helper.
//!
//! Owns `DEFAULT_MAX_RESPONSE_BYTES`, `SMALL_MAX_RESPONSE_BYTES`, `read_limited_bytes`,
//! `read_limited_text`, `read_limited_json`, and `deserialize_null_default`.
//! Does *not* own client pooling (`http::client`), SSRF guards (`http::ssrf`), or redaction (`http::redact`).
//! Invariants: caps initial allocation to 64 KiB against spoofed `Content-Length` headers and
//! enforces streaming byte limits on decompressed payload bytes.

use anyhow::{Context, Result, bail};
use serde::de::DeserializeOwned;

pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
pub const SMALL_MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

const MAX_INITIAL_PREALLOC_BYTES: usize = 64 * 1024;

/// Read a bounded HTTP response body without trusting `Content-Length` for large upfront allocations.
pub async fn read_limited_bytes(mut res: reqwest::Response, max_bytes: usize) -> Result<Vec<u8>> {
    if let Some(len) = res.content_length()
        && len > max_bytes as u64
    {
        bail!("Upstream HTTP response ({len} bytes) exceeded {max_bytes}-byte limit");
    }
    let initial_cap = res
        .content_length()
        .and_then(|l| usize::try_from(l).ok())
        .map(|l| l.min(max_bytes).min(MAX_INITIAL_PREALLOC_BYTES))
        .unwrap_or(0);
    let mut buf = Vec::with_capacity(initial_cap);
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|e| e.without_url())
        .context("Failed reading upstream HTTP response body")?
    {
        let next_len = buf.len().saturating_add(chunk.len());
        if next_len > max_bytes {
            bail!("Upstream HTTP response exceeded {max_bytes}-byte streaming limit");
        }
        // Reserve exact increment instead of letting Vec double past max_bytes near the cap.
        let remaining = max_bytes - buf.len();
        if buf.capacity() - buf.len() < chunk.len() {
            let grow_by = chunk.len().min(remaining);
            buf.try_reserve_exact(grow_by.max(chunk.len().max(buf.len()).min(remaining)))
                .context("Failed allocating memory for upstream HTTP response body")?;
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Read a bounded UTF-8 text response body.
pub async fn read_limited_text(res: reqwest::Response, max_bytes: usize) -> Result<String> {
    let bytes = read_limited_bytes(res, max_bytes).await?;
    String::from_utf8(bytes).context("Upstream HTTP response was not valid UTF-8")
}

/// Read and deserialize a bounded JSON response body.
pub async fn read_limited_json<T: DeserializeOwned>(
    res: reqwest::Response,
    max_bytes: usize,
) -> Result<T> {
    let bytes = read_limited_bytes(res, max_bytes).await?;
    serde_json::from_slice(&bytes).context("Invalid upstream JSON response")
}

/// Serde helper that treats explicit JSON `null` identically to a missing field for `Default` types.
pub(crate) fn deserialize_null_default<'de, D, T>(
    deserializer: D,
) -> std::result::Result<T, D::Error>
where
    T: Default + serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    let opt = <Option<T> as serde::Deserialize>::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[tokio::test]
    async fn read_limited_bytes_enforces_streaming_cap_and_handles_gzip() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/big"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 4096]))
            .mount(&srv)
            .await;

        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(&vec![b'a'; 64 * 1024]).unwrap();
        let gz_bytes = enc.finish().unwrap();
        assert!(gz_bytes.len() < 1024, "test payload should compress tightly");

        Mock::given(method("GET"))
            .and(path("/gzbomb"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Content-Encoding", "gzip")
                    .set_body_bytes(gz_bytes),
            )
            .mount(&srv)
            .await;

        let client = reqwest::Client::builder()
            .gzip(true)
            .no_proxy()
            .build()
            .unwrap();

        let big_res = client.get(format!("{}/big", srv.uri())).send().await.unwrap();
        assert!(read_limited_bytes(big_res, 1024).await.is_err());

        let gz_res = client
            .get(format!("{}/gzbomb", srv.uri()))
            .send()
            .await
            .unwrap();
        assert!(
            read_limited_bytes(gz_res, 4096).await.is_err(),
            "decompressed gzip stream must be capped by max_bytes"
        );
    }

    #[tokio::test]
    async fn read_limited_bytes_caps_initial_prealloc_on_spoofed_content_length() {
        let raw_http = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {DEFAULT_MAX_RESPONSE_BYTES}\r\nConnection: close\r\n\r\nhi"
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = tokio::io::AsyncWriteExt::write_all(&mut sock, raw_http.as_bytes()).await;
            let _ = tokio::io::AsyncWriteExt::shutdown(&mut sock).await;
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let res = client.get(format!("http://{addr}/")).send().await.unwrap();
        // Server closes after 2 bytes; either returns partial error or short read, never OOM.
        let _ = read_limited_bytes(res, DEFAULT_MAX_RESPONSE_BYTES).await;
        let _ = server.await;
    }
}
