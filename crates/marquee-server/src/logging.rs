//! Tracing subscriber initialization, daily log rotation, and live log-level reloading.
//!
//! Owns stdout and non-blocking rolling file appenders (`$CONFIG_DIR/logs/marquee.YYYY-MM-DD.log`),
//! `LOG_FORMAT=json` toggling, panic hook installation, and `apply_log_level` runtime reloads.
//! Invariants: every emitted log line passes through `marquee_core::redact_secrets_in_text`
//! before writing, and `RUST_LOG` overrides persisted General Settings `log_level`.

use std::io::{self, Write};
use std::path::Path;
use std::sync::OnceLock;

use anyhow::{Context, Result};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Registry, fmt, reload};

/// Maximum number of rotated daily log files retained in `$CONFIG_DIR/logs/`.
const MAX_ROTATED_LOG_FILES: usize = 14;
const MAX_REDACT_LINE_BYTES: usize = 64 * 1024;

/// `io::Write` adapter that buffers up to line boundaries (or drop/flush) and passes every
/// emitted log line through `marquee_core::redact_secrets_in_text` before forwarding to `inner`.
struct RedactingWriter<W: Write> {
    inner: W,
    buf: Vec<u8>,
}

impl<W: Write> RedactingWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            buf: Vec::with_capacity(256),
        }
    }

    fn flush_slice(inner: &mut W, slice: &[u8]) -> io::Result<()> {
        if slice.is_empty() {
            return Ok(());
        }
        let text = String::from_utf8_lossy(slice);
        let redacted = marquee_core::redact_secrets_in_text(&text);
        inner.write_all(redacted.as_bytes())
    }

    fn drain_complete_lines(&mut self) -> io::Result<()> {
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let end = pos + 1;
            Self::flush_slice(&mut self.inner, &self.buf[..end])?;
            self.buf.drain(..end);
        }
        if self.buf.len() >= MAX_REDACT_LINE_BYTES {
            // Walk back up to 3 bytes so a multi-byte UTF-8 codepoint is never split across flushes.
            let mut cut = self.buf.len();
            let min_cut = cut.saturating_sub(3);
            while cut > min_cut && (self.buf[cut - 1] & 0b1100_0000) == 0b1000_0000 {
                cut -= 1;
            }
            if cut > min_cut && (self.buf[cut - 1] & 0b1100_0000) == 0b1100_0000 {
                let lead = self.buf[cut - 1];
                let expected_len = if lead & 0b1111_1000 == 0b1111_0000 {
                    4
                } else if lead & 0b1111_0000 == 0b1110_0000 {
                    3
                } else {
                    2
                };
                if self.buf.len() - (cut - 1) < expected_len {
                    cut -= 1;
                } else {
                    cut = self.buf.len();
                }
            } else {
                cut = self.buf.len();
            }
            if cut > 0 {
                Self::flush_slice(&mut self.inner, &self.buf[..cut])?;
                self.buf.drain(..cut);
            }
        }
        Ok(())
    }

    fn flush_remaining(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() {
            Self::flush_slice(&mut self.inner, &self.buf)?;
            self.buf.clear();
        }
        Ok(())
    }
}

impl<W: Write> Write for RedactingWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        self.drain_complete_lines()?;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_remaining()?;
        self.inner.flush()
    }
}

impl<W: Write> Drop for RedactingWriter<W> {
    fn drop(&mut self) {
        let _ = self.flush_remaining();
    }
}

/// `MakeWriter` wrapper applying `RedactingWriter` to every per-event writer produced by `inner`.
#[derive(Clone)]
struct RedactingMakeWriter<M> {
    inner: M,
}

impl<M> RedactingMakeWriter<M> {
    fn new(inner: M) -> Self {
        Self { inner }
    }
}

impl<'a, M> fmt::MakeWriter<'a> for RedactingMakeWriter<M>
where
    M: fmt::MakeWriter<'a>,
{
    type Writer = RedactingWriter<M::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        RedactingWriter::new(self.inner.make_writer())
    }

    fn make_writer_for(&'a self, meta: &tracing::Metadata<'_>) -> Self::Writer {
        RedactingWriter::new(self.inner.make_writer_for(meta))
    }
}

type FilterReloadHandle = reload::Handle<EnvFilter, Registry>;

static RELOAD_HANDLE: OnceLock<FilterReloadHandle> = OnceLock::new();

/// Guard that keeps the non-blocking file log writer alive and flushes buffered
/// records to disk when dropped during graceful shutdown.
pub struct LoggingGuard {
    _file_guard: WorkerGuard,
}

/// Normalizes a user-configured log level string into a safe `EnvFilter` directive.
pub fn build_env_filter(level: &str) -> EnvFilter {
    let normalized = match level.trim().to_ascii_lowercase().as_str() {
        "trace" => "trace",
        "debug" => "debug",
        "warn" | "warning" => "warn",
        "error" => "error",
        _ => "info",
    };

    // Keep noisy HTTP/TLS/SQL drivers clamped at least as quiet as the requested level.
    let directive = match normalized {
        "trace" => "trace".to_string(),
        "error" => {
            "error,hyper=error,h2=error,rustls=error,sqlx::query=error,tower_http=error".to_string()
        }
        "warn" => {
            "warn,hyper=warn,h2=warn,rustls=warn,sqlx::query=warn,tower_http=warn".to_string()
        }
        _ => {
            format!("{normalized},hyper=warn,h2=warn,rustls=warn,sqlx::query=warn,tower_http=info")
        }
    };

    EnvFilter::try_new(&directive).unwrap_or_else(|_| EnvFilter::new("info"))
}

/// Returns true if `LOG_FORMAT=json` is configured in the environment.
pub fn use_json_log_format() -> bool {
    std::env::var("LOG_FORMAT")
        .ok()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("json"))
}

/// Returns true if `RUST_LOG` is explicitly set in the environment and should take precedence
/// over the persisted General Settings `log_level`.
pub fn is_rust_log_overridden() -> bool {
    std::env::var_os("RUST_LOG").is_some()
}

/// Initializes dual stdout + daily-rotating file logging into `log_dir`
/// (`marquee.YYYY-MM-DD.log`, max 14 files, ANSI stripped for disk files).
/// Set `LOG_FORMAT=json` to emit structured JSON log lines instead of plain text.
pub fn init_file_logging(log_dir: &Path, default_level: &str) -> Result<LoggingGuard> {
    std::fs::create_dir_all(log_dir)
        .with_context(|| format!("Failed to create log directory {}", log_dir.display()))?;

    let file_appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("marquee")
        .filename_suffix("log")
        .max_log_files(MAX_ROTATED_LOG_FILES)
        .build(log_dir)
        .with_context(|| {
            format!(
                "Failed to initialize rolling log appender in {}",
                log_dir.display()
            )
        })?;

    let (non_blocking_file, file_guard) = tracing_appender::non_blocking(file_appender);

    let initial_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| build_env_filter(default_level));
    let (filter_layer, reload_handle) = reload::Layer::new(initial_filter);

    let stdout_writer = RedactingMakeWriter::new(io::stdout);
    let file_writer = RedactingMakeWriter::new(non_blocking_file);

    if use_json_log_format() {
        let stdout_layer = fmt::layer()
            .json()
            .with_ansi(false)
            .with_target(true)
            .with_writer(stdout_writer);
        let file_layer = fmt::layer()
            .json()
            .with_ansi(false)
            .with_target(true)
            .with_file(true)
            .with_line_number(true)
            .with_writer(file_writer);

        tracing_subscriber::registry()
            .with(filter_layer)
            .with(stdout_layer)
            .with(file_layer)
            .try_init()
            .context("Failed to install global tracing subscriber")?;
    } else {
        // Disable ANSI on stdout as well so shared `FormattedFields` on spans (e.g. `http_request`)
        // never leak raw ANSI escape sequences into `marquee.log`.
        let stdout_layer = fmt::layer()
            .with_ansi(false)
            .with_target(true)
            .with_writer(stdout_writer);
        let file_layer = fmt::layer()
            .with_ansi(false)
            .with_target(true)
            .with_file(true)
            .with_line_number(true)
            .with_writer(file_writer);

        tracing_subscriber::registry()
            .with(filter_layer)
            .with(stdout_layer)
            .with(file_layer)
            .try_init()
            .context("Failed to install global tracing subscriber")?;
    }

    let _ = RELOAD_HANDLE.set(reload_handle);
    install_panic_hook();

    Ok(LoggingGuard {
        _file_guard: file_guard,
    })
}

/// Updates the active tracing filter live (e.g. after loading or saving General Settings).
/// Returns `true` if a reload handle was registered and updated successfully.
pub fn apply_log_level(level: &str) -> bool {
    let Some(handle) = RELOAD_HANDLE.get() else {
        return false;
    };
    let filter = build_env_filter(level);
    match handle.reload(filter) {
        Ok(()) => {
            tracing::info!(log_level = %level.trim().to_ascii_lowercase(), "updated active log level");
            true
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to reload tracing filter");
            false
        }
    }
}

fn format_redacted_panic(location: &str, payload: &str) -> (String, String) {
    (
        marquee_core::redact_secrets_in_text(location),
        marquee_core::redact_secrets_in_text(payload),
    )
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let raw_location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let raw_payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_string()
        };
        let (safe_location, safe_payload) = format_redacted_panic(&raw_location, &raw_payload);
        tracing::error!(location = %safe_location, panic = %safe_payload, "unhandled panic");
        let _ = writeln!(
            io::stderr(),
            "marquee panic at {safe_location}: {safe_payload}"
        );
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing::Subscriber;
    use tracing_subscriber::layer::SubscriberExt;

    #[test]
    fn build_env_filter_normalizes_levels_and_falls_back_to_info() {
        assert!(build_env_filter("debug").to_string().contains("tower_http=info"));
        assert_eq!(build_env_filter("TRACE").to_string(), "trace");
        let warn_filter = build_env_filter("warn").to_string();
        assert!(warn_filter.contains("tower_http=warn"), "warn filter: {warn_filter}");
        assert!(!warn_filter.contains("tower_http=info"), "warn filter: {warn_filter}");
        let err_filter = build_env_filter("error").to_string();
        assert!(err_filter.contains("tower_http=error"), "error filter: {err_filter}");
        assert!(err_filter.contains("hyper=error"), "error filter: {err_filter}");
        assert!(!err_filter.contains("=warn"), "error filter: {err_filter}");
        assert!(build_env_filter("invalid-level-xyz").to_string().contains("info"));
    }

    #[test]
    fn rolling_file_appender_writes_plain_log_discoverable_in_log_dir() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let appender = RollingFileAppender::builder()
            .rotation(Rotation::DAILY)
            .filename_prefix("marquee")
            .filename_suffix("log")
            .max_log_files(MAX_ROTATED_LOG_FILES)
            .build(tmp.path())
            .expect("rolling appender");

        let (writer, guard) = tracing_appender::non_blocking(appender);
        let subscriber = tracing_subscriber::registry()
            .with(build_env_filter("info"))
            .with(
                fmt::layer()
                    .with_ansi(false)
                    .with_target(true)
                    .with_writer(writer),
            );

        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("marquee file logging boot check");
            tracing::error!(code = 500, "simulated error for log file verification");
        });
        drop(guard);

        let entries: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        assert_eq!(entries.len(), 1);
        let name = entries[0].file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("marquee.") && name.ends_with(".log"));

        let content = std::fs::read_to_string(&entries[0]).unwrap();
        assert!(content.contains("marquee file logging boot check"));
        assert!(content.contains("simulated error for log file verification"));
        assert!(
            !content.contains("\x1b["),
            "disk log files must not contain ANSI escape codes"
        );
    }

    #[test]
    fn redacting_make_writer_scrubs_secrets_before_writing_to_disk() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let appender = RollingFileAppender::builder()
            .rotation(Rotation::DAILY)
            .filename_prefix("marquee")
            .filename_suffix("log")
            .max_log_files(MAX_ROTATED_LOG_FILES)
            .build(tmp.path())
            .expect("rolling appender");

        let (writer, guard) = tracing_appender::non_blocking(appender);
        let subscriber = tracing_subscriber::registry()
            .with(build_env_filter("info"))
            .with(
                fmt::layer()
                    .with_ansi(false)
                    .with_target(true)
                    .with_writer(RedactingMakeWriter::new(writer)),
            );

        tracing::subscriber::with_default(subscriber, || {
            tracing::error!(
                detail = "failed postgres://admin:supersecret@db:5432/marquee X-Gotify-Key: gotify_xyz apikey=rawkey123",
                "upstream failure"
            );
        });
        drop(guard);

        let log_file = std::fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .next()
            .unwrap();
        let content = std::fs::read_to_string(&log_file).unwrap();
        assert!(!content.contains("supersecret"), "leaked db pass: {content}");
        assert!(!content.contains("gotify_xyz"), "leaked gotify key: {content}");
        assert!(!content.contains("rawkey123"), "leaked apikey: {content}");
        assert!(content.contains("REDACTED"), "expected REDACTED marker: {content}");
    }

    #[test]
    fn format_redacted_panic_scrubs_credentials_from_panic_payload() {
        let (loc, msg) = format_redacted_panic(
            "src/db.rs:42:9",
            "connect failed for postgresql://user:hunter2@db.local/marquee Bearer tok_999",
        );
        assert_eq!(loc, "src/db.rs:42:9");
        assert!(!msg.contains("hunter2"));
        assert!(!msg.contains("tok_999"));
        assert!(msg.contains("postgresql://db.local/marquee"));
        assert!(msg.contains("Bearer REDACTED"));
    }

    #[test]
    fn redacting_writer_preserves_utf8_boundary_across_64kib_flush() {
        let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        struct SharedBuf(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for SharedBuf {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut writer = RedactingWriter::new(SharedBuf(out.clone()));
        let mut payload = vec![b'a'; MAX_REDACT_LINE_BYTES - 1];
        let euro = "€".as_bytes(); // 3-byte UTF-8 sequence split at 64 KiB boundary
        payload.extend_from_slice(&euro[..2]);
        writer.write_all(&payload).unwrap();
        writer.write_all(&euro[2..]).unwrap();
        writer.flush().unwrap();
        let text = String::from_utf8(out.lock().unwrap().clone()).expect("must stay valid UTF-8");
        assert!(text.ends_with('€'));
    }

    // Ensure our Registry type satisfies Subscriber at compile time.
    fn _assert_subscriber<S: Subscriber>() {}
    #[test]
    fn registry_is_subscriber() {
        _assert_subscriber::<Registry>();
    }
}
