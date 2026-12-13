//! Kiln Server: a headless, self-hosted home for Kiln projects and threads.
//! Agents run here and keep running while the clients that follow them come
//! and go. See docs/server.md.

#[cfg(unix)]
mod api;
#[cfg(unix)]
mod auth;
#[cfg(unix)]
mod cli;
#[cfg(unix)]
mod commands;
#[cfg(unix)]
mod config;
#[cfg(unix)]
mod doctor;
#[cfg(unix)]
mod host;
#[cfg(unix)]
mod http;
#[cfg(unix)]
mod network;
#[cfg(unix)]
mod pairing;
#[cfg(unix)]
mod secrets;
#[cfg(unix)]
mod service;
#[cfg(unix)]
mod sys;
#[cfg(unix)]
mod tailscale;
#[cfg(unix)]
mod tls;
#[cfg(unix)]
mod update;
#[cfg(unix)]
mod visualize;

#[cfg(not(unix))]
fn main() {
    eprintln!("kiln-server runs on Linux and other Unix systems.");
    std::process::exit(1);
}

#[cfg(unix)]
fn main() {
    // Agents start this program again as their tool server, with a secrets
    // folder when they may ask for secrets.
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.first().map(|a| a.as_os_str()) == Some(std::ffi::OsStr::new(kiln_agent::visualization::SERVER_ARG)) {
        let secrets = match args.get(1) {
            Some(flag) if flag == kiln_agent::visualization::SECRETS_ARG => args.get(2).map(std::path::PathBuf::from),
            _ => None,
        };
        let served = kiln_agent::visualization::serve_with(std::io::stdin().lock(), std::io::stdout().lock(), secrets.as_deref());
        if let Err(error) = served {
            eprintln!("kiln-server: tool server: {error}");
        }
        return;
    }
    Logger::install();
    match cli::run(std::env::args().skip(1).collect()) {
        Ok(()) => {}
        Err(error) => {
            eprintln!("kiln-server: {error}");
            std::process::exit(1);
        }
    }
}

/// Writes log lines to standard error, where systemd's journal collects them.
/// `KILN_SERVER_LOG=debug` shows more.
#[cfg(unix)]
struct Logger(log::LevelFilter);

#[cfg(unix)]
impl Logger {
    fn install() {
        let level = std::env::var("KILN_SERVER_LOG").ok().and_then(|l| l.parse().ok()).unwrap_or(log::LevelFilter::Info);
        if log::set_boxed_logger(Box::new(Logger(level))).is_ok() {
            log::set_max_level(level);
        }
    }
}

#[cfg(unix)]
impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= self.0 && (metadata.target().starts_with("kiln") || metadata.level() <= log::Level::Warn)
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!("{} {}", record.level(), record.args());
        }
    }

    fn flush(&self) {}
}
