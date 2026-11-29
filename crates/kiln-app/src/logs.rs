//! Debug logs, written only to a file on this computer and never sent
//! anywhere. Warnings and errors also go to stderr, and development builds
//! echo every line there.

use log::{Level, LevelFilter, Log, Metadata, Record};
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

/// Size at which the log is moved aside and started afresh.
const MAX_BYTES: u64 = 8 * 1024 * 1024;

static LOGGER: OnceLock<Logger> = OnceLock::new();

/// Route `log` records to Kiln's log file. Call once, before the first window.
pub fn init(dir: PathBuf, enabled: bool) {
    let logger = LOGGER.get_or_init(|| Logger::new(dir));
    if log::set_logger(logger).is_ok() {
        // Counts as a change, so an enabled log opens with its header line.
        logger.enabled.store(!enabled, Ordering::Relaxed);
        set_enabled(enabled);
    }
}

/// Start or stop writing the log file.
pub fn set_enabled(enabled: bool) {
    let Some(logger) = LOGGER.get() else {
        return;
    };
    let was = logger.enabled.swap(enabled, Ordering::Relaxed);
    log::set_max_level(if enabled || cfg!(debug_assertions) {
        LevelFilter::Debug
    } else {
        LevelFilter::Warn
    });
    if was == enabled {
        return;
    }
    if enabled {
        log::info!("debug logs on, kiln {}", env!("CARGO_PKG_VERSION"));
    } else {
        *logger.lock() = None;
    }
}

/// The folder the log is written to.
pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join("logs")
}

struct Logger {
    path: PathBuf,
    enabled: AtomicBool,
    file: Mutex<Option<Open>>,
}

struct Open {
    file: File,
    bytes: u64,
}

impl Logger {
    fn new(dir: PathBuf) -> Self {
        Self { path: dir.join("kiln.log"), enabled: AtomicBool::new(false), file: Mutex::new(None) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Open>> {
        self.file.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn write_line(&self, line: &str) -> io::Result<()> {
        let mut file = self.lock();
        if file.as_ref().is_some_and(|open| open.bytes >= MAX_BYTES) {
            *file = None;
            // Keep logging to the same file if it cannot be moved.
            let _ = std::fs::rename(&self.path, self.path.with_extension("old.log"));
        }
        let open = match &mut *file {
            Some(open) => open,
            None => file.insert(open(&self.path)?),
        };
        // One write per line keeps lines whole if Kiln crashes mid-log.
        open.file.write_all(line.as_bytes())?;
        open.bytes += line.len() as u64;
        Ok(())
    }
}

fn open(path: &Path) -> io::Result<Open> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    let bytes = file.metadata()?.len();
    Ok(Open { file, bytes })
}

/// Kiln's own crates log in detail; libraries only from `Info`.
fn wanted(metadata: &Metadata) -> bool {
    let detail = metadata.target().starts_with("kiln");
    metadata.level() <= if detail { Level::Debug } else { Level::Info }
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        wanted(metadata)
            && (self.enabled.load(Ordering::Relaxed)
                || cfg!(debug_assertions)
                || metadata.level() <= Level::Warn)
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!(
            "{} {:5} {}: {}\n",
            chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.3f"),
            record.level(),
            record.target(),
            record.args(),
        );
        if cfg!(debug_assertions) || record.level() <= Level::Warn {
            eprint!("{line}");
        }
        if self.enabled.load(Ordering::Relaxed) {
            if let Err(error) = self.write_line(&line) {
                eprintln!("kiln: cannot write {}: {error}", self.path.display());
            }
        }
    }

    fn flush(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kiln-test-{}-logs-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn appends_whole_lines_with_private_permissions() {
        let dir = temp("append");
        let logger = Logger::new(dir.clone());
        logger.write_line("one\n").unwrap();
        logger.write_line("two\n").unwrap();
        let path = dir.join("kiln.log");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\ntwo\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_full_log_is_moved_aside() {
        let dir = temp("rotate");
        let logger = Logger::new(dir.clone());
        logger.write_line("old\n").unwrap();
        logger.lock().as_mut().unwrap().bytes = MAX_BYTES;
        logger.write_line("new\n").unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("kiln.old.log")).unwrap(), "old\n");
        assert_eq!(std::fs::read_to_string(dir.join("kiln.log")).unwrap(), "new\n");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn libraries_log_less_than_kiln() {
        let at = |target, level| wanted(&Metadata::builder().target(target).level(level).build());
        assert!(at("kiln_agent::process", Level::Debug));
        assert!(at("gpui", Level::Info));
        assert!(!at("gpui", Level::Debug));
    }
}
