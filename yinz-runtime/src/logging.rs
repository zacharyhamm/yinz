//! Yinz logging utility functions.

use std::{
    fs,
    io::{self, prelude::*},
    path::Path,
    time::Instant,
};

use log::LevelFilter;

use log4rs::append::rolling_file::{
    policy::compound::{
        roll::{fixed_window::FixedWindowRoller, Roll},
        trigger::size::SizeTrigger,
        CompoundPolicy,
    },
    RollingFileAppender,
};
use log4rs::config::{Appender, Config, Logger, Root};
use log4rs::encode::pattern::PatternEncoder;

use crate::{errors::prelude::*, paths::RuntimePaths};

const LOG_MAX_BYTES: u64 = 1024 * 1024 * 16; // 16 MiB per log

/// Send this process's log to `paths`' log file, rolling it at 16 MiB.
pub fn configure_logger(paths: &RuntimePaths) -> Result<()> {
    configure_logger_at(paths, paths.log_file())
}

/// Use a separate file for a process that must own its rotation.
pub fn configure_logger_at(paths: &RuntimePaths, path: &Path) -> Result<()> {
    anyhow::ensure!(
        path.parent() == Some(paths.log_dir()),
        "invalid log directory"
    );
    for directory in [paths.tmp_dir(), paths.log_dir()] {
        atomic_create_dir(directory)
            .with_context(|| format!("prepare log directory {}", directory.display()))?;
    }
    let log_file = rotating_log(path)?;

    let config = Config::builder()
        .appender(Appender::builder().build("logFile", Box::new(log_file)))
        // reduce the verbosity of isahc, otherwise it logs on every failed web request
        .logger(
            Logger::builder()
                .appender("logFile")
                .build("isahc", LevelFilter::Error),
        )
        .build(Root::builder().appender("logFile").build(LevelFilter::Info))
        .context("build logging configuration")?;

    log4rs::init_config(config).context("install process logger")?;
    Ok(())
}

#[derive(Debug)]
struct PrivateLogRoller(FixedWindowRoller);

impl Roll for PrivateLogRoller {
    fn roll(&self, file: &Path) -> Result<()> {
        self.0.roll(file).context("archive full log")?;
        // Otherwise the next append creates the file with the process umask.
        atomic_create_file(file).with_context(|| format!("reopen private log {}", file.display()))
    }
}

fn rotating_log(path: &Path) -> Result<RollingFileAppender> {
    atomic_create_file(path).with_context(|| format!("prepare log file {}", path.display()))?;

    let trigger = SizeTrigger::new(LOG_MAX_BYTES);
    let archive = path.with_added_extension("old.{}");
    let pattern = archive
        .to_str()
        .context("log rotation needs a UTF-8 path")?;
    let roller = FixedWindowRoller::builder()
        .build(pattern, 1)
        .context("configure log rotation")?;

    // {n} means platform dependent newline
    // module is padded to exactly 25 bytes and thread is padded to be between 10 and 15 bytes.
    let file_pattern = "{highlight({level:<6})} |{module:<25.25}| {date(%Y-%m-%d %H:%M:%S.%3f)} [pid={pid}] [{thread:<10.15}] {file}:{line}: {message} {n}";

    // default yinz appender, should be used across most of the codebase.
    RollingFileAppender::builder()
        .encoder(Box::new(PatternEncoder::new(file_pattern)))
        .build(
            path,
            Box::new(CompoundPolicy::new(
                Box::new(trigger),
                Box::new(PrivateLogRoller(roller)),
            )),
        )
        .with_context(|| format!("open rotating log {}", path.display()))
}

/// Record potentially blocking startup work without logging its inputs or result.
/// An end event means the call returned, including when it returned an error.
pub fn startup_stage<T>(stage: &'static str, operation: impl FnOnce() -> T) -> T {
    log::info!("startup trace: stage={stage} event=begin");
    let started = Instant::now();
    let result = operation();
    log::info!(
        "startup trace: stage={stage} event=end elapsed_us={}",
        started.elapsed().as_micros()
    );
    result
}

fn open_log_file(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Restrict new files at creation. Do not follow links or wait on a FIFO.
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("log destination is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o7777 != 0o600 {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(file)
}

pub fn atomic_create_file(file_name: &Path) -> io::Result<()> {
    open_log_file(file_name).map(drop)
}

pub fn atomic_create_dir(dir_name: &Path) -> io::Result<()> {
    crate::shared::ensure_secure_dir(dir_name).map_err(io::Error::other)
}

/// Append raw pane bytes to `<log_dir>/yinz-<terminal_id>.log`, for `--debug`.
pub fn debug_to_file(log_dir: &Path, message: &[u8], terminal_id: i32) -> io::Result<()> {
    let path = log_dir.join(format!("yinz-{terminal_id}.log"));
    open_log_file(&path)?.write_all(message)
}

#[cfg(all(unix, test))]
#[path = "unit/logging.rs"]
mod tests;
