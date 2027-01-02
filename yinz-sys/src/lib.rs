//! Safe wrappers for the operating-system calls that `rustix` and `nix` leave `unsafe`.
//!
//! Use those crates first. Add a wrapper here only when neither has a safe one and no caller
//! can break memory safety through it, whatever it passes. A call whose safety depends on its
//! caller belongs at the call site, where the reason can be checked.
#![cfg(unix)]

#[cfg(feature = "full")]
pub mod alarm;
#[cfg(feature = "full")]
pub mod child;
pub mod heap;
#[cfg(feature = "full")]
pub mod limit;
// libc has no `statx` for musl.
#[cfg(all(feature = "full", target_os = "linux", target_env = "gnu"))]
pub mod linux;
#[cfg(all(feature = "full", target_os = "macos"))]
pub mod macos;
#[cfg(feature = "full")]
pub mod process;
#[cfg(feature = "full")]
pub mod select;
#[cfg(feature = "full")]
pub mod signal;
#[cfg(feature = "full")]
pub mod terminal;
#[cfg(feature = "full")]
pub mod termios;
