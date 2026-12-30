//! Logging to stderr and a daily rolling file. Never stdout: it carries MCP on stdio.
use crate::config::Config;
use anyhow::{Context, Result};
use std::{
    io::{self, IsTerminal, Write},
    path::Path,
};
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

const KEPT_FILES: usize = 30;

/// Keep the returned guard alive for the life of the process.
pub fn init(config: &Config) -> Result<tracing_appender::non_blocking::WorkerGuard> {
    let filter = EnvFilter::try_new(filter_directives(&config.log_level))
        .context("LOG_LEVEL is not a valid level or filter")?;

    let mut files = vec![rolling_file(&config.log_dir.join("nexus-x.log"))?];
    for path in &config.log_files {
        match rolling_file(path) {
            Ok(file) => files.push(file),
            Err(error) => eprintln!("LOG_FILES entry ignored: {error:#}"),
        }
    }
    let (writer, guard) = tracing_appender::non_blocking(Tee(files));

    tracing_subscriber::registry()
        .with(filter)
        .with(
            fmt::layer()
                .with_writer(io::stderr)
                .with_ansi(io::stderr().is_terminal()),
        )
        .with(fmt::layer().json().with_writer(writer))
        .try_init()?;
    Ok(guard)
}

/// A bare level applies to this crate only: at `debug` or `trace`, the HTTP and WebSocket crates
/// would log request contents, session cookies included.
fn filter_directives(level: &str) -> String {
    match level.to_ascii_lowercase().as_str() {
        "silent" | "off" => "off".into(),
        "fatal" | "error" => "error".into(),
        level @ ("warn" | "info" | "debug" | "trace") => format!("warn,x_mcp={level}"),
        _ => level.into(),
    }
}

/// `dir/name.log` becomes `dir/name.YYYY-MM-DD.log`.
fn rolling_file(path: &Path) -> Result<RollingFileAppender> {
    let part =
        |part: Option<&std::ffi::OsStr>| part.unwrap_or_default().to_string_lossy().into_owned();
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)
        .with_context(|| format!("creating log directory {}", dir.display()))?;
    RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(part(path.file_stem()))
        .filename_suffix(part(path.extension()))
        .max_log_files(KEPT_FILES)
        .build(dir)
        .with_context(|| format!("opening log file {}", path.display()))
}

/// Writes to every file, so that one guard covers them all. A failing file does not stop the others.
struct Tee(Vec<RollingFileAppender>);

impl Write for Tee {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        for file in &mut self.0 {
            let _ = file.write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        for file in &mut self.0 {
            let _ = file.flush();
        }
        Ok(())
    }
}
