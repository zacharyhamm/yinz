//! Every edit checks the version or slots its author saw while holding the same lock
//! as the keyboard shortcuts. The JSON is still just the list of occupied slots.
use super::{Bookmark, Destination, Renames, FILE};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, fs, io::Read, os::unix::fs::MetadataExt, path::Path};
use yinz_client::remote_sessions::{validate_host, validate_name};
use yinz_runtime::RuntimePaths;

const EDITABLE_SLOTS: [u8; 8] = [2, 3, 4, 5, 6, 7, 8, 9];
const RESERVED: &str = "Bookmark 1 is reserved for the local session.";
const STALE: &str = "Bookmark changed. Select it again.";

// A data directory can be shared by windows with different socket and cache roots.
// Keep this authority on disk only. The public Bookmark never carries client paths.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct LocalRoots {
    socket_dir: String,
    session_info_dir: String,
}

impl LocalRoots {
    pub(super) fn resolve(paths: &RuntimePaths) -> Option<Self> {
        let directory = |path: &Path| {
            let path = path.canonicalize().ok()?;
            if !path.is_dir() {
                return None;
            }
            path.into_os_string().into_string().ok()
        };
        Some(Self {
            socket_dir: directory(paths.socket_dir())?,
            session_info_dir: directory(paths.session_info_dir())?,
        })
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Record {
    #[serde(flatten)]
    bookmark: Bookmark,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local: Option<LocalRoots>,
}

impl Record {
    fn new(paths: &RuntimePaths, bookmark: Bookmark) -> Self {
        let local = match bookmark.destination {
            Destination::Local => LocalRoots::resolve(paths),
            _ => None,
        };
        Self { bookmark, local }
    }
}

#[derive(Default, PartialEq)]
pub(super) struct Snapshot {
    records: Vec<Record>,
    // Atomic replacement changes the inode, even when another window removes and
    // reassigns an identical bookmark. Also detect writes to an existing file.
    version: Option<(u64, u64, i64, i64)>,
}

impl Snapshot {
    pub(super) fn bookmarks(&self) -> impl Iterator<Item = &Bookmark> {
        self.records.iter().map(|r| &r.bookmark)
    }

    fn local_one(&self) -> Option<&Bookmark> {
        self.bookmarks()
            .find(|b| b.slot == 1 && b.destination == Destination::Local)
    }

    // After validation, nine distinct slots without a local 1 imply a remote 1
    // with no gap to shift into.
    fn full_legacy_list(&self) -> bool {
        self.records.len() == 9 && self.local_one().is_none()
    }

    pub(super) fn can_confirm(&self, roots: Option<&LocalRoots>, bookmark: &Bookmark) -> bool {
        bookmark.destination != Destination::Local
            || roots.is_some()
                && self
                    .records
                    .iter()
                    .any(|r| r.bookmark == *bookmark && r.local.as_ref() == roots)
    }

    pub(super) fn into_list(self) -> Vec<Bookmark> {
        self.records.into_iter().map(|r| r.bookmark).collect()
    }
}

pub(super) fn read(dir: &Path) -> Result<Snapshot> {
    let mut file = match fs::File::open(dir.join(FILE)) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Snapshot::default())
        },
        Err(error) => return Err(error).context("read session bookmarks"),
    };
    let meta = file.metadata().context("inspect session bookmarks")?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .context("read session bookmarks")?;
    let records =
        serde_json::from_slice::<Vec<Record>>(&bytes).context("decode session bookmarks")?;
    validate(&records)?;
    Ok(Snapshot {
        records,
        version: Some((meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())),
    })
}

// Automatic verification requires a complete, migratable snapshot.
pub(super) fn snapshot(dir: &Path) -> Result<Snapshot> {
    let mut snapshot = read(dir)?;
    shift_remote_one(&mut snapshot.records)?;
    Ok(snapshot)
}

fn shift_remote_one(records: &mut [Record]) -> Result<()> {
    let Some(mut displaced) = records
        .iter()
        .position(|r| r.bookmark.slot == 1 && r.bookmark.destination != Destination::Local)
    else {
        return Ok(());
    };
    for slot in EDITABLE_SLOTS {
        let next = records.iter().position(|r| r.bookmark.slot == slot);
        records[displaced].bookmark.slot = slot;
        let Some(next) = next else { return Ok(()) };
        displaced = next;
    }
    bail!(
        "Cannot reserve bookmark 1. All nine slots are occupied. The file is unchanged.\n\
         Use Ctrl+Shift+Alt+2–9 to clear one slot and make room for the shift."
    )
}

pub(super) fn local_name(dir: &Path) -> Result<Option<String>> {
    Ok(read(dir)?.local_one().map(|b| b.name.clone()))
}

pub(super) fn bind_local(paths: &RuntimePaths, name: &str) -> Result<()> {
    if local_name(paths.data_dir())?.is_some() {
        return Ok(());
    }
    update(paths.data_dir(), false, |snapshot| {
        // Another window may have reserved 1 while this one was connecting.
        if snapshot.local_one().is_some() {
            return Ok(());
        }
        // Free the selected session’s old number before shifting through the first gap.
        if let Some(record) = snapshot
            .records
            .iter_mut()
            .find(|r| r.bookmark.destination == Destination::Local && r.bookmark.name == name)
        {
            record.bookmark.slot = 1;
        } else {
            snapshot.records.push(Record::new(
                paths,
                Bookmark {
                    slot: 1,
                    destination: Destination::Local,
                    name: name.into(),
                },
            ));
        }
        shift_remote_one(&mut snapshot.records)
    })?;
    Ok(())
}

pub(in crate::window) fn load(dir: &Path) -> Result<Vec<Bookmark>> {
    let mut snapshot = read(dir)?;
    if snapshot.full_legacy_list() {
        // Keep 2–9 usable at their original numbers. Never advertise remote 1
        // as the local shortcut or persist this partial view.
        snapshot.records.retain(|r| r.bookmark.slot != 1);
    } else {
        shift_remote_one(&mut snapshot.records)?;
    }
    Ok(snapshot.into_list())
}

fn validate(list: &[Record]) -> Result<()> {
    let mut slots = HashSet::new();
    let mut sessions = HashSet::new();
    for Record { bookmark, .. } in list {
        validate_name(&bookmark.name)?;
        match &bookmark.destination {
            Destination::Remote(host) => validate_host(host)?,
            Destination::Local => {},
            Destination::CurrentServer => bail!("A bookmark needs a known machine"),
        }
        ensure!(
            (1..=9).contains(&bookmark.slot)
                && slots.insert(bookmark.slot)
                && sessions.insert((&bookmark.destination, &bookmark.name)),
            "Invalid or duplicate session bookmark"
        );
    }
    Ok(())
}

pub(super) enum Edit<'a> {
    Toggle(Destination, &'a str, &'a Renames),
    Clear(u8),
    Remove(&'a Bookmark),
    Assign(Bookmark, Option<Bookmark>),
    Move(Bookmark, u8, Option<Bookmark>),
}

fn check_slot(list: &[Record], slot: u8, expected: Option<&Bookmark>) -> Result<()> {
    ensure!(slot != 1, RESERVED);
    ensure!(EDITABLE_SLOTS.contains(&slot), "Invalid bookmark number");
    ensure!(
        list.iter().map(|r| &r.bookmark).find(|b| b.slot == slot) == expected,
        STALE
    );
    Ok(())
}

fn apply(paths: &RuntimePaths, list: &mut Vec<Record>, edit: Edit<'_>) -> Result<String> {
    let remove = match edit {
        Edit::Assign(bookmark, expected) => {
            let existing = list.iter().map(|r| &r.bookmark).find(|b| {
                b.slot != bookmark.slot
                    && b.destination == bookmark.destination
                    && b.name == bookmark.name
            });
            ensure!(!existing.is_some_and(|b| b.slot == 1), RESERVED);
            check_slot(list, bookmark.slot, expected.as_ref())?;
            if let Some(other) = existing {
                bail!(
                    "Already bookmark {}. Use Move to… to change its number.",
                    other.slot
                );
            }
            list.retain(|r| r.bookmark.slot != bookmark.slot);
            list.push(Record::new(paths, bookmark));
            return Ok("Bookmark saved".into());
        },
        Edit::Move(bookmark, slot, expected) => {
            ensure!(slot != bookmark.slot, "Choose another bookmark number");
            check_slot(list, bookmark.slot, Some(&bookmark))?;
            check_slot(list, slot, expected.as_ref())?;
            for Record { bookmark: b, .. } in list {
                if b.slot == bookmark.slot {
                    b.slot = slot;
                } else if b.slot == slot {
                    b.slot = bookmark.slot;
                }
            }
            return Ok("Bookmark moved".into());
        },
        Edit::Remove(bookmark) => {
            check_slot(list, bookmark.slot, Some(bookmark))?;
            bookmark.slot
        },
        Edit::Clear(slot) => slot,
        Edit::Toggle(machine, name, renames) => {
            ensure!(
                machine != Destination::CurrentServer,
                "The SSH host of this session is unknown"
            );
            // The lock may have become available before a pending rename's timer.
            let mut sessions = list
                .iter()
                .map(|r| &r.bookmark)
                .filter(|b| b.destination == machine);
            if let Some(existing) = sessions
                .clone()
                .find(|b| b.name == name)
                .or_else(|| sessions.find(|b| renames.name(b) == name))
            {
                existing.slot
            } else {
                let slot = EDITABLE_SLOTS.into_iter()
                    .find(|slot| !list.iter().any(|r| r.bookmark.slot == *slot))
                    .context("All eight editable bookmarks are in use. Ctrl+Shift+Alt+2–9 clears a slot.")?;
                list.push(Record::new(
                    paths,
                    Bookmark {
                        destination: machine,
                        name: name.into(),
                        slot,
                    },
                ));
                return Ok(format!(
                    "Saved bookmark {slot} · Ctrl+Shift+{slot} returns to {name}"
                ));
            }
        },
    };
    ensure!(remove != 1, RESERVED);
    let index = list
        .iter()
        .position(|r| r.bookmark.slot == remove)
        .context("That bookmark is empty")?;
    let old = list.remove(index).bookmark;
    Ok(format!(
        "Removed bookmark {} for {} / {}",
        old.slot,
        old.destination.label(),
        old.name
    ))
}

pub(super) fn edit(paths: &RuntimePaths, edit: Edit<'_>) -> Result<(Vec<Bookmark>, String)> {
    // Saving the same slot again supersedes any absence observed before the save.
    let force_write = matches!(edit, Edit::Assign(..));
    update(paths.data_dir(), force_write, |snapshot| {
        if snapshot.full_legacy_list() && matches!(edit, Edit::Clear(_) | Edit::Remove(_)) {
            // The user saw the original numbers. Check and remove that target
            // before shifting into the gap, all under the same lock.
            let notice = apply(paths, &mut snapshot.records, edit)?;
            shift_remote_one(&mut snapshot.records)?;
            return Ok(notice);
        }
        shift_remote_one(&mut snapshot.records)?;
        apply(paths, &mut snapshot.records, edit)
    })
}

pub(super) fn rename(
    paths: &RuntimePaths,
    machine: &Destination,
    old: &str,
    new: &str,
) -> Result<()> {
    update(paths.data_dir(), false, |snapshot| {
        if snapshot
            .bookmarks()
            .any(|b| b.destination == *machine && b.name == new)
        {
            return Ok(());
        }
        if let Some(record) = snapshot
            .records
            .iter_mut()
            .find(|r| r.bookmark.destination == *machine && r.bookmark.name == old)
            && record
                .local
                .as_ref()
                .is_none_or(|roots| LocalRoots::resolve(paths).as_ref() == Some(roots))
        {
            record.bookmark.name = new.into();
        }
        Ok(())
    })?;
    Ok(())
}

pub(super) fn cleanup(
    paths: &RuntimePaths,
    verified: &Snapshot,
    absent: &[Bookmark],
) -> Result<Vec<Bookmark>> {
    let (list, ()) = update(paths.data_dir(), false, |snapshot| {
        shift_remote_one(&mut snapshot.records)?;
        ensure!(snapshot == verified, STALE);
        ensure!(absent.iter().all(|b| b.slot != 1), RESERVED);
        if absent.iter().any(|b| b.destination == Destination::Local) {
            let roots = LocalRoots::resolve(paths);
            ensure!(
                absent
                    .iter()
                    .all(|b| snapshot.can_confirm(roots.as_ref(), b)),
                STALE
            );
        }
        snapshot.records.retain(|r| !absent.contains(&r.bookmark));
        Ok(())
    })?;
    Ok(list)
}

fn update<T>(
    dir: &Path,
    force_write: bool,
    change: impl FnOnce(&mut Snapshot) -> Result<T>,
) -> Result<(Vec<Bookmark>, T)> {
    fs::create_dir_all(dir).context("create session bookmark directory")?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(".session-bookmarks.lock"))
        .context("open session bookmark lock")?;
    lock.try_lock().context("lock session bookmarks")?;
    let mut snapshot = read(dir)?;
    let before = snapshot.records.clone();
    let result = change(&mut snapshot)?;
    if force_write || snapshot.records != before {
        validate(&snapshot.records)?;
        let mut staged = tempfile::NamedTempFile::new_in(dir).context("stage session bookmarks")?;
        serde_json::to_writer(&mut staged, &snapshot.records)
            .context("encode session bookmarks")?;
        staged
            .as_file()
            .sync_all()
            .context("sync session bookmarks")?;
        staged
            .persist(dir.join(FILE))
            .context("save session bookmarks")?;
    }
    Ok((snapshot.into_list(), result))
}
