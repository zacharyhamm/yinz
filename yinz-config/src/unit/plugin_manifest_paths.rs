#[path = "plugin_manifest_native.rs"]
pub(super) mod audit;
#[path = "plugin_manifest_binding.rs"]
mod binding;
#[cfg(target_os = "macos")]
use super::paths::native::EvidenceGap;
#[cfg(target_os = "linux")]
use super::paths::native::MountIdKind;
use super::paths::{
    native::{NativeAttachment, NativeSelection},
    Call, NativePathMetadata as Metadata, Reply, Request,
};
use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};
use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, OsStr},
    fs::{self, File, Permissions},
    io,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd},
        unix::{
            ffi::OsStrExt,
            fs::{symlink, MetadataExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::TempDir;

#[cfg(target_os = "linux")]
const SEARCH: i32 = libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
#[cfg(target_os = "macos")]
const SEARCH: i32 = libc::O_SEARCH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

fn cstr(bytes: impl AsRef<[u8]>) -> CString {
    CString::new(bytes.as_ref()).unwrap()
}

fn metadata(stat: &fs::Metadata, attachment: NativeAttachment) -> Metadata {
    Metadata {
        file_type: (stat.mode() as libc::mode_t) & libc::S_IFMT,
        device: stat.dev() as libc::dev_t,
        inode: stat.ino(),
        attachment,
    }
}

fn path_stat(path: impl AsRef<Path>) -> Metadata {
    metadata(
        &fs::metadata(&path).unwrap(),
        audit::path_attachment(path.as_ref(), 0),
    )
}

fn witness_stat(
    fd: BorrowedFd<'_>,
    name: Option<&CStr>,
    flags: i32,
) -> Result<Metadata, nix::Error> {
    use nix::sys::stat::{fstat, fstatat};
    let stat = match name {
        Some(name) => fstatat(fd, name, nix::fcntl::AtFlags::from_bits_retain(flags)),
        None => fstat(fd),
    }?;
    Ok(Metadata {
        file_type: stat.st_mode & libc::S_IFMT,
        device: stat.st_dev,
        inode: stat.st_ino,
        attachment: audit::attachment(fd, name, flags, stat.st_mode & libc::S_IFMT),
    })
}

fn held(fd: impl AsFd) -> Metadata {
    witness_stat(fd.as_fd(), None, 0).unwrap()
}

fn open_at(fd: BorrowedFd<'_>, name: &CStr, flags: i32) -> Result<OwnedFd, i32> {
    let flags = nix::fcntl::OFlag::from_bits_retain(flags);
    nix::fcntl::openat(fd, name, flags, nix::sys::stat::Mode::empty()).map_err(|e| e as i32)
}

const CENSUS_MARKER: &str = "YINZ_MANIFEST_PATH_CENSUS_CASE";
const CASE_PREFIX: &str = "plugin_manifest::path_tests::";
const FD_CEILING: usize = 2;
const CALLER_HEADROOM: usize = 8;

fn isolated_child(full_case: &str) -> Option<std::process::Output> {
    if std::env::var(CENSUS_MARKER).as_deref() == Ok(full_case) {
        return None;
    }
    Some(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", full_case, "--nocapture"])
            .env(CENSUS_MARKER, full_case)
            .output()
            .unwrap(),
    )
}

fn isolated(case: &str, test: impl FnOnce(Census)) {
    let full_case = format!("{CASE_PREFIX}{case}");
    let Some(output) = isolated_child(&full_case) else {
        test(Census::capped());
        println!("completed descriptor census for {full_case}");
        return;
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success()
            && stdout.contains(&format!("completed descriptor census for {full_case}")),
        "{full_case} child status {}\n{stdout}\n{stderr}",
        output.status,
    );
    print!("{stdout}");
    eprint!("{stderr}");
}

type Inventory = BTreeMap<RawFd, Metadata>;

struct Census {
    limit: RawFd,
}

impl Census {
    fn limits() -> Rlimit {
        getrlimit(Resource::Nofile)
    }

    fn cap(mut limits: Rlimit, ceiling: u64) -> io::Result<Self> {
        let current = limits
            .maximum
            .map_or(ceiling, |maximum| maximum.min(ceiling));
        limits.current = Some(current);
        setrlimit(Resource::Nofile, limits)?;
        Ok(Self {
            limit: current as RawFd,
        })
    }

    fn capped() -> Self {
        let census = Self::cap(Self::limits(), 64).unwrap();
        assert!(census.inventory().len() + FD_CEILING + CALLER_HEADROOM < census.limit as usize);
        census
    }

    fn inventory(&self) -> Inventory {
        (0..self.limit)
            .filter_map(|fd| {
                #[expect(unsafe_code, reason = "a census visits numbers that nothing here owns")]
                // SAFETY: the number is not -1, and the value does not outlive this closure. No
                // other thread of this isolated process opens or closes descriptors during a
                // census. A number that is not open only makes the first query fail.
                let slot = unsafe { BorrowedFd::borrow_raw(fd) };
                is_open(slot).then(|| (fd, held(slot)))
            })
            .collect()
    }

    fn restored(&self, baseline: &Inventory, released: &[RawFd]) {
        for fd in released {
            #[expect(unsafe_code, reason = "a census visits numbers that nothing here owns")]
            // SAFETY: as in `inventory`.
            let slot = unsafe { BorrowedFd::borrow_raw(*fd) };
            assert!(!is_open(slot), "descriptor {fd} is still live");
        }
        assert_eq!(&self.inventory(), baseline);
    }
}

fn is_open(fd: BorrowedFd<'_>) -> bool {
    match rustix::io::fcntl_getfd(fd) {
        Ok(_) => true,
        Err(error) => {
            assert_eq!(error, rustix::io::Errno::BADF);
            false
        },
    }
}

fn new_directories(baseline: &Inventory, sample: &Inventory) -> Inventory {
    for (fd, metadata) in baseline {
        assert_eq!(
            sample.get(fd),
            Some(metadata),
            "baseline descriptor {fd} was lost"
        );
    }
    sample
        .iter()
        .filter_map(|(&fd, &metadata)| {
            if baseline.contains_key(&fd) {
                None
            } else {
                assert_eq!(
                    metadata.file_type,
                    libc::S_IFDIR,
                    "unexpected new descriptor {fd}"
                );
                Some((fd, metadata))
            }
        })
        .collect()
}

struct RestrictedMode {
    file: File,
    saved: Option<Permissions>,
}

impl RestrictedMode {
    fn new(file: File, mode: u32) -> Self {
        let saved = file.metadata().unwrap().permissions();
        let restriction = Self {
            file,
            saved: Some(saved),
        };
        restriction
            .file
            .set_permissions(Permissions::from_mode(mode))
            .unwrap();
        assert_eq!(restriction.file.metadata().unwrap().mode() & 0o7777, mode);
        restriction
    }

    fn restore(&mut self) -> io::Result<()> {
        if let Some(saved) = &self.saved {
            self.file.set_permissions(saved.clone())?;
            let mode = self.file.metadata()?.mode() & 0o7777;
            if mode != saved.mode() & 0o7777 {
                return Err(io::Error::other(format!(
                    "permission restoration produced mode {mode:o}"
                )));
            }
            self.saved = None;
        }
        Ok(())
    }
}

impl Drop for RestrictedMode {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            if std::thread::panicking() {
                eprintln!("could not restore fixture permissions during unwind: {error}");
            } else {
                panic!("could not restore fixture permissions: {error}");
            }
        }
    }
}

struct Layout {
    dir: TempDir,
    repo: File,
    tools: File,
}

impl Layout {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let tools = repo.join("tools");
        fs::create_dir_all(tools.join("detour")).unwrap();
        fs::create_dir_all(dir.path().join("branch/tools")).unwrap();
        File::create(tools.join("plugin.py")).unwrap();
        Self {
            repo: File::open(repo).unwrap(),
            tools: File::open(tools).unwrap(),
            dir,
        }
    }
}
