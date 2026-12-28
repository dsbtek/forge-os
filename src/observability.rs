use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use anyhow::{bail, Context, Result};
use reqwest::Url;
use tracing_subscriber::{
    fmt::{self, MakeWriter},
    layer::SubscriberExt,
    util::SubscriberInitExt,
    EnvFilter, Layer,
};

use crate::storage::{create_private_file, data_home_directory, ensure_private_directory};

const DEFAULT_MAX_LOG_FILE_BYTES: u64 = 5 * 1024 * 1024;
const DEFAULT_MAX_LOG_ARCHIVES: usize = 3;
const MAX_ERROR_CHAIN_CHARS: usize = 512;

static TRACING_INIT: OnceLock<()> = OnceLock::new();
static DEBUG_PAYLOADS: OnceLock<bool> = OnceLock::new();

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TracingMode {
    /// One-shot CLI invocation: default stderr filter is `warn` so normal CLI output stays clean.
    Cli,
    /// Long-running service (`service serve` or `ui`): default stderr filter is `info`.
    Daemon,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LogFormat {
    Compact,
    Pretty,
    Json,
}

impl LogFormat {
    fn from_env() -> Self {
        match env::var("FORGEOS_LOG_FORMAT")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "pretty" => Self::Pretty,
            "json" => Self::Json,
            _ => Self::Compact,
        }
    }
}

/// Initialize global structured tracing once per process.
///
/// - Stderr layer: controlled by `RUST_LOG` and `FORGEOS_LOG_FORMAT` (`compact` | `pretty` | `json`).
/// - Private rotating JSONL file layer: controlled by `FORGEOS_LOG_FILE` (`on` | `off` | absolute path)
///   and `FORGEOS_FILE_LOG` (default `forgeos_agent_cli=debug,warn`).
pub fn init_tracing(mode: TracingMode) {
    TRACING_INIT.get_or_init(|| {
        let default_stderr = match mode {
            TracingMode::Daemon => "forgeos_agent_cli=info,warn",
            TracingMode::Cli => "forgeos_agent_cli=warn",
        };
        let stderr_filter = EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| EnvFilter::new(default_stderr));

        let stderr_layer = match LogFormat::from_env() {
            LogFormat::Pretty => fmt::layer()
                .pretty()
                .with_writer(io::stderr)
                .with_target(true)
                .with_filter(stderr_filter)
                .boxed(),
            LogFormat::Json => fmt::layer()
                .json()
                .with_current_span(true)
                .with_span_list(true)
                .with_writer(io::stderr)
                .with_filter(stderr_filter)
                .boxed(),
            LogFormat::Compact => fmt::layer()
                .compact()
                .with_writer(io::stderr)
                .with_target(true)
                .with_filter(stderr_filter)
                .boxed(),
        };

        let file_layer = match resolve_log_file_path() {
            Ok(Some(path)) => match PrivateRotatingLogWriter::open(
                path.clone(),
                DEFAULT_MAX_LOG_FILE_BYTES,
                DEFAULT_MAX_LOG_ARCHIVES,
            ) {
                Ok(writer) => {
                    let file_filter = env::var("FORGEOS_FILE_LOG")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                        .and_then(|s| EnvFilter::try_new(s).ok())
                        .unwrap_or_else(|| EnvFilter::new("forgeos_agent_cli=debug,warn"));
                    Some(
                        fmt::layer()
                            .json()
                            .with_current_span(true)
                            .with_span_list(true)
                            .with_ansi(false)
                            .with_writer(writer)
                            .with_filter(file_filter)
                            .boxed(),
                    )
                }
                Err(err) => {
                    eprintln!(
                        "Warning: could not initialize ForgeOS log file at {}: {err:#}",
                        path.display()
                    );
                    None
                }
            },
            Ok(None) => None,
            Err(err) => {
                eprintln!("Warning: could not resolve ForgeOS log file path: {err:#}");
                None
            }
        };

        let _ = tracing_subscriber::registry()
            .with(stderr_layer)
            .with(file_layer)
            .try_init();
    });
}

fn resolve_log_file_path() -> Result<Option<PathBuf>> {
    match env::var("FORGEOS_LOG_FILE") {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("on")
                || trimmed.eq_ignore_ascii_case("true")
                || trimmed == "1"
            {
                return Ok(Some(default_log_file_path()?));
            }
            if trimmed.eq_ignore_ascii_case("off")
                || trimmed.eq_ignore_ascii_case("false")
                || trimmed.eq_ignore_ascii_case("none")
                || trimmed == "0"
            {
                return Ok(None);
            }
            let path = PathBuf::from(trimmed);
            if !path.is_absolute() {
                bail!("FORGEOS_LOG_FILE must be 'on', 'off', or an absolute file path");
            }
            Ok(Some(path))
        }
        Err(env::VarError::NotPresent) => Ok(Some(default_log_file_path()?)),
        Err(err) => Err(err).context("FORGEOS_LOG_FILE is not valid Unicode"),
    }
}

pub fn default_log_file_path() -> Result<PathBuf> {
    Ok(data_home_directory()?
        .join("forgeos")
        .join("logs")
        .join("forgeos.jsonl"))
}

/// Returns `true` only when the local-only `FORGEOS_TRACE_DEBUG_PAYLOADS=1|true` flag is set.
/// By default this is `false`, ensuring prompts, raw tool arguments, and transcripts are never logged.
pub fn debug_payloads_enabled() -> bool {
    *DEBUG_PAYLOADS.get_or_init(|| {
        env::var("FORGEOS_TRACE_DEBUG_PAYLOADS")
            .ok()
            .is_some_and(|v| {
                let t = v.trim();
                t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("yes")
            })
    })
}

/// Format a URL for structured logs without embedded credentials, query strings, or fragments.
pub fn redact_url_for_log(url: &Url) -> String {
    let scheme = url.scheme();
    let host = url.host_str().unwrap_or("<unknown>");
    let path = url.path();
    match url.port() {
        Some(port) => format!("{scheme}://{host}:{port}{path}"),
        None => format!("{scheme}://{host}{path}"),
    }
}

/// Format an `anyhow::Error` with its full cause chain (`{err:#}`), bounded for log safety.
pub fn format_error_chain(err: &anyhow::Error) -> String {
    truncate_for_debug(&format!("{err:#}"), MAX_ERROR_CHAIN_CHARS)
}

/// Truncate a string to at most `max_chars` Unicode scalar values, collapsing newlines.
pub fn truncate_for_debug(raw: &str, max_chars: usize) -> String {
    let collapsed: String = raw
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    let trimmed = collapsed.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let prefix: String = trimmed.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{prefix}...")
}

struct RotatingFileState {
    path: PathBuf,
    file: File,
    current_size: u64,
    max_bytes: u64,
    max_archives: usize,
}

impl RotatingFileState {
    fn open(path: PathBuf, max_bytes: u64, max_archives: usize) -> Result<Self> {
        let dir = path
            .parent()
            .context("Observability log path has no parent directory")?;
        ensure_private_directory(dir, "observability log")?;

        let (file, current_size) = open_or_create_private_log(&path)?;
        Ok(Self {
            path,
            file,
            current_size,
            max_bytes: max_bytes.max(1024),
            max_archives,
        })
    }

    fn rotate(&mut self) -> io::Result<()> {
        let _ = self.file.flush();
        if self.max_archives > 0 {
            for idx in (1..=self.max_archives).rev() {
                let dst = archive_path(&self.path, idx);
                let src = if idx == 1 {
                    self.path.clone()
                } else {
                    archive_path(&self.path, idx - 1)
                };
                if src.exists() {
                    let _ = fs::rename(&src, &dst);
                }
            }
        } else if self.path.exists() {
            let _ = fs::remove_file(&self.path);
        }
        self.file = create_private_file(&self.path)?;
        self.current_size = 0;
        Ok(())
    }

    fn write_bytes(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.current_size > 0
            && self.current_size.saturating_add(buf.len() as u64) > self.max_bytes
        {
            self.rotate()?;
        }
        let written = self.file.write(buf)?;
        self.current_size = self.current_size.saturating_add(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn archive_path(base: &Path, index: usize) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(format!(".{index}"));
    PathBuf::from(os)
}

fn open_or_create_private_log(path: &Path) -> Result<(File, u64)> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                bail!("Observability log path must be a regular file, not a symlink or directory");
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o077 != 0 {
                    bail!("Observability log file has permissions broader than 0600");
                }
            }
            let file = OpenOptions::new()
                .append(true)
                .open(path)
                .with_context(|| format!("Could not open observability log {}", path.display()))?;
            Ok((file, meta.len()))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let file = create_private_file(path)
                .with_context(|| format!("Could not create observability log {}", path.display()))?;
            Ok((file, 0))
        }
        Err(err) => {
            Err(err).with_context(|| format!("Could not inspect observability log {}", path.display()))
        }
    }
}

#[derive(Clone)]
pub struct PrivateRotatingLogWriter {
    state: Arc<Mutex<RotatingFileState>>,
}

impl PrivateRotatingLogWriter {
    pub fn open(path: PathBuf, max_bytes: u64, max_archives: usize) -> Result<Self> {
        let state = RotatingFileState::open(path, max_bytes, max_archives)?;
        Ok(Self {
            state: Arc::new(Mutex::new(state)),
        })
    }
}

pub struct RotatingLogGuard {
    state: Arc<Mutex<RotatingFileState>>,
}

impl Write for RotatingLogGuard {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.write_bytes(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.flush()
    }
}

impl<'a> MakeWriter<'a> for PrivateRotatingLogWriter {
    type Writer = RotatingLogGuard;

    fn make_writer(&'a self) -> Self::Writer {
        RotatingLogGuard {
            state: Arc::clone(&self.state),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::Write,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use anyhow::anyhow;
    use reqwest::Url;
    use tracing_subscriber::fmt::MakeWriter;

    use super::{
        archive_path, format_error_chain, redact_url_for_log, truncate_for_debug,
        PrivateRotatingLogWriter,
    };

    fn test_log_path() -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "forgeos-obs-test-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        root.join("forgeos").join("logs").join("forgeos.jsonl")
    }

    #[test]
    fn redacts_url_credentials_query_and_fragment() {
        let url = Url::parse("https://user:secret@models.example:8443/v1/chat?api_key=abc#frag")
            .unwrap();
        assert_eq!(
            redact_url_for_log(&url),
            "https://models.example:8443/v1/chat"
        );
    }

    #[test]
    fn formats_nested_error_chains_and_truncates() {
        let err = anyhow!("root cause").context("middle layer").context("top");
        let chain = format_error_chain(&err);
        assert!(chain.contains("top"));
        assert!(chain.contains("middle layer"));
        assert!(chain.contains("root cause"));

        let long = "a".repeat(200);
        let truncated = truncate_for_debug(&long, 20);
        assert_eq!(truncated.chars().count(), 20);
        assert!(truncated.ends_with("..."));
    }

    #[test]
    fn creates_private_log_and_rotates_on_size_limit() {
        let path = test_log_path();
        let writer = PrivateRotatingLogWriter::open(path.clone(), 1024, 2).unwrap();

        let line = format!("{{\"msg\":\"{}\"}}\n", "x".repeat(600));
        {
            let mut w = writer.make_writer();
            w.write_all(line.as_bytes()).unwrap();
            w.write_all(line.as_bytes()).unwrap();
            w.write_all(line.as_bytes()).unwrap();
            w.flush().unwrap();
        }

        assert!(path.exists());
        assert!(archive_path(&path, 1).exists());
        assert!(archive_path(&path, 2).exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_meta = fs::metadata(&path).unwrap();
            assert_eq!(file_meta.permissions().mode() & 0o077, 0);
            let dir_meta = fs::metadata(path.parent().unwrap()).unwrap();
            assert_eq!(dir_meta.permissions().mode() & 0o077, 0);
        }

        fs::remove_dir_all(path.parent().unwrap().parent().unwrap().parent().unwrap()).unwrap();
    }
}
