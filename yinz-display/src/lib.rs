//! A private Wayland display for one app. `yinz open` runs it in a pane.
//!
//! The display draws nothing to a screen. It keeps the latest picture of the app's window.
#[cfg(target_os = "linux")]
mod app;
#[cfg(target_os = "linux")]
mod display;
#[cfg(target_os = "linux")]
mod picture;
#[cfg(target_os = "linux")]
mod session;

#[cfg(target_os = "linux")]
pub use {
    picture::Picture,
    session::{run, Launch, Session},
};

#[cfg(all(test, target_os = "linux"))]
#[path = "unit/session.rs"]
mod tests;
