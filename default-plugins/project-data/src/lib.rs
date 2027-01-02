//! Shared entity schemas, pure project models and the agent pane model.
//! [`agent_pane`] holds the one rule for which terminal panes run an agent, shared with
//! builtin plugins that cannot link `agent-proto`.
//! The host links the registry directly; the Scheme model bridge exposes pure planners.
//! Native model tests enable `test-support` for the SQLite backend, `store::Local`.

#![forbid(unsafe_code)]

pub mod agent_pane;
pub mod git_probe;
pub mod location;
pub mod paths;
pub mod projects;
pub mod store;
