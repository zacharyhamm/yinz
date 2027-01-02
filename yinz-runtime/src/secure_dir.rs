use nix::fcntl::{openat, readlinkat, AtFlags, OFlag};
use nix::sys::stat::{fstatat, mkdirat, Mode};
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions, Permissions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path};

#[cfg(target_os = "linux")]
const ANCESTOR_ACCESS: libc::c_int = libc::O_PATH;
#[cfg(target_os = "macos")]
const ANCESTOR_ACCESS: libc::c_int = libc::O_SEARCH;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const ANCESTOR_ACCESS: libc::c_int = libc::O_RDONLY;
const DIRECTORY_FLAGS: libc::c_int = libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

pub(super) fn ensure(path: &Path) -> io::Result<()> {
    let absolute = std::path::absolute(path)?;
    let mut pending: VecDeque<_> = absolute
        .components()
        .map(|part| part.as_os_str().to_owned())
        .collect();
    let root = OpenOptions::new()
        .read(true)
        .custom_flags(ANCESTOR_ACCESS | DIRECTORY_FLAGS)
        .open("/")?;
    let mut directory = root.try_clone()?;
    let uid = nix::unistd::geteuid().as_raw();
    #[cfg(target_os = "linux")]
    let unmapped_uid = unmapped_ancestor_uid();
    #[cfg(not(target_os = "linux"))]
    let unmapped_uid = None;
    let mut links = 0;
    while let Some(part) = pending.pop_front() {
        if part == "/" {
            directory = root.try_clone()?;
            validate(&directory, uid, unmapped_uid, false)?;
            continue;
        }
        if part == "." {
            continue;
        }
        let last = pending.is_empty();
        if last && part == ".." {
            return Err(io::Error::other("private directory must have a final name"));
        }
        let mut opened = open_directory(&directory, &part, last);
        if opened
            .as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            match mkdirat(&directory, part.as_os_str(), Mode::S_IRWXU) {
                Ok(()) | Err(nix::errno::Errno::EEXIST) => {},
                Err(error) => return Err(error.into()),
            }
            opened = open_directory(&directory, &part, last);
        }
        let child = match opened {
            Ok(child) => child,
            Err(error) if !last => {
                // Trusted aliases (including macOS /tmp and /var) still traverse checked targets.
                let Ok(metadata) =
                    fstatat(&directory, part.as_os_str(), AtFlags::AT_SYMLINK_NOFOLLOW)
                else {
                    return Err(error);
                };
                if metadata.st_mode & libc::S_IFMT != libc::S_IFLNK
                    || !trusted_ancestor_owner(metadata.st_uid, uid, unmapped_uid)
                {
                    return Err(error);
                }
                links += 1;
                if links > 40 {
                    return Err(io::Error::other("too many directory symlinks"));
                }
                let target: OsString = readlinkat(&directory, part.as_os_str())?;
                for component in Path::new(&target).components().rev() {
                    if component != Component::CurDir {
                        pending.push_front(component.as_os_str().to_owned());
                    }
                }
                continue;
            },
            Err(error) => return Err(error),
        };
        let metadata = validate(&child, uid, unmapped_uid, last)?;
        if last {
            if metadata.mode() & 0o7777 != 0o700 {
                child.set_permissions(Permissions::from_mode(0o700))?;
            }
            return Ok(());
        }
        directory = child;
    }
    Err(io::Error::other("private directory must have a final name"))
}

fn open_directory(parent: &File, name: &OsStr, last: bool) -> io::Result<File> {
    // Only the final directory needs a descriptor that supports fchmod.
    let access = if last {
        libc::O_RDONLY
    } else {
        ANCESTOR_ACCESS
    };
    // nix has no name for O_SEARCH.
    let flags = OFlag::from_bits_retain(access | DIRECTORY_FLAGS);
    Ok(openat(parent, name, flags, Mode::empty())?.into())
}

#[cfg(target_os = "linux")]
fn unmapped_ancestor_uid() -> Option<u32> {
    // A multithreaded process cannot change user namespaces, so read the mapping once.
    static UNMAPPED: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *UNMAPPED.get_or_init(|| {
        let uid_map = std::fs::read_to_string("/proc/self/uid_map").ok()?;
        let overflow_uid = std::fs::read_to_string("/proc/sys/kernel/overflowuid").ok()?;
        namespace_overflow_uid(&uid_map, &overflow_uid)
    })
}

#[cfg(target_os = "linux")]
fn namespace_overflow_uid(uid_map: &str, overflow_uid: &str) -> Option<u32> {
    let overflow_uid = overflow_uid.trim().parse::<u32>().ok()?;
    let mut remapped = false;
    for line in uid_map.lines() {
        let mut fields = line.split_whitespace();
        let inside = fields.next()?.parse::<u32>().ok()?;
        let outside = fields.next()?.parse::<u32>().ok()?;
        let count = fields.next()?.parse::<u32>().ok()?;
        let end = inside.checked_add(count)?;
        outside.checked_add(count)?;
        if fields.next().is_some() || count == 0 || (inside..end).contains(&overflow_uid) {
            return None;
        }
        remapped |= inside != outside;
    }
    remapped.then_some(overflow_uid)
}

fn trusted_ancestor_owner(owner: u32, uid: u32, unmapped_uid: Option<u32>) -> bool {
    // Unmapped ancestors rely on the sandbox boundary: their host owners are indistinguishable.
    owner == uid || owner == 0 || Some(owner) == unmapped_uid
}

// Directories the caller owns are under the caller's control: ancestors such as $HOME keep
// their mode, and the final directory is chmodded to 0700 by the caller.
fn validate(
    directory: &File,
    uid: u32,
    unmapped_uid: Option<u32>,
    last: bool,
) -> io::Result<std::fs::Metadata> {
    let metadata = directory.metadata()?;
    let owned = metadata.uid() == uid;
    let trusted_owner =
        owned || (!last && trusted_ancestor_owner(metadata.uid(), uid, unmapped_uid));
    let sticky_ancestor = !last && metadata.mode() & 0o1000 != 0;
    if !trusted_owner || (metadata.mode() & 0o022 != 0 && !sticky_ancestor && !owned) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "directory must have a trusted owner and no group/other write access",
        ));
    }
    Ok(metadata)
}

#[cfg(test)]
#[path = "unit/secure_dir_tests.rs"]
mod tests;
