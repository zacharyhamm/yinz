//! Fail closed only when a peer or OpenSSH confirms a permanent failure.
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    sync::{
        atomic::{AtomicBool, Ordering},
        LazyLock,
    },
};

const MARKER: &str = "YINZ_REMOTE_ERROR ";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BootstrapCategory {
    SessionMissing,
    SessionExists,
    Permission,
    Compatibility,
    Configuration,
    AttachmentRejected,
    Unresponsive,
    /// The host has no UDP port for a QUIC relay, so the client attaches over SSH instead.
    RelayPort,
    Other,
}

#[derive(Debug)]
pub struct BootstrapError {
    pub category: BootstrapCategory,
    pub diagnostic: anyhow::Error,
}
impl fmt::Display for BootstrapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.diagnostic)
    }
}
impl std::error::Error for BootstrapError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.diagnostic.source()
    }
}

/// Kept on stderr so successful bootstrap stdout remains a single endpoint JSON.
pub fn report_bootstrap_error(error: &anyhow::Error) {
    let category = error
        .downcast_ref::<BootstrapError>()
        .map(|error| error.category)
        .unwrap_or(BootstrapCategory::Other);
    // Serializing this enum cannot fail.
    if let Ok(category) = serde_json::to_string(&category) {
        eprintln!("{MARKER}{category}");
    }
    eprintln!("Error: {error:#}");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    Retryable,
    Permanent,
    Cancelled,
}

/// A failed connection attempt, classified for the recovery policy.
#[derive(Debug)]
pub struct ConnectionFailure {
    pub kind: FailureKind,
    pub diagnostic: String,
}

impl ConnectionFailure {
    pub fn classify(error: anyhow::Error, cancelled: &AtomicBool) -> Self {
        Self::classify_ref(&error, cancelled)
    }

    pub fn classify_ref(error: &anyhow::Error, cancelled: &AtomicBool) -> Self {
        // Display the full chain, but match SSH diagnostics on the cause. Caller context
        // can legitimately name a session "host key verification failed".
        let diagnostic = format!("{error:#}");
        let kind = if cancelled.load(Ordering::Acquire) {
            FailureKind::Cancelled
        } else {
            match error.downcast_ref::<BootstrapError>().map(|e| e.category) {
                Some(BootstrapCategory::Unresponsive | BootstrapCategory::RelayPort) => {
                    FailureKind::Retryable
                },
                None | Some(BootstrapCategory::Other) => {
                    if permanent_diagnostic(&error.root_cause().to_string()) {
                        FailureKind::Permanent
                    } else {
                        FailureKind::Retryable
                    }
                },
                Some(_) => FailureKind::Permanent,
            }
        };
        Self { kind, diagnostic }
    }
}

/// The category a line of a remote bootstrap's stderr, or of a diagnostic quoting it, reports.
fn line_category(line: &str) -> Option<BootstrapCategory> {
    line.split_once(MARKER)
        .and_then(|(_, category)| serde_json::from_str(category.trim()).ok())
}

/// The first category a remote bootstrap reported on stderr, with the `Error: ` line that
/// [`report_bootstrap_error`] printed after it. Earlier lines, such as a login script's
/// output, are not the remote's diagnosis.
pub(crate) fn reported_error(stderr: &str) -> Option<(BootstrapCategory, &str)> {
    let mut lines = stderr.lines().map(str::trim);
    let category = lines.by_ref().find_map(line_category)?;
    lines
        .find_map(|line| line.strip_prefix("Error: "))
        .map(|error| (category, error))
}

/// Match OpenSSH's failure line or changed-key banner. Forwarding traces can quote
/// either phrase in the path of a session socket.
pub fn host_key_diagnostic(stderr: &str) -> bool {
    stderr.lines().any(host_key_line)
}

fn host_key_line(line: &str) -> bool {
    // LogVerbose prepends file:function():line and can include the executable and process ID.
    static LOG_LOCATION: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"^[A-Za-z0-9_.-]+\.c:[A-Za-z0-9_]+\(\):[0-9]+(?: \((?:bin=.+?, )?pid=[0-9]+\))?: ",
        )
        .expect("valid OpenSSH log location pattern")
    });
    let line = line.trim();
    let line = LOG_LOCATION
        .find(line)
        .map_or(line, |prefix| &line[prefix.end()..]);
    line.trim_end_matches('.')
        .eq_ignore_ascii_case("Host key verification failed")
        || line
            .trim_matches('@')
            .trim()
            .eq_ignore_ascii_case("WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!")
}

/// Whether a diagnostic reports a failure that retrying cannot fix, such as authentication,
/// a host key, a missing yinz or session, or an incompatible peer.
pub fn permanent_diagnostic(diagnostic: &str) -> bool {
    diagnostic.lines().any(permanent_line)
}

fn permanent_line(line: &str) -> bool {
    let line = line.trim();
    if line.starts_with("debug1:") || line.starts_with("debug2:") || line.starts_with("debug3:") {
        return false;
    }
    if host_key_line(line)
        || line_category(line).is_some_and(|category| {
            !matches!(
                category,
                BootstrapCategory::Unresponsive
                    | BootstrapCategory::RelayPort
                    | BootstrapCategory::Other
            )
        })
    {
        return true;
    }
    let line = line.to_ascii_lowercase();
    // Compatible older peers do not emit the category marker. Match their specific
    // bootstrap diagnostics rather than treating arbitrary missing files as permanent.
    if line.contains("permission denied probing remote session ")
        || line
            .split_once("remote session ")
            .and_then(|(_, rest)| {
                rest.split_once(" does not exist; use --create to create or resurrect it")
            })
            .is_some_and(|(name, _)| {
                (name.starts_with('"') && name.ends_with('"'))
                    || (name.starts_with("sessionname(\"") && name.ends_with("\")"))
            })
    {
        return true;
    }
    [
        "yinz compatibility mismatch",
        "permission denied (",
        "too many authentication failures",
        "administratively prohibited",
        "yinz: command not found",
        "command not found: yinz",
        "yinz: permission denied",
        "connect failed: permission denied",
        "yinz: not found",
        "yinz: error while loading shared libraries",
        "yinz: cannot execute",
        "yinz: exec format error",
    ]
    .iter()
    .any(|message| line.contains(message))
}

#[cfg(test)]
#[path = "unit/remote_failure.rs"]
mod tests;

/// The one-line hint a host-key failure gains; other failures keep their text unchanged.
pub fn with_host_key_hint(error: anyhow::Error, host: &str) -> anyhow::Error {
    if error.is::<BootstrapError>() || !host_key_diagnostic(&error.root_cause().to_string()) {
        return error;
    }
    BootstrapError {
        category: BootstrapCategory::Permission,
        diagnostic: anyhow::anyhow!(
            "{error:#}\nVerify {host}'s host key by connecting once with `ssh {host}` in a terminal, then retry."
        ),
    }
    .into()
}
