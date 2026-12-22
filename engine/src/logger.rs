//! Log lines in the same shape the engine always printed:
//! `2026-01-31 09:00:00,123 WARNING arivien.engine: ALERT raised: ...`

use std::io::Write;

use log::{Level, LevelFilter, Metadata, Record};

struct Logger {
    level: LevelFilter,
}

fn level_name(l: Level) -> &'static str {
    match l {
        Level::Error => "ERROR",
        Level::Warn => "WARNING",
        Level::Info => "INFO",
        Level::Debug | Level::Trace => "DEBUG",
    }
}

/// `arivien::engine` -> `arivien.engine`; the binary logs as `arivien`.
fn logger_name(target: &str) -> String {
    if target == "arivien_engine" {
        return "arivien".into();
    }
    target.replace("::", ".")
}

fn ours(target: &str) -> bool {
    target == "arivien" || target.starts_with("arivien::") || target.starts_with("arivien_")
}

impl log::Log for Logger {
    fn enabled(&self, m: &Metadata) -> bool {
        if ours(m.target()) {
            m.level() <= self.level
        } else {
            // Libraries only speak up for real problems.
            m.level() <= Level::Warn && m.level() <= self.level
        }
    }

    fn log(&self, r: &Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let now = chrono::Local::now();
        let line = format!(
            "{},{:03} {:<7} {}: {}\n",
            now.format("%Y-%m-%d %H:%M:%S"),
            now.timestamp_subsec_millis(),
            level_name(r.level()),
            logger_name(r.target()),
            r.args()
        );
        let _ = std::io::stderr().lock().write_all(line.as_bytes());
    }

    fn flush(&self) {}
}

/// Parse a level name the way Python's logging did (DEBUG, INFO, WARNING...).
pub fn parse_level(name: &str) -> Option<LevelFilter> {
    match name.trim().to_ascii_uppercase().as_str() {
        "DEBUG" | "NOTSET" => Some(LevelFilter::Debug),
        "INFO" => Some(LevelFilter::Info),
        "WARNING" | "WARN" => Some(LevelFilter::Warn),
        "ERROR" | "CRITICAL" | "FATAL" => Some(LevelFilter::Error),
        _ => name.trim().parse::<u32>().ok().map(|n| match n {
            0..=10 => LevelFilter::Debug,
            11..=20 => LevelFilter::Info,
            21..=30 => LevelFilter::Warn,
            _ => LevelFilter::Error,
        }),
    }
}

pub fn init(level: LevelFilter) {
    let _ = log::set_boxed_logger(Box::new(Logger { level }));
    log::set_max_level(level);
}
