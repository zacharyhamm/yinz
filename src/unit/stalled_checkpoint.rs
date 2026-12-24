//! Holds up a real server's checkpoint for as long as a test needs.
use std::{
    fs::{self, File},
    os::unix::fs::MetadataExt,
    path::Path,
    time::{Duration, Instant},
};

pub(super) fn wait_for(what: &str, ready: impl Fn() -> bool) {
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::park_timeout(Duration::from_millis(10));
    }
}

/// The checkpoint folder's lock, which the server's writer waits for. Dropping it lets the
/// checkpoint finish.
pub(super) struct StalledCheckpoint {
    _lock: File,
}

impl StalledCheckpoint {
    /// Returns once the server is in the middle of a checkpoint in `folder`.
    pub(super) fn hold(folder: &Path) -> Self {
        let path = folder.join(".checkpoint.lock");
        wait_for("the session's first checkpoint", || path.exists());
        let lock = File::open(&path).unwrap();
        lock.lock().unwrap();
        // The kernel lists a process that waits for a lock below its holder, marked "->".
        let inode = format!(":{}", lock.metadata().unwrap().ino());
        wait_for("a checkpoint to wait for the lock", || {
            fs::read_to_string("/proc/locks")
                .unwrap()
                .lines()
                .any(|line| {
                    let mut fields = line.split_whitespace();
                    fields.any(|field| field == "->") && fields.any(|field| field.ends_with(&inode))
                })
        });
        Self { _lock: lock }
    }
}

/// How often the servers of the fixture at `root` gave a rename up because of a checkpoint.
pub(super) fn refused_renames(root: &Path) -> usize {
    fs::read_to_string(root.join(format!(
        "tmp/yinz-{}/yinz-log/yinz.log",
        nix::unistd::Uid::current()
    )))
    .unwrap()
    .matches("the session is still being saved")
    .count()
}
