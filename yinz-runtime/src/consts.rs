//! Yinz program-wide constants.

use lazy_static::lazy_static;

pub const YINZ_CONFIG_FILE_ENV: &str = "YINZ_CONFIG_FILE";
pub const YINZ_CONFIG_DIR_ENV: &str = "YINZ_CONFIG_DIR";
pub const YINZ_LAYOUT_DIR_ENV: &str = "YINZ_LAYOUT_DIR";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_SCROLL_BUFFER_SIZE: usize = 10_000;

pub const SYSTEM_DEFAULT_CONFIG_DIR: &str = "/etc/yinz";
pub const SYSTEM_DEFAULT_DATA_DIR_PREFIX: &str = system_default_data_dir();

/// The client/server wire contract. Local session sockets live under `cv<version>` in
/// [`crate::paths::RuntimePaths::socket_dir`], so bumping this splits the socket directory: builds on either side of the
/// bump can no longer list, attach to, or warp panes into each other's sessions.
///
/// Bump it only for changes an older peer cannot skip: framing, removed or renumbered protobuf
/// tags, or a changed meaning for an existing message. Gate additive messages on a capability
/// the peer advertises instead, as `CliAssets::supports_session_requests` does.
/// Release names are diagnostic information, not compatibility requirements: releasing a new
/// build must not change this number unless its wire contract actually changes.
pub const CLIENT_SERVER_CONTRACT_VERSION: usize = 1;

/// Version of the SSH bootstrap: the `remote-session`, `remote-sessions` and `remote-relay` command
/// lines and their JSON replies. It is separate from the client/server contract, which stays put across
/// additive IPC changes and so cannot tell a remote whose bootstrap predates these flags from a
/// current one.
///
/// Bump it whenever either side would misread the other's bootstrap: a new required flag, a
/// changed reply, or changed startup semantics.
///
/// `remote-relay` was added at version 3 without a bump, because nothing that existed changed. So a
/// remote at version 3 may lack it, and then answers `unrecognized subcommand`.
/// `bootstrap_failure` in `yinz-client/src/remote_sessions.rs` takes that answer as proof that the
/// remote has no bootstrap version, which is not true for this command. A client that runs
/// `remote-relay` must take it to mean that the host has no relay, not that it is incompatible.
pub const REMOTE_BOOTSTRAP_VERSION: usize = 3;

/// Maximum protobuf frame length, excluding its four-byte length prefix. `yinz_ipc` re-exports
/// it for the socket transport; the plugin authoring worker bounds its requests and responses
/// with it without linking that transport.
pub const MAX_IPC_FRAME_LEN: usize = 64 * 1024 * 1024;

pub use yinz_builtins::BUILTIN_PLUGIN_NAMES;

const fn system_default_data_dir() -> &'static str {
    if let Some(data_dir) = std::option_env!("PREFIX") {
        data_dir
    } else {
        "/usr"
    }
}

lazy_static! {
    pub static ref CLIENT_SERVER_CONTRACT_DIR: String =
        format!("cv{}", CLIENT_SERVER_CONTRACT_VERSION);
}

pub use crate::shared::set_permissions;

/// Maximum `sockaddr_un.sun_path` length: 104 on macOS/BSD, 108 on Linux/Android/Solaris.
#[cfg(target_os = "macos")]
pub const YINZ_SOCK_MAX_LENGTH: usize = 104;
#[cfg(all(unix, not(target_os = "macos")))]
pub const YINZ_SOCK_MAX_LENGTH: usize = 108;
#[cfg(not(unix))]
pub const YINZ_SOCK_MAX_LENGTH: usize = 256;

pub const CONFIG_OVERLAY_DIR_NAME: &str = "config.d";
