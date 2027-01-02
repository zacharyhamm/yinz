//! A private Wayland display for one app. `yinz open` runs it in a pane, and a window runs it in a
//! process of its own for an app outside any pane.
//!
//! The display draws nothing to a screen. It waits at a socket for a window that shows its pane,
//! and sends that window a picture each time the last one is on the screen. The window sends back
//! what the pointer does over the picture. [`Apps`] is the window's end. In a pane, the app's keys
//! come from the pane's terminal. The app shares its clipboard with the desktop.
#[cfg(target_os = "linux")]
mod app;
#[cfg(target_os = "linux")]
mod apps;
#[cfg(target_os = "linux")]
mod data_control;
#[cfg(target_os = "linux")]
mod decoder;
#[cfg(target_os = "linux")]
mod detached;
#[cfg(target_os = "linux")]
mod display;
#[cfg(target_os = "linux")]
mod input;
#[cfg(target_os = "linux")]
mod picture;
#[cfg(target_os = "linux")]
mod record;
#[cfg(target_os = "linux")]
mod session;
#[cfg(target_os = "linux")]
mod socket;
#[cfg(target_os = "linux")]
mod terminal;
#[cfg(target_os = "linux")]
mod viewer;
#[cfg(target_os = "linux")]
mod wire;

#[cfg(target_os = "linux")]
pub use {
    apps::{Apps, Event, News, OwnApp},
    detached::{run_detached, Detached, Launcher},
    input::{Cursor, Input, Modifiers, Unit},
    picture::Picture,
    record::{AppId, Owner},
    session::{check, run, Launch, Pane, Session},
    smithay::input::pointer::CursorIcon,
    wire::View,
};

#[cfg(all(test, target_os = "linux"))]
#[path = "unit/session.rs"]
mod tests;
