//! Manifest validation, repository selection, log identity and process supervision.
#![forbid(unsafe_code)]

pub mod authoring;

#[cfg(feature = "worker")]
pub mod git;
#[cfg(feature = "worker")]
mod logs;
#[cfg(feature = "worker")]
pub use logs::*;
#[cfg(feature = "worker")]
pub mod worker;

#[cfg(feature = "worker")]
pub mod manifest;
