//! Host-driven Rust plugins and named workers for Yinz protocol 1.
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
//! Enable `ui` for native widgets, form events and cursor delivery in
//! `yinz_plugin_sdk::ui`. The `markdown` feature includes `ui` and adds
//! `ui::markdown`. Both are off by default.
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
//! schedules ticks and renders. Starting work does not delay Load.
//!
//! # Command palette
//!
//! The default SDK includes [palette]. The introductory Git pin in the
//! plugin guide predates these helpers. Give the parent plugin the
//! `ReadApplicationState` grant and advertise the palette capability.
//!
//! [palette::register] opts the driver into managed delivery for its lifetime.
//! Register a static list or use [palette::Root::Dynamic] to read the query
//! and viewport. The SDK owns handles per attachment, registration and opening.
//! Keep the returned [palette::Registration] to unregister while live.
//!
//! ```
//! use yinz_plugin_sdk::{palette::*, Capabilities, Host, Plugin};
//! struct Greetings;
//! impl Plugin for Greetings {
//!     const CAPABILITIES: Capabilities = Capabilities {
//!         palette: true, ..Capabilities::NONE
//!     };
//!     fn load(&mut self, _: Values, host: &mut Host<'_>) {
//!         let hello = Choice::new("hello", "Say hello", |host, request| {
//!             let task = host.defer(move |host| request.finish(host, Ok(Outcome::Complete {
//!                 notification: "Hello!".into(), view: None,
//!             })))?;
//!             Ok(Outcome::Pending(task))
//!         });
//!         if let Err(error) = register(host, "greetings", "Greetings", Root::Static(vec![hello])) {
//!             host.log(&error.to_string());
//!         }
//!     }
//! }
//! ```
//!
//! Return [palette::Outcome::Pending] with a fresh task from this callback.
//! Exact scope replacement cancels the previous task. Cancellation suppresses
//! late replies but dispatched commands can continue. Up to 4,096 operations
//! share the driver, including Browse picks automatically added to path forms
//! (grant `MessageAndLaunchOtherPlugins`). After [palette::Request::close],
//! dismissal and disconnect still permit completion feedback without a view.
//! Disconnect revokes other outstanding work for that client. Unregister,
//! BeforeClose and unload revoke all of it.
//!
//! For raw delivery through [Plugin::palette], manage tokens and handles yourself.
//! Supply a token to [Host::palette_register]. Use [Host::palette_unregister]
//! while live to withdraw early. The host removes providers on disposal.
//! Reply to `Discover` and `Execute` with [Host::palette_reply] using the incoming
//! scope. Only a pending `Execute` supports [Host::palette_suspend] and
//! [Host::palette_close]. After closing early, send a final reply on the same
//! scope when work finishes so the host can report success or failure.
//! Each call acknowledges one command. [palette::decode] logs malformed
//! messages once and returns None.
//!
//! ```
//! use yinz_plugin_sdk::{palette::{decode, Message, Reply}, Capabilities, Host, Json, Plugin};
//!
//! struct Provider;
//! impl Plugin for Provider {
//!     const CAPABILITIES: Capabilities = Capabilities {
//!         palette: true, ..Capabilities::NONE
//!     };
//!     fn palette(&mut self, message: Json, host: &mut Host<'_>) {
//!         let Some(Message::Discover { scope, .. }) = decode(message, host) else { return };
//!         let reply = Reply::Actions { actions: vec![] };
//!         if let Err(error) = host.palette_reply(scope, Ok(reply)) {
//!             host.log(&error.to_string());
//!         }
//!     }
//! }
//! ```
//!
//! Build validated fields with [palette::text], [palette::directory],
//! [palette::multiline], [palette::number], [palette::file], [palette::key]
//! and [palette::choice]. Use [palette::sanitize] to remove terminal controls,
//! then [palette::escape_literal] for literal text in Markdown. Rendering
//! Markdown in the plugin still requires the `markdown` feature.
//!
//! # Web sections
//!
//! A shared plugin with the web capability and the `RunCommands` grant can add
//! sections to the builtin web app. See [web].
//!
//! # Continuing inside a host call
//!
//! [Host::defer] queues a one-shot callback for the end of this call.
//! [Host::run_command], [Host::web_request], [Host::pick], [Host::sleep]
//! and [Host::wait_for_permissions] wait for later deliveries. Move owned
//! data into callbacks. An `Rc<RefCell<_>>` can share state with the plugin.
//! The SDK snapshots matches before the ordinary hook and drains live
//! callbacks afterwards, including nested work, in queue order. Each gets
//! a fresh Host with the initiating attachment, even on another client's
//! delivery. No task runs between calls. A turn runs up to 4096 callbacks,
//! then cancels excess ready work and records a failure.
//!
//! Parent waits share subscriptions with explicit typed and raw commands.
//! Unsubscribe removes explicit interest while outstanding parent waits
//! retain coverage. Worker waits use generation-tagged replies without
//! changing subscriptions. Reserve the context key `yinz.sdk.request` and the picker and
//! permission ID prefix `yinz.sdk:` for the SDK. The ordinary event and
//! typed results keep the echoed context. Only private permission results
//! settle permission waits. A successful acknowledgement cannot guarantee
//! an event. [Host::cancel] revokes a pending or queued callback and sends
//! cancellation for an open picker. Other host work may continue.
//!
//! The waiting helpers reject empty command vectors and any picker
//! `timeout_ms`, even zero. Direct calls keep their original semantics.
//! The host schedules no picker deadline. Cancel explicitly if needed.
//! Timer events have no identity. The SDK uses monotonic deadlines and
//! retains confirmed sleeps through early hints, arming the earliest
//! uncovered head. With `test-support`, test with `testing::Harness::advance`
//! and a Timer event.
//!
//! # Named workers
//!
//! Put the executable beside this headless `plugin.kdl`.
//!
//! ```text
//! runner "exec"
//! command "./hello-yinz"
//! workers "echo"
//! ```
//!
//! ```no_run
//! use yinz_plugin_sdk::{*, types::data::EventType};
//! use std::collections::BTreeMap;
//!
//! struct Parent;
//! struct Echo;
//!
//! impl Plugin for Parent {
//!     fn register_workers(workers: &mut Workers) -> Result<(), Error> {
//!         workers.register("echo", || Echo)
//!     }
//!     fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
//!         let events = [EventType::CustomMessage, EventType::ConfigWasWrittenToDisk];
//!         if let Err(error) = host.command(PluginCommand::Subscribe(events.into())) {
//!             host.log(&error.to_string());
//!         }
//!     }
//!     fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
//!         match event {
//!             Event::ConfigWasWrittenToDisk => {
//!                 if let Err(error) = host.post_worker("echo", "saved", "configuration") {
//!                     host.log(&error.to_string());
//!                 }
//!             }
//!             Event::CustomMessage(name, text) if name == "answer" => host.log(&text),
//!             _ => {}
//!         }
//!         false
//!     }
//! }
//! impl Worker for Echo {
//!     fn message(&mut self, name: &str, payload: &str, host: &mut Host<'_>) -> Result<Job, Error> {
//!         let text = format!("{name} {payload}");
//!         let task = host.defer(move |h| h.post_plugin("answer", &text))?;
//!         Ok(Job::Pending(task))
//!     }
//! }
//! fn main() -> Result<(), Error> { run(Parent) }
//! ```
//!
//! Register up to 16 distinct names of 1–128 UTF-8 bytes. The host checks
//! the names against the manifest and starts the same binary in a separate
//! process per name. Override [Plugin::pane] for conditional panes. Each
//! worker retains its own state until disposal, without an unload hook.
//! The callback above settles in the same turn. Bind a fresh command or
//! timer wait to keep the queue busy across calls. Only that task holds
//! the queue. Its callback keeps the initiating actor. Worker message and
//! callback errors go to diagnostics on the current turn, leaving later
//! jobs available. Panics and failed captures stop the worker.
//!
//! # Rendering and cleanup
//!
//! Ordinary [Plugin::render] retains no frames. Override [Plugin::render_frame]
//! to return [Frame::Ready] or [Frame::Pending]. Bind a fresh task and call
//! [Host::finish_frame] in its callback. A completion during Render is visible
//! immediately. Otherwise the last published frame for this attachment and
//! size (or Unchanged) stands until settlement requests a redraw. A completed
//! frame is reused. An independent redraw refreshes it, even if requested
//! during the wait or before publication. When a frame settles, redraws
//! from the ordinary hook and the frame callback coalesce across all
//! recipients of a shared plugin. A separate callback calling
//! [Host::request_render] refreshes even frames that settled earlier in
//! the same call. Frames that settle after that request can satisfy it.
//! Use [Host::invalidate_frame] to supersede a specific frame immediately.
//! Resizing supersedes unshown work, keeping published fallbacks until
//! the attachment retires.
//!
//! A [Host::pick] bound to [Frame::Pending] stays open across resizes.
//! Until it settles, renders for that attachment skip the hook and return
//! the requested size's published fallback or Unchanged. In the original
//! callback, save the selection, dismissal or error for that attachment
//! and call [Host::finish_frame] as usual. After any resize the SDK drops
//! that text and requests a fresh render, even if the size changed back.
//! Use the saved result in the hook to avoid opening another picker.
//!
//! To show live status at each size while browsing, start [Host::pick]
//! from [Plugin::update] on user input, keep it separate from the frame
//! and call [Host::request_render] after saving the result.
//!
//! In [Plugin::unload], mark live command, web or timer waits with
//! [Host::await_unload]. Marked callbacks may extend the chain. Only these
//! dependencies delay completion. Other work can still receive updates
//! until cleanup finishes. The host owns the grace deadline and can
//! interrupt without a final Cancel. Picker and private permission replies
//! may be unavailable during cleanup.
//!
//! A parent callback returning Err leaves its delivery successful and reports a
//! bounded diagnostic once on the next Call, before any hook. That delivery
//! is skipped and never replayed. A later legal call can continue if the
//! host keeps the connection. No report is guaranteed after disposal.
//! A hook or callback panic (with unwinding enabled) or failed capture
//! prevents further guest entry. Transport failures end the exchange.
//! The supervisor handles aborts and hangs. Enable `test-support` for
//! session-free tests with `testing::Harness`.
#![cfg_attr(
    not(feature = "test-support"),
    doc = "
Importing the Harness requires `test-support`.

```compile_fail,E0432
use yinz_plugin_sdk::testing::Harness;
```
"
)]
// The delivery probe installs a counting allocator.
#![cfg_attr(not(feature = "test-support"), forbid(unsafe_code))]

mod capture;
mod deferred;
mod dispatch;
mod host;
pub mod palette;
mod plugin;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod stdio;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
#[cfg(feature = "ui")]
pub mod ui;
pub mod web;
mod wire;
mod workers;
pub use workers::{Job, Worker, Workers};

pub use deferred::{CommandResult, TaskId, WaitSetupError, WebResult};
pub use host::Host;
pub use plugin::{Capabilities, Frame, Plugin};
pub use v1::{json, Actor, Json, Permission, PermissionStatus};
pub use yinz_plugin_protocol::{self as protocol, reply_model, v1, ReplyModel, TypedReply};
pub use yinz_types::{
    self as types,
    data::{
        CommandType, ContextMenuEntry, Event, MenuPaneType, PermissionType, PipeMessage,
        PluginCommand, PluginIds, StatusAudience, StatusSegment, StatusSegmentView, StatusStyle,
        StatusTarget,
    },
};

/// A local refusal sends nothing. A wire failure ends the connection.
#[derive(Clone, Debug)]
pub enum Error {
    Local(String),
    GrantExhausted,
    Host(String),
    Reply(String),
    Wire(String),
    /// Text for the user, displayed without a prefix.
    Message(String),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local(s) => write!(f, "SDK: {s}"),
            Self::GrantExhausted => f.write_str("no further callback grant available"),
            Self::Host(s) => write!(f, "host: {s}"),
            Self::Reply(s) => write!(f, "invalid success: {s}"),
            Self::Wire(s) => write!(f, "runner transport: {s}"),
            Self::Message(s) => f.write_str(s),
        }
    }
}
impl std::error::Error for Error {}
impl Error {
    /// Show a local refusal or host error as written. Turns [Error::Local] and
    /// [Error::Host] into [Error::Message] and leaves every other variant unchanged.
    pub fn into_user(self) -> Self {
        match self {
            Self::Local(text) | Self::Host(text) => Self::Message(text),
            other => other,
        }
    }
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
/// shares the remaining budgets and Start renews both. Invalid or oversized
/// ports are discarded. Render text and supervisor stderr are separate. Each
/// JSON frame fits 96 MiB.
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
#[path = "unit/deferred.rs"]
mod deferred_tests;
#[cfg(test)]
#[path = "unit/lifecycle.rs"]
mod lifecycle;
#[cfg(test)]
#[path = "unit/workers.rs"]
mod worker_tests;

#[cfg(test)]
extern crate self as yinz_plugin_sdk;
#[cfg(test)]
#[path = "unit/external.rs"]
mod external;
#[cfg(test)]
#[path = "unit/sections.rs"]
mod sections;
#[cfg(test)]
#[path = "unit/site.rs"]
mod site;

#[cfg(all(
    feature = "test-support",
    any(target_os = "linux", target_os = "macos")
))]
#[doc(hidden)]
#[path = "unit/delivery_probe.rs"]
pub mod delivery_probe;
