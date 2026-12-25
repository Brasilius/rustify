use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use anyhow::Result;
use chrono::Local;
use log::{LevelFilter, Log, Metadata, Record};

use crate::config::AppConfig;

/// Rotate log file once it exceeds 5 MiB so 24/7 long-duration runs never exhaust disk space.
const DEFAULT_MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

static ACTIVE_LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

struct RotatingFileLogger {
    path: PathBuf,
    max_bytes: u64,
    max_level: LevelFilter,
    file: Mutex<Option<File>>,
}

impl RotatingFileLogger {
    fn open(path: PathBuf, max_bytes: u64, max_level: LevelFilter) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Self {
            path,
            max_bytes,
            max_level,
            file: Mutex::new(Some(file)),
        })
    }

    fn write_line(&self, line: &str) {
        let mut guard = self.file.lock().unwrap_or_else(|e| e.into_inner());
        let needs_rotate = guard
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .is_some_and(|m| m.len() >= self.max_bytes);

        if needs_rotate {
            // Drop current handle before renaming.
            *guard = None;
            let backup = rotated_path(&self.path);
            let _ = fs::remove_file(&backup);
            let _ = fs::rename(&self.path, &backup);
            if let Ok(fresh) = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&self.path)
            {
                *guard = Some(fresh);
            }
        }

        if let Some(file) = guard.as_mut() {
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
        }
    }
}

impl Log for RotatingFileLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        if metadata.level() > self.max_level {
            return false;
        }
        let target = metadata.target();
        // Capture rustify and librespot diagnostics; keep noisy HTTP/TLS internals at Warn+.
        if target.starts_with("rustify") || target.starts_with("librespot") {
            true
        } else {
            metadata.level() <= log::Level::Warn
        }
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let ts = Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        let line = format!(
            "[{} {:<5} {}] {}\n",
            ts,
            record.level(),
            record.target(),
            record.args()
        );
        self.write_line(&line);
    }

    fn flush(&self) {
        let mut guard = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(file) = guard.as_mut() {
            let _ = file.flush();
        }
    }
}

fn rotated_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".1");
    PathBuf::from(os)
}

fn parse_level_filter() -> LevelFilter {
    match std::env::var("RUSTIFY_LOG")
        .unwrap_or_default()
        .trim()
        .to_lowercase()
        .as_str()
    {
        "trace" => LevelFilter::Trace,
        "debug" => LevelFilter::Debug,
        "warn" | "warning" => LevelFilter::Warn,
        "error" => LevelFilter::Error,
        "off" => LevelFilter::Off,
        _ => LevelFilter::Info,
    }
}

/// Initializes the global rotating file logger without writing anything to stdout/stderr.
/// Returns the resolved log file path if initialization succeeded.
pub fn init(cli_log_path: Option<&Path>) -> Option<PathBuf> {
    let path = cli_log_path
        .map(Path::to_path_buf)
        .or_else(|| {
            std::env::var("RUSTIFY_LOG_FILE")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| AppConfig::log_path().ok())?;

    let level = parse_level_filter();
    let logger = RotatingFileLogger::open(path.clone(), DEFAULT_MAX_LOG_BYTES, level).ok()?;
    let leaked: &'static RotatingFileLogger = Box::leak(Box::new(logger));
    if log::set_logger(leaked).is_ok() {
        log::set_max_level(level);
        let _ = ACTIVE_LOG_PATH.set(path.clone());
        log::info!(
            "=== rustify v{} started (pid={}, log={}) ===",
            env!("CARGO_PKG_VERSION"),
            std::process::id(),
            path.display()
        );
        Some(path)
    } else {
        None
    }
}

/// Appends a fatal panic report directly to the active log file (safe to call from a panic hook).
pub fn log_panic(payload: &str, location: &str, backtrace: &str) {
    let ts = Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    let entry = format!(
        "[{ts} PANIC rustify::panic] {payload}\n  location: {location}\n  backtrace:\n{backtrace}\n"
    );
    if let Some(path) = ACTIVE_LOG_PATH.get()
        && let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path)
    {
        let _ = file.write_all(entry.as_bytes());
        let _ = file.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotating_file_logger_writes_and_rotates_on_size_limit() {
        let dir = std::env::temp_dir().join(format!(
            "rustify_log_test_{}_{}",
            std::process::id(),
            rand::random::<u32>()
        ));
        let log_path = dir.join("rustify.log");
        let logger = RotatingFileLogger::open(log_path.clone(), 128, LevelFilter::Debug)
            .expect("open logger");

        for i in 0..20 {
            logger.write_line(&format!("[test] line {i:03} padding-payload-0123456789\n"));
        }

        assert!(log_path.is_file(), "active log file should exist");
        let backup = rotated_path(&log_path);
        assert!(backup.is_file(), "rotated .1 backup file should exist");

        let active_content = fs::read_to_string(&log_path).unwrap();
        let backup_content = fs::read_to_string(&backup).unwrap();
        assert!(active_content.contains("line 019"));
        assert!(!backup_content.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
