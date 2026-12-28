//! Environment, errors, and host runtime services.
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod builtin_generation;
pub mod channels;
pub mod client_time;
pub mod common_path;
#[cfg(unix)]
pub mod install_transaction;
pub use yinz_builtins as builtins;
pub mod consts;
pub mod envs;
pub mod errors;
pub mod home;
pub mod host_identity;
pub mod logging;
pub mod own_binary;
#[cfg(unix)]
pub mod owned_dir;
pub mod pane_term;
pub mod paths;
pub mod session_checkpoint;
pub mod session_recovery;
pub mod session_socket;
pub mod shared;

pub mod host_terminal_env;

#[cfg(unix)]
pub mod termios;

// Its own crate so the plugin wire API can parse plugin URLs without depending on the host
// runtime; re-exported so the `yinz_runtime::plugin_location::` paths keep working.
pub use yinz_plugin_location as plugin_location;

pub use paths::{ConfigSearch, PathInputs, RuntimeContext, RuntimePaths};

#[cfg(target_os = "windows")]
compile_error!("Yinz does not support Windows");

pub mod remote_hosts;
pub mod session_update;

pub mod fs_beneath;
pub mod native_media;
pub mod render_compression;
