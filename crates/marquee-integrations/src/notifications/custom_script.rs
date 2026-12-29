//! Local executable Custom Script notification channel adapter (Sonarr/Radarr Connect parity).
//!
//! Owns [`CustomScriptChannel`] implementing [`NotificationChannel`] by executing an admin-configured
//! local executable directly via `tokio::process::Command::new` (never a shell) with `env_clear()`,
//! structured `MARQUEE_*` event vars, JSON on `stdin`, and Unix process-group isolation.
//! Does *not* own RBAC (`marquee-server`), DB persistence, or outbox scheduling (`marquee-core`).
//! Invariants: rejects symlinks, traversal, control chars, non-exec files, `data_dir` paths, and
//! enforces optional `MARQUEE_SCRIPTS_DIR` allowlist, bounded pipes, and 1–120s timeouts.

use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::resilience::ClassifiedHttpError;

use super::{
    ChannelPublicConfig, NotificationChannel, NotificationPayload, scrub_secrets_in_error_text,
};

pub const DEFAULT_SCRIPT_TIMEOUT_SECS: u64 = 30;
pub const MIN_SCRIPT_TIMEOUT_SECS: u64 = 1;
pub const MAX_SCRIPT_TIMEOUT_SECS: u64 = 120;
pub const MAX_SCRIPT_ARGS: usize = 32;
pub const MAX_SCRIPT_ARG_LEN: usize = 512;
const MAX_CAPTURE_BYTES: usize = 64 * 1024;
const MAX_ENV_VALUE_CHARS: usize = 4_096;

#[cfg(unix)]
const SAFE_PATH_ENV: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
#[cfg(not(unix))]
const SAFE_PATH_ENV: &str = "";

#[derive(Debug, Clone)]
pub struct CustomScriptChannel {
    public_config: ChannelPublicConfig,
    excluded_data_dir: Option<PathBuf>,
}

impl CustomScriptChannel {
    pub fn new(public_config: ChannelPublicConfig) -> Self {
        Self {
            public_config,
            excluded_data_dir: None,
        }
    }

    pub fn with_excluded_data_dir(mut self, data_dir: Option<PathBuf>) -> Self {
        self.excluded_data_dir = data_dir;
        self
    }
}

fn lexical_normalize_abs(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(s) => out.push(s),
        }
    }
    out
}

fn path_is_inside_dir(candidate: &Path, dir: &Path) -> bool {
    let dir_abs = if dir.is_absolute() {
        lexical_normalize_abs(dir)
    } else if let Ok(cwd) = std::env::current_dir() {
        lexical_normalize_abs(&cwd.join(dir))
    } else {
        return false;
    };
    let cand_norm = lexical_normalize_abs(candidate);
    if cand_norm == dir_abs || cand_norm.starts_with(&dir_abs) {
        return true;
    }
    if let (Ok(c_canon), Ok(d_canon)) = (
        std::fs::canonicalize(&cand_norm),
        std::fs::canonicalize(&dir_abs),
    ) && (c_canon == d_canon || c_canon.starts_with(&d_canon))
    {
        return true;
    }
    false
}

/// Validates a Custom Script executable path against traversal, symlink, permission,
/// `data_dir` confinement, and optional `MARQUEE_SCRIPTS_DIR` allowlist invariants.
pub fn validate_custom_script_path(
    raw: &str,
    excluded_data_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let allowed_dir = std::env::var_os("MARQUEE_SCRIPTS_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    validate_custom_script_path_with_allowlist(raw, excluded_data_dir, allowed_dir.as_deref())
}

/// Validates a Custom Script executable path using an explicit optional allowlist directory,
/// returning the canonicalized executable path.
pub fn validate_custom_script_path_with_allowlist(
    raw: &str,
    excluded_data_dir: Option<&Path>,
    allowed_scripts_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    let char_len = trimmed.chars().count();
    if char_len == 0 || char_len > 4096 {
        return Err("Script path must be between 1 and 4096 characters".to_string());
    }
    if trimmed.contains('\0') || trimmed.chars().any(char::is_control) {
        return Err("Script path must not contain NUL or control characters".to_string());
    }
    if trimmed.split(['/', '\\']).any(|seg| seg == "..")
        || Path::new(trimmed)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err("Script path must not contain '..' path traversal components".to_string());
    }

    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err("Script path must be an absolute path".to_string());
    }

    if let Some(data_dir) = excluded_data_dir
        && path_is_inside_dir(path, data_dir)
    {
        return Err("Script path must not reside inside Marquee's data directory".to_string());
    }

    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("Script path cannot be inspected: {e}"))?;
    if meta.file_type().is_symlink() {
        return Err("Script path must not be a symbolic link".to_string());
    }
    if !meta.file_type().is_file() {
        return Err("Script path must point to a regular file".to_string());
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if (meta.permissions().mode() & 0o111) == 0 {
            return Err("Script file must have executable permissions set (chmod +x)".to_string());
        }
    }

    let canonical = std::fs::canonicalize(path)
        .map_err(|e| format!("Script path cannot be canonicalized: {e}"))?;

    // Re-check canonicalized target against data_dir (catches symlinked parent directories).
    if let Some(data_dir) = excluded_data_dir
        && path_is_inside_dir(&canonical, data_dir)
    {
        return Err("Script path must not reside inside Marquee's data directory".to_string());
    }

    if let Some(allow_dir) = allowed_scripts_dir {
        if !allow_dir.is_absolute() {
            return Err("MARQUEE_SCRIPTS_DIR must be an absolute path".to_string());
        }
        let allow_canon = std::fs::canonicalize(allow_dir)
            .map_err(|e| format!("Configured scripts directory cannot be inspected: {e}"))?;
        if !canonical.starts_with(&allow_canon) {
            return Err(
                "Script path must reside inside the configured MARQUEE_SCRIPTS_DIR directory"
                    .to_string(),
            );
        }
    }

    Ok(canonical)
}

/// Validates optional Custom Script positional arguments.
pub fn validate_script_args(args: &[String]) -> Result<(), String> {
    if args.len() > MAX_SCRIPT_ARGS {
        return Err(format!(
            "Script arguments cannot exceed {MAX_SCRIPT_ARGS} entries"
        ));
    }
    for arg in args {
        if arg.contains('\0') || arg.chars().any(char::is_control) {
            return Err("Script arguments must not contain NUL or control characters".to_string());
        }
        if arg.chars().count() > MAX_SCRIPT_ARG_LEN {
            return Err(format!(
                "Each script argument must be at most {MAX_SCRIPT_ARG_LEN} characters"
            ));
        }
    }
    Ok(())
}

fn sanitize_env_value(raw: &str) -> String {
    raw.chars()
        .filter(|&c| c != '\0')
        .take(MAX_ENV_VALUE_CHARS)
        .collect()
}

fn detail_value_to_env(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| sanitize_env_value(trimmed))
        }
        Value::Bool(b) => Some(if *b { "true" } else { "false" }.to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Array(arr) => {
            let parts: Vec<String> = arr
                .iter()
                .filter_map(|item| match item {
                    Value::String(s) if !s.trim().is_empty() => Some(sanitize_env_value(s.trim())),
                    Value::Number(n) => Some(n.to_string()),
                    Value::Bool(b) => Some(b.to_string()),
                    _ => None,
                })
                .collect();
            (!parts.is_empty()).then(|| sanitize_env_value(&parts.join(",")))
        }
        Value::Object(_) => None,
    }
}

fn build_script_env(payload: &NotificationPayload) -> Vec<(&'static str, String)> {
    let mut vars = vec![
        ("MARQUEE_EVENT_TYPE", payload.event.as_str().to_string()),
        ("MARQUEE_TITLE", sanitize_env_value(&payload.title)),
        ("MARQUEE_MESSAGE", sanitize_env_value(&payload.message)),
        ("MARQUEE_TIMESTAMP", payload.timestamp.to_rfc3339()),
    ];

    if let Some(Value::Object(map)) = payload.details.as_ref() {
        const DETAIL_MAPPINGS: &[(&str, &[&str])] = &[
            ("MARQUEE_MEDIA_TYPE", &["media_type"]),
            ("MARQUEE_MEDIA_TITLE", &["media_title", "series_title", "movie_title"]),
            ("MARQUEE_MEDIA_YEAR", &["media_year", "year"]),
            ("MARQUEE_TMDB_ID", &["tmdb_id"]),
            ("MARQUEE_TVDB_ID", &["tvdb_id"]),
            ("MARQUEE_IMDB_ID", &["imdb_id"]),
            (
                "MARQUEE_FILE_PATH",
                &["file_path", "destination_path", "relative_path"],
            ),
            ("MARQUEE_RELEASE_TITLE", &["release_title", "source_title"]),
            ("MARQUEE_QUALITY", &["quality"]),
            ("MARQUEE_DOWNLOAD_ID", &["download_id"]),
            ("MARQUEE_DOWNLOAD_CLIENT", &["download_client"]),
            ("MARQUEE_SEASON_NUMBER", &["season_number"]),
            ("MARQUEE_EPISODE_NUMBERS", &["episode_numbers"]),
            ("MARQUEE_EPISODE_NUMBER", &["episode_number"]),
            ("MARQUEE_TRANSFER_METHOD", &["transfer_method"]),
            ("MARQUEE_MEDIA_ITEM_ID", &["media_item_id"]),
            ("MARQUEE_VERSION_TARGET_ID", &["version_target_id"]),
            ("MARQUEE_REQUEST_ID", &["request_id"]),
            ("MARQUEE_REQUESTED_BY", &["requested_by", "username"]),
        ];

        for &(env_key, json_keys) in DETAIL_MAPPINGS {
            for &jk in json_keys {
                if let Some(val) = map.get(jk).and_then(detail_value_to_env) {
                    vars.push((env_key, val));
                    break;
                }
            }
        }
    }

    vars
}

/// Reads all bytes from `reader`, retaining at most `MAX_CAPTURE_BYTES` while draining any
/// remainder so the child process never blocks on a full stdout/stderr pipe.
async fn read_bounded_stream<R: AsyncRead + Unpin>(mut reader: R) -> Vec<u8> {
    let mut captured = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                if captured.len() < MAX_CAPTURE_BYTES {
                    let take = (MAX_CAPTURE_BYTES - captured.len()).min(n);
                    captured.extend_from_slice(&chunk[..take]);
                }
            }
            Err(_) => break,
        }
    }
    captured
}

#[cfg(unix)]
struct ProcessGroupGuard {
    pgid: Option<rustix::process::Pid>,
}

#[cfg(unix)]
impl ProcessGroupGuard {
    fn new(child_pid: Option<u32>) -> Self {
        let pgid = child_pid
            .and_then(|id| i32::try_from(id).ok())
            .and_then(rustix::process::Pid::from_raw);
        Self { pgid }
    }

    fn kill_group(&self) {
        if let Some(pgid) = self.pgid {
            let _ = rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
        }
    }

    fn disarm(&mut self) {
        self.pgid = None;
    }
}

#[cfg(unix)]
impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        self.kill_group();
    }
}

fn is_permanent_spawn_error(err: &std::io::Error) -> bool {
    if matches!(
        err.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
    ) {
        return true;
    }
    // `ENOEXEC` (exec format error) is always permanent.
    #[cfg(unix)]
    if err.raw_os_error() == Some(8) {
        return true;
    }
    false
}

#[async_trait]
impl NotificationChannel for CustomScriptChannel {
    async fn send(&self, payload: &NotificationPayload) -> Result<()> {
        let raw_path = self
            .public_config
            .script_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::Error::new(ClassifiedHttpError::permanent(
                    "Custom script path is required",
                ))
            })?
            .to_string();

        let args = self.public_config.script_args.clone().unwrap_or_default();
        validate_script_args(&args)
            .map_err(|msg| anyhow::Error::new(ClassifiedHttpError::permanent(msg)))?;

        let excluded_data_dir = self.excluded_data_dir.clone();
        let script_path = tokio::task::spawn_blocking(move || {
            validate_custom_script_path(&raw_path, excluded_data_dir.as_deref())
        })
        .await
        .map_err(|e| anyhow::anyhow!("Failed validating custom script path: {e}"))?
        .map_err(|msg| anyhow::Error::new(ClassifiedHttpError::permanent(msg)))?;

        let timeout_secs = self
            .public_config
            .timeout_secs
            .unwrap_or(DEFAULT_SCRIPT_TIMEOUT_SECS)
            .clamp(MIN_SCRIPT_TIMEOUT_SECS, MAX_SCRIPT_TIMEOUT_SECS);

        let payload_json = serde_json::to_vec(payload)
            .map_err(|e| anyhow::anyhow!("Failed serializing notification payload: {e}"))?;

        let mut cmd = Command::new(&script_path);
        cmd.args(&args)
            .env_clear()
            .env("LANG", "C.UTF-8")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(parent) = script_path.parent().filter(|p| p.is_dir()) {
            cmd.current_dir(parent);
        } else {
            #[cfg(unix)]
            cmd.current_dir("/");
        }
        #[cfg(unix)]
        cmd.process_group(0);
        if !SAFE_PATH_ENV.is_empty() {
            cmd.env("PATH", SAFE_PATH_ENV);
        }
        for (k, v) in build_script_env(payload) {
            cmd.env(k, v);
        }

        let mut child = cmd.spawn().map_err(|e| {
            let msg = format!("Failed to spawn custom script: {e}");
            if is_permanent_spawn_error(&e) {
                anyhow::Error::new(ClassifiedHttpError::permanent(msg))
            } else {
                anyhow::anyhow!(msg)
            }
        })?;

        #[cfg(unix)]
        let mut pg_guard = ProcessGroupGuard::new(child.id());

        let stdin_pipe = child.stdin.take();
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let stdout_handle = tokio::spawn(async move {
            match stdout_pipe {
                Some(r) => read_bounded_stream(r).await,
                None => Vec::new(),
            }
        });
        let stderr_handle = tokio::spawn(async move {
            match stderr_pipe {
                Some(r) => read_bounded_stream(r).await,
                None => Vec::new(),
            }
        });
        let stdin_handle = tokio::spawn(async move {
            if let Some(mut stdin) = stdin_pipe {
                let _ = stdin.write_all(&payload_json).await;
                let _ = stdin.shutdown().await;
            }
        });

        let status_res = match tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait())
            .await
        {
            Ok(res) => res,
            Err(_) => {
                #[cfg(unix)]
                pg_guard.kill_group();
                let _ = child.kill().await;
                let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                stdin_handle.abort();
                stdout_handle.abort();
                stderr_handle.abort();
                #[cfg(unix)]
                pg_guard.disarm();
                return Err(anyhow::anyhow!(
                    "Custom script timed out after {timeout_secs}s"
                ));
            }
        };

        // Kill any surviving background descendants in the process group so pipes cannot hang forever.
        #[cfg(unix)]
        {
            pg_guard.kill_group();
            pg_guard.disarm();
        }
        stdin_handle.abort();

        let drain_timeout = Duration::from_secs(2);
        let stdout_bytes = tokio::time::timeout(drain_timeout, stdout_handle)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let stderr_bytes = tokio::time::timeout(drain_timeout, stderr_handle)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();

        let status =
            status_res.map_err(|e| anyhow::anyhow!("Failed waiting for custom script: {e}"))?;

        if !status.success() {
            let code_desc = status
                .code()
                .map(|c| format!("exit code {c}"))
                .unwrap_or_else(|| "terminated by signal".to_string());
            let raw_output = if !stderr_bytes.is_empty() {
                String::from_utf8_lossy(&stderr_bytes).trim().to_string()
            } else {
                String::from_utf8_lossy(&stdout_bytes).trim().to_string()
            };
            if raw_output.is_empty() {
                return Err(anyhow::anyhow!("Custom script failed ({code_desc})"));
            }
            let scrubbed =
                scrub_secrets_in_error_text(&raw_output.replace(['\r', '\n'], " "), &[]);
            let snippet: String = scrubbed.chars().take(240).collect();
            return Err(anyhow::anyhow!(
                "Custom script failed ({code_desc}): {snippet}"
            ));
        }

        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use serde_json::json;
    use tempfile::TempDir;

    use crate::notifications::NotificationEvent;

    use super::*;

    fn write_exec_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, body).unwrap();
        let mut perms = std::fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&p, perms).unwrap();
        p
    }

    #[tokio::test]
    async fn custom_script_receives_marquee_env_and_stdin_without_host_secrets() {
        let dir = TempDir::new().unwrap();
        let out_file = dir.path().join("captured.txt");
        let stdin_file = dir.path().join("stdin.json");

        let script = write_exec_script(
            dir.path(),
            "capture.sh",
            &format!(
                "#!/bin/sh\n\
                 cat > \"{}\"\n\
                 printf 'EVENT=%s\\nTITLE=%s\\nMEDIA=%s\\nFILE=%s\\nTMDB=%s\\nEPS=%s\\nARG1=%s\\nSECRET=%s\\nDB=%s\\n' \
                 \"$MARQUEE_EVENT_TYPE\" \"$MARQUEE_TITLE\" \"$MARQUEE_MEDIA_TITLE\" \"$MARQUEE_FILE_PATH\" \
                 \"$MARQUEE_TMDB_ID\" \"$MARQUEE_EPISODE_NUMBERS\" \"$1\" \"${{MARQUEE_SECRET_KEY:-UNSET}}\" \"${{DATABASE_URL:-UNSET}}\" > \"{}\"\n",
                stdin_file.display(),
                out_file.display()
            ),
        );

        let ch = CustomScriptChannel::new(ChannelPublicConfig {
            script_path: Some(script.to_string_lossy().to_string()),
            script_args: Some(vec!["--notify".to_string()]),
            timeout_secs: Some(10),
            ..Default::default()
        });

        let payload = NotificationPayload::new(
            NotificationEvent::Import,
            "Imported Dune",
            "Dune (2021) ready",
            Some(json!({
                "media_title": "Dune",
                "tmdb_id": 438631,
                "file_path": "/movies/Dune (2021)/Dune.mkv",
                "episode_numbers": [1, 2, 3],
            })),
        );
        ch.send(&payload).await.expect("script should succeed");

        let captured = std::fs::read_to_string(&out_file).unwrap();
        assert!(captured.contains("EVENT=import\n"), "got:\n{captured}");
        assert!(captured.contains("TITLE=Imported Dune\n"), "got:\n{captured}");
        assert!(captured.contains("MEDIA=Dune\n"), "got:\n{captured}");
        assert!(captured.contains("FILE=/movies/Dune (2021)/Dune.mkv\n"), "got:\n{captured}");
        assert!(captured.contains("TMDB=438631\n"), "got:\n{captured}");
        assert!(captured.contains("EPS=1,2,3\n"), "got:\n{captured}");
        assert!(captured.contains("ARG1=--notify\n"), "got:\n{captured}");
        assert!(captured.contains("SECRET=UNSET\n"), "host secrets leaked:\n{captured}");
        assert!(captured.contains("DB=UNSET\n"), "DATABASE_URL leaked:\n{captured}");

        let stdin_json: Value =
            serde_json::from_str(&std::fs::read_to_string(&stdin_file).unwrap()).unwrap();
        assert_eq!(stdin_json["event"], "import");
        assert_eq!(stdin_json["title"], "Imported Dune");
    }

    #[tokio::test]
    async fn custom_script_non_zero_exit_redacts_urls_and_secrets() {
        let dir = TempDir::new().unwrap();
        let script = write_exec_script(
            dir.path(),
            "fail.sh",
            "#!/bin/sh\necho 'failed calling https://user:supersecret@api.example.test/hook?apikey=abc123' >&2\nexit 2\n",
        );

        let ch = CustomScriptChannel::new(ChannelPublicConfig {
            script_path: Some(script.to_string_lossy().to_string()),
            ..Default::default()
        });
        let err = ch
            .send(&NotificationPayload::new(
                NotificationEvent::Test,
                "Test",
                "Body",
                None,
            ))
            .await
            .expect_err("non-zero exit must fail");
        let msg = err.to_string();
        assert!(msg.contains("exit code 2"), "got: {msg}");
        assert!(!msg.contains("supersecret"), "password leaked: {msg}");
        assert!(!msg.contains("abc123"), "apikey leaked: {msg}");
    }

    #[tokio::test]
    async fn custom_script_timeout_kills_sleeping_process() {
        let dir = TempDir::new().unwrap();
        let script = write_exec_script(dir.path(), "sleep.sh", "#!/bin/sh\nsleep 30\n");

        let ch = CustomScriptChannel::new(ChannelPublicConfig {
            script_path: Some(script.to_string_lossy().to_string()),
            timeout_secs: Some(1),
            ..Default::default()
        });
        let err = ch
            .send(&NotificationPayload::new(
                NotificationEvent::Test,
                "Test",
                "Body",
                None,
            ))
            .await
            .expect_err("sleeping script must time out");
        assert!(err.to_string().contains("timed out after 1s"), "got: {err}");
    }

    #[tokio::test]
    async fn custom_script_rejects_symlinks_relative_paths_non_exec_and_data_dir() {
        let dir = TempDir::new().unwrap();
        let real = write_exec_script(dir.path(), "real.sh", "#!/bin/sh\nexit 0\n");
        let link = dir.path().join("link.sh");
        symlink(&real, &link).unwrap();

        let non_exec = dir.path().join("noexec.sh");
        std::fs::write(&non_exec, "#!/bin/sh\nexit 0\n").unwrap();

        // Relative path rejected
        assert!(validate_custom_script_path("scripts/notify.sh", None).is_err());
        // Traversal rejected
        assert!(validate_custom_script_path("/usr/local/../bin/sh", None).is_err());
        // Symlink rejected
        assert!(validate_custom_script_path(&link.to_string_lossy(), None).is_err());
        // Non-executable rejected
        assert!(validate_custom_script_path(&non_exec.to_string_lossy(), None).is_err());
        // Inside data_dir rejected
        assert!(validate_custom_script_path(&real.to_string_lossy(), Some(dir.path())).is_err());
        // Valid executable outside data_dir accepted
        assert!(validate_custom_script_path(&real.to_string_lossy(), None).is_ok());

        // Allowlist accepts script inside allowed dir and rejects script outside it.
        let other_dir = TempDir::new().unwrap();
        assert!(
            validate_custom_script_path_with_allowlist(
                &real.to_string_lossy(),
                None,
                Some(dir.path())
            )
            .is_ok()
        );
        assert!(
            validate_custom_script_path_with_allowlist(
                &real.to_string_lossy(),
                None,
                Some(other_dir.path())
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn custom_script_timeout_kills_background_descendant_holding_stdout() {
        let dir = TempDir::new().unwrap();
        let script = write_exec_script(
            dir.path(),
            "descendant.sh",
            "#!/bin/sh\nsleep 30 &\nsleep 30\n",
        );
        let ch = CustomScriptChannel::new(ChannelPublicConfig {
            script_path: Some(script.to_string_lossy().to_string()),
            timeout_secs: Some(1),
            ..Default::default()
        });
        let started = std::time::Instant::now();
        let err = ch
            .send(&NotificationPayload::new(NotificationEvent::Test, "T", "M", None))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("timed out after 1s"), "got: {err}");
        assert!(
            started.elapsed() < Duration::from_secs(6),
            "timeout must not block waiting on descendant stdout pipe"
        );
    }
}
