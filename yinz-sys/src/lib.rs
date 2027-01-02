//! Safe wrappers for the operating-system calls that `rustix` and `nix` leave `unsafe`.
//!
//! Use those crates first. Add a wrapper here only when neither has a safe one and no caller
//! can break memory safety through it, whatever it passes. A call whose safety depends on its
//! caller belongs at the call site, where the reason can be checked.
#![cfg(unix)]

pub mod child;
pub mod heap;
// The plugin SDK links this crate and also builds for musl, where libc has no `statx`.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod process;
pub mod signal;
pub mod terminal;
pub mod termios;
