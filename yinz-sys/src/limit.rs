//! Resource limits.

pub use nix::sys::resource::Resource;
use nix::sys::resource::{getrlimit, setrlimit};
use std::io;

/// What a process may use of one resource.
#[derive(Clone, Copy, Debug)]
pub struct Limit {
    pub resource: Resource,
    pub soft: u64,
    pub hard: u64,
}

impl Limit {
    /// Limits this process and the programs it starts. Never exceeds the current hard limit. This
    /// only makes system calls, so it can run between fork and exec.
    pub fn apply(&self) -> io::Result<()> {
        let (_, most) = getrlimit(self.resource)?;
        let hard = (self.hard as libc::rlim_t).min(most);
        setrlimit(self.resource, (self.soft as libc::rlim_t).min(hard), hard)?;
        Ok(())
    }
}
