//! Yinz logging utility functions.

use std::{
    fs,
    io::{self, prelude::*},
    path::{Path, PathBuf},
    time::Instant,
};

use log::LevelFilter;

use log4rs::append::rolling_file::{
    policy::compound::{
        roll::fixed_window::FixedWindowRoller, trigger::size::SizeTrigger, CompoundPolicy,
    },
    RollingFileAppender,
};
use log4rs::config::{Appender, Config, Logger, Root};
use log4rs::encode::pattern::PatternEncoder;

use crate::paths::RuntimePaths;
use crate::shared::set_permissions;

const LOG_MAX_BYTES: u64 = 1024 * 1024 * 16; // 16 MiB per log

/// Send this process's log to `paths`' log file, rolling it at 16 MiB.
pub fn configure_logger(paths: &RuntimePaths) {
    atomic_create_dir(paths.tmp_dir()).unwrap();
    atomic_create_dir(paths.log_dir()).unwrap();
    atomic_create_file(paths.log_file()).unwrap();

    let trigger = SizeTrigger::new(LOG_MAX_BYTES);
    let roller = FixedWindowRoller::builder()
        .build(paths.log_dir().join("yinz.log.old.{}").to_str().unwrap(), 1)
        .unwrap();

    // {n} means platform dependent newline
    // module is padded to exactly 25 bytes and thread is padded to be between 10 and 15 bytes.
    let file_pattern = "{highlight({level:<6})} |{module:<25.25}| {date(%Y-%m-%d %H:%M:%S.%3f)} [pid={pid}] [{thread:<10.15}] {file}:{line}: {message} {n}";

    // default yinz appender, should be used across most of the codebase.
    let log_file = RollingFileAppender::builder()
        .encoder(Box::new(PatternEncoder::new(file_pattern)))
        .build(
            paths.log_file(),
            Box::new(CompoundPolicy::new(Box::new(trigger), Box::new(roller))),
        )
        .unwrap();

    let config = Config::builder()
        .appender(Appender::builder().build("logFile", Box::new(log_file)))
        // reduce the verbosity of isahc, otherwise it logs on every failed web request
        .logger(
            Logger::builder()
                .appender("logFile")
                .build("isahc", LevelFilter::Error),
        )
        .build(Root::builder().appender("logFile").build(LevelFilter::Info))
        .unwrap();

    let _ = log4rs::init_config(config).unwrap();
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

pub fn atomic_create_file(file_name: &Path) -> io::Result<()> {
    let _ = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(file_name)?;
    set_permissions(file_name, 0o600)
}

pub fn atomic_create_dir(dir_name: &Path) -> io::Result<()> {
    crate::shared::ensure_secure_dir(dir_name).map_err(io::Error::other)
}

/// Append raw pane bytes to `<log_dir>/yinz-<terminal_id>.log`, for `--debug`.
pub fn debug_to_file(log_dir: &Path, message: &[u8], terminal_id: i32) -> io::Result<()> {
    let mut path = PathBuf::new();
    path.push(log_dir);
    path.push(format!("yinz-{}.log", terminal_id));

    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&path)?;
    set_permissions(&path, 0o600)?;
    file.write_all(message)
}
