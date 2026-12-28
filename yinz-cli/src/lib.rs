//! Command line arguments, action conversion, setup, and presentation.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )
)]

pub mod actions;
pub mod agent_archive;
pub mod args;
#[cfg(test)]
#[path = "unit/cross_contracts.rs"]
mod cross_contracts;
#[cfg(test)]
#[path = "unit/kdl_action_props.rs"]
mod kdl_action_props;
pub mod options;
#[cfg(test)]
#[path = "unit/options.rs"]
mod options_tests;
#[cfg(test)]
#[path = "unit/session_checkpoint_tests.rs"]
mod session_checkpoint_tests;
pub mod session_picker;
#[cfg(test)]
#[path = "unit/session_picker_tests.rs"]
mod session_picker_tests;
pub mod sessions;
pub mod setup;

pub mod projects;

pub mod operations;

#[cfg(test)]
#[path = "unit/plugin_configuration.rs"]
mod plugin_configuration;

#[cfg(test)]
#[path = "unit/tab_groups.rs"]
mod tab_groups;

/// The derived Clap builder for the full command tree exceeds the default
/// libtest thread stack on unoptimized builds.
#[cfg(test)]
fn with_cli_stack<T: Send + 'static>(action: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(action)
        .expect("spawn CLI parser")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}
