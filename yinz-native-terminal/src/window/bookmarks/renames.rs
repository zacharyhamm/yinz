//! A rename arrives only once. While another writer has the file locked, the
//! attachment already has its new name but its shortcut still has the old one.
use super::{recovery, store, Bookmark, Destination};
use std::time::{Duration, Instant};
use yinz_runtime::RuntimePaths;

const RETRY: Duration = Duration::from_millis(50);

struct Rename {
    machine: Destination,
    old: String,
    new: String,
}

impl Rename {
    // Renumbering the shortcut in another window keeps the session identity.
    fn matches(&self, b: &Bookmark) -> bool {
        self.machine == b.destination && self.old == b.name
    }

    fn finished(&self, paths: &RuntimePaths) -> bool {
        match store::rename(paths, &self.machine, &self.old, &self.new) {
            Ok(()) => true,
            Err(error)
                if matches!(
                    error.downcast_ref::<std::fs::TryLockError>(),
                    Some(std::fs::TryLockError::WouldBlock)
                ) =>
            {
                false
            },
            Err(error) => {
                log::warn!("follow session bookmark rename: {error:#}");
                true
            },
        }
    }
}

#[derive(Default)]
pub(in crate::window) struct Renames {
    pending: Vec<Rename>,
    pub(super) retry_at: Option<Instant>,
    /// Every new name that the window has seen, whether the session has a shortcut or not.
    #[cfg(target_os = "linux")]
    seen: Vec<Rename>,
}

impl Renames {
    pub(super) fn name<'a>(&'a self, bookmark: &'a Bookmark) -> &'a str {
        self.pending
            .iter()
            .find(|r| r.matches(bookmark))
            .map_or(&bookmark.name, |r| &r.new)
    }

    pub(in crate::window) fn follow(
        &mut self,
        paths: &RuntimePaths,
        machine: &Destination,
        old: &str,
        new: &str,
    ) {
        // A replacement server keeps the original name through an in-place update.
        if old == new || recovery::retired_name(new) || recovery::retired_name(old) {
            return;
        }
        #[cfg(target_os = "linux")]
        self.seen.push(Rename {
            machine: machine.clone(),
            old: old.into(),
            new: new.into(),
        });
        // A full legacy list hides remote 1 from shortcuts, but it still owns
        // its session name until there is room to shift it.
        let Ok(snapshot) = store::read(paths.data_dir())
            .inspect_err(|error| log::warn!("read session bookmarks for rename: {error:#}"))
        else {
            return;
        };
        self.pending
            .retain(|r| snapshot.bookmarks().any(|b| r.matches(b)));
        // Follow a chain even when no intermediate name made it to disk.
        let Some(original) = snapshot
            .bookmarks()
            .find(|b| b.destination == *machine && self.name(b) == old)
        else {
            return;
        };
        self.pending.retain(|r| !r.matches(original));
        if snapshot
            .bookmarks()
            .any(|b| b.destination == *machine && b.name == new)
        {
            return;
        }
        let rename = Rename {
            machine: machine.clone(),
            old: original.name.clone(),
            new: new.into(),
        };
        if !rename.finished(paths) {
            self.pending.push(rename);
            self.retry_at.get_or_insert_with(|| Instant::now() + RETRY);
        }
    }

    /// The new names since the last call, as the machine, the old name and the new one.
    #[cfg(target_os = "linux")]
    pub(in crate::window) fn take_seen(
        &mut self,
    ) -> impl Iterator<Item = (Destination, String, String)> + use<> {
        std::mem::take(&mut self.seen)
            .into_iter()
            .map(|rename| (rename.machine, rename.old, rename.new))
    }

    pub(super) fn retry(&mut self, paths: &RuntimePaths, now: Instant) -> bool {
        if self.retry_at.is_none_or(|at| now < at) {
            return false;
        }
        let before = self.pending.len();
        self.pending.retain(|r| !r.finished(paths));
        self.retry_at = (!self.pending.is_empty()).then_some(now + RETRY);
        self.pending.len() != before
    }
}
