//! Synchronous Rust parent plugins for Yinz protocol 1.
//!
//! A standalone executable needs just this dependency during development.
//! Adjust the path to your checkout.
//!
//! ```toml
//! [package]
//! name = "hello-yinz"
//! version = "0.1.0"
//! edition = "2024"
//!
//! [dependencies]
//! yinz-plugin-sdk = { path = "../yinz/yinz-plugin-sdk" }
//! ```
//!
//! ```no_run
//! use yinz_plugin_sdk::{Capabilities, Host, Plugin, run};
//!
//! struct Hello;
//!
//! impl Plugin for Hello {
//!     const CAPABILITIES: Capabilities = Capabilities {
//!         render: true,
//!         ..Capabilities::NONE
//!     };
//!
//!     fn render(&mut self, _: usize, _: usize, host: &mut Host<'_>) -> String {
//!         format!("Hello, client {}", host.actor().id)
//!     }
//! }
//!
//! fn main() -> Result<(), yinz_plugin_sdk::Error> {
//!     run(Hello)
//! }
//! ```
//!
//! For distribution, run this in a checkout containing the SDK. Paste the
//! printed line under `[dependencies]` and commit your consumer's Cargo.lock.
//! Choose a revision reachable from that repository. A local branch commit
//! may change during rebase or be unavailable to other users.
//!
//! ```sh
//! set -e
//! rev=$(git rev-parse --verify 'HEAD^{commit}')
//! git cat-file -e "$rev:Cargo.toml"
//! git cat-file -e "$rev:yinz-plugin-sdk/Cargo.toml"
//! git cat-file -e "$rev:yinz-plugin-sdk/src/lib.rs"
//! printf 'yinz-plugin-sdk = { git = "https://github.com/zacharyhamm/yinz", rev = "%s" }\n' "$rev"
//! ```
//!
//! [Plugin] has no-op defaults. Declare optional capabilities explicitly.
//! [Host] borrows the current turn. Its actor identifies the client and
//! attachment, while [Host::context] identifies the initialized plugin
//! instance. Commands use the protocol's typed reply table. Choose
//! [Host::call_raw] up front to keep an opaque success. A host denial or a
//! malformed typed success has already consumed the callback. Never retry
//! it to decode another way. The last grant can only finish the turn.
//!
//! On Load, either `initial_render` or [Host::request_render] sets the
//! redraw flag for both Load and the first subsequent Tick. Only the host
//! schedules ticks and renders. Unload is
//! synchronous. Claimed updates can arrive before the first unload status.
//! A hook panic (with unwinding enabled) or a failed capture fails the call
//! and prevents further guest entry. The supervisor handles aborts and hangs.
//! See [testing] for session-free tests.

mod capture;
mod dispatch;
mod host;
mod plugin;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod stdio;
pub mod testing;
mod wire;

pub use host::Host;
pub use plugin::{Capabilities, Plugin};
pub use v1::{json, Actor, Json, Permission, PermissionStatus};
pub use yinz_plugin_protocol::{self as protocol, reply_model, v1, ReplyModel, TypedReply};
pub use yinz_types::{
    self as types,
    data::{CommandType, Event, PermissionType, PipeMessage, PluginCommand, PluginIds},
};

/// A local refusal sends nothing. A wire failure ends the connection.
#[derive(Clone, Debug)]
pub enum Error {
    Local(String),
    GrantExhausted,
    Host(String),
    Reply(String),
    Wire(String),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local(s) => write!(f, "SDK: {s}"),
            Self::GrantExhausted => f.write_str("no further callback grant available"),
            Self::Host(s) => write!(f, "host: {s}"),
            Self::Reply(s) => write!(f, "invalid success: {s}"),
            Self::Wire(s) => write!(f, "runner transport: {s}"),
        }
    }
}
impl std::error::Error for Error {}
impl Error {
    fn wire(e: impl std::fmt::Display) -> Self {
        Self::Wire(format!("{e:#}"))
    }
    fn local(e: impl std::fmt::Display) -> Self {
        Self::Local(format!("{e:#}"))
    }
}

/// Call once at the beginning of main on Linux or macOS with independent
/// host pipes on stdin, stdout and stderr. Construct an inert value before
/// using standard I/O, starting threads or creating children. The SDK owns
/// stdin and stdout for the rest of the process, even after returning.
/// Existing aliases and previously written bytes cannot be isolated.
///
/// Finish all writes (including child and thread writes) within the hook.
/// Rust stdout and [Host::output] share 16 MiB, [Host::log] has 4 MiB
/// including newlines. Each turn returns its own UTF-8 fragments. Continue
/// shares the remaining budgets, Start renews both and ResetDisplay Tick
/// renews only display. Invalid or oversized ports are discarded. Render
/// text and supervisor stderr are separate. Each JSON frame fits 96 MiB.
pub fn run(plugin: impl Plugin) -> Result<(), Error> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        stdio::run(plugin)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        std::mem::forget(plugin);
        Err(Error::Local("native plugins require Linux or macOS".into()))
    }
}

#[cfg(test)]
#[path = "unit/lifecycle.rs"]
mod lifecycle;
