//! The supervised agent service.
//!
//! [`State`] owns what the screen and the hooks report. [`Probes`], [`Usage`], [`Completions`] and
//! [`Summaries`] each own one kind of asynchronous work and read the state. They return that work
//! as intents or ordered commands, and the driver feeds each result back through a method call.
//! [`Runs`] owns the runs this server holds and which pane each one is on. It records agent events on
//! them, writes them to the store, and repairs stored history.

#![forbid(unsafe_code)]

mod plugin;
pub use plugin::AgentService;
mod capture;
mod completions;
mod observe;
mod operations;
mod probes;
mod runs;
mod state;
mod summaries;
mod usage;

use yinz_plugin_protocol::TypedReply;
use yinz_tile::prelude::{PluginCommand, Result};

pub use completions::Completions;
pub use observe::{Observation, WaitingNotification};
pub use operations::operation;
pub use probes::{Identify, ProbeStep, Probes};
pub use runs::{RepairReport, RepairRequest, RepairSnapshot, RepairedMessage, Runs};
pub use state::{BootstrapLookup, Effects, Enrichment, PaneChange, State};
pub use summaries::{Summaries, SummaryInput, SummaryTarget};
pub use usage::Usage;

/// Commands whose answer a handler needs before it can continue. Everything else is returned
/// to the driver, so an implementation only has to send one command and decode its reply.
pub trait Host {
    fn command(&mut self, command: PluginCommand) -> Result<TypedReply>;
}
