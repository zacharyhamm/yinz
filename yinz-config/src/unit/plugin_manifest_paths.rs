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
use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, OsStr},
    fs::{self, File, Permissions},
    io,
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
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

fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap()
}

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

fn witness_stat(fd: RawFd, name: Option<&CStr>, flags: i32) -> Result<Metadata, i32> {
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    let status = match name {
        Some(name) => unsafe { libc::fstatat(fd, name.as_ptr(), stat.as_mut_ptr(), flags) },
        None => unsafe { libc::fstat(fd, stat.as_mut_ptr()) },
    };
    if status != 0 {
        return Err(errno());
    }
    let stat = unsafe { stat.assume_init() };
    Ok(Metadata {
        file_type: stat.st_mode & libc::S_IFMT,
        device: stat.st_dev,
        inode: stat.st_ino,
        attachment: audit::attachment(fd, name, flags, stat.st_mode & libc::S_IFMT),
    })
}

fn held(fd: RawFd) -> Metadata {
    witness_stat(fd, None, 0).unwrap()
}

fn open_at(fd: RawFd, name: &CStr, flags: i32) -> Result<OwnedFd, i32> {
    let result = unsafe { libc::openat(fd, name.as_ptr(), flags) };
    if result < 0 {
        return Err(errno());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(result) })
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
    fn limits() -> io::Result<libc::rlimit> {
        let mut limits = MaybeUninit::<libc::rlimit>::uninit();
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, limits.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { limits.assume_init() })
    }

    fn cap(mut limits: libc::rlimit, ceiling: libc::rlim_t) -> io::Result<Self> {
        limits.rlim_cur = limits.rlim_max.min(ceiling);
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limits) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            limit: limits.rlim_cur as RawFd,
        })
    }

    fn capped() -> Self {
        let census = Self::cap(Self::limits().unwrap(), 64).unwrap();
        assert!(census.inventory().len() + FD_CEILING + CALLER_HEADROOM < census.limit as usize);
        census
    }

    fn inventory(&self) -> Inventory {
        (0..self.limit)
            .filter_map(|fd| {
                if unsafe { libc::fcntl(fd, libc::F_GETFD) } == -1 {
                    assert_eq!(errno(), libc::EBADF);
                    None
                } else {
                    Some((fd, held(fd)))
                }
            })
            .collect()
    }

    fn restored(&self, baseline: &Inventory, released: &[RawFd]) {
        for fd in released {
            assert_eq!(
                unsafe { libc::fcntl(*fd, libc::F_GETFD) },
                -1,
                "descriptor {fd} is still live"
            );
            assert_eq!(errno(), libc::EBADF);
        }
        assert_eq!(&self.inventory(), baseline);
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
