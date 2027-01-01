//! Names and paths in the local session socket directory.
use crate::consts::YINZ_SOCK_MAX_LENGTH;
use std::{io, path::Path};

/// Persistent claims are kept separate from discoverable session sockets.
pub const SESSION_OWNERSHIP_DIR: &str = ".session-locks";
/// Remote bootstraps that may create a session serialize on a per-name file here.
pub const SESSION_CREATION_LOCK_DIR: &str = ".session-creation-locks";
/// The sockets on which the graphical apps in panes wait for a window.
pub const APP_SOCKET_DIR: &str = ".apps";

/// The name prefix of the pty broker's socket, `pty-broker-v<N>.sock`.
///
/// The broker listens in the session socket directory but is not a session. It
/// carries panes across server restarts, so a sweep that probed it as a session
/// would list it as unresponsive and invite `kill-session` on it.
pub const PTY_BROKER_SOCKET_PREFIX: &str = "pty-broker-v";

/// The pty broker's socket name for a protocol version.
pub fn pty_broker_socket_name(protocol_version: impl std::fmt::Display) -> String {
    format!("{PTY_BROKER_SOCKET_PREFIX}{protocol_version}.sock")
}

/// Whether a file name in the session socket directory belongs to a session.
pub fn is_session_socket_name(name: &str) -> bool {
    !(name.starts_with(PTY_BROKER_SOCKET_PREFIX) && name.ends_with(".sock"))
}

/// Refuse a session name that no session can start with.
pub fn validate_session_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err(
            "Session name cannot be empty. Please provide a specific session name.".to_string(),
        );
    }
    if name == "."
        || name == ".."
        || name == SESSION_OWNERSHIP_DIR
        || name == SESSION_CREATION_LOCK_DIR
        || name == APP_SOCKET_DIR
    {
        return Err(format!("Invalid session name: \"{}\".", name));
    }
    if name.contains('/') {
        return Err("Session name cannot contain '/'.".to_string());
    }
    if name.contains('\0') {
        return Err("Session name cannot contain a NUL byte.".to_string());
    }
    if !is_session_socket_name(name) {
        return Err(format!(
            "\"{name}\" is the pty broker's socket, not a session. It keeps panes alive \
             across server restarts; do not kill or delete it."
        ));
    }
    Ok(())
}

/// Check a pathname before binding, probing or connecting. Reserve space
/// for a trailing NUL and for any temporary suffix needed by the caller.
pub fn validate_socket_path(path: &Path, margin: usize) -> io::Result<()> {
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.is_empty() || bytes.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a socket path must be nonempty and contain no NUL bytes",
        ));
    }
    if bytes.len().saturating_add(margin) >= YINZ_SOCK_MAX_LENGTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "socket path is too long ({} bytes, {} reserved, {} byte limit): {}",
                bytes.len(),
                margin,
                YINZ_SOCK_MAX_LENGTH - 1,
                path.display()
            ),
        ));
    }
    Ok(())
}
