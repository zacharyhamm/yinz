//! Independent native witnesses for directory binding and reader fixtures.
#[cfg(target_os = "linux")]
use super::super::paths::native::PartialStatx;
use super::*;
use NativeAttachment::*;

#[cfg(target_os = "linux")]
pub(super) const DUAL: u32 = 0x5101;
#[cfg(target_os = "linux")]
pub(super) fn probe(
    fd: BorrowedFd<'_>,
    name: &CStr,
    flags: i32,
    mask: u32,
) -> Result<libc::statx, i32> {
    yinz_sys::linux::statx(fd, name, flags, mask).map_err(|e| e.raw_os_error().unwrap())
}

#[cfg(target_os = "linux")]
pub(super) fn mount(st: &libc::statx) -> Option<(MountIdKind, u64)> {
    match st.stx_mask & 0x5000 {
        0 => None,
        0x1000 => Some((MountIdKind::Ordinary, st.stx_mnt_id)),
        _ => Some((MountIdKind::Unique, st.stx_mnt_id)),
    }
}

pub(super) fn path_attachment(path: &Path, flags: i32) -> NativeAttachment {
    let name = cstr(path.as_os_str().as_bytes());
    attachment(
        nix::fcntl::AT_FDCWD,
        Some(&name),
        flags,
        fs::symlink_metadata(path).unwrap().mode() as libc::mode_t & libc::S_IFMT,
    )
}

#[cfg(target_os = "linux")]
pub(super) fn attachment(
    fd: BorrowedFd<'_>,
    name: Option<&CStr>,
    flags: i32,
    _kind: libc::mode_t,
) -> NativeAttachment {
    let (name, flags) = name.map_or((c"", libc::AT_EMPTY_PATH), |n| (n, flags));
    match probe(fd, name, flags, DUAL) {
        Ok(st) => mount(&st).map_or(Object, |(kind, id)| Mount { kind, id }),
        Err(libc::ENOSYS) => StatxUnavailable {
            errno: libc::ENOSYS,
        },
        Err(_) => Object,
    }
}

#[cfg(target_os = "macos")]
pub(super) fn attachment(
    fd: BorrowedFd<'_>,
    name: Option<&CStr>,
    flags: i32,
    kind: libc::mode_t,
) -> NativeAttachment {
    if kind != libc::S_IFDIR {
        return Object;
    }
    let opened = name.map(|name| {
        let search = if flags == 0 {
            SEARCH & !libc::O_NOFOLLOW
        } else {
            SEARCH
        };
        open_at(fd, name, search).unwrap()
    });
    let directory = opened.as_ref().map_or(fd, AsFd::as_fd);
    yinz_sys::macos::filesystem_id(directory).map_or(Object, Filesystem)
}

#[cfg(target_os = "linux")]
fn partial(raw: &libc::statx, mask: u32) -> PartialStatx {
    PartialStatx {
        mask,
        file_type: (mask & 1 != 0).then_some(u32::from(raw.stx_mode) & libc::S_IFMT),
        device: libc::makedev(raw.stx_dev_major, raw.stx_dev_minor),
        inode: (mask & 0x100 != 0).then_some(raw.stx_ino),
        mount: if mask & 0x5000 != 0 { mount(raw) } else { None },
    }
}

// Match the held directory observation independently of the reader.
pub(in super::super) fn held_attachment_gap(base: &File) -> Option<String> {
    let fd = base.as_fd();
    #[cfg(target_os = "linux")]
    match probe(fd, c"", libc::AT_EMPTY_PATH, DUAL) {
        Ok(st) if st.stx_mask & 0x101 == 0x101 && mount(&st).is_some() => None,
        Ok(st) => Some(format!(
            "identity unavailable (Partial({:?}))",
            partial(&st, st.stx_mask)
        )),
        Err(errno) => {
            assert!(matches!(
                errno,
                libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP | libc::EPERM | libc::EACCES
            ));
            Some(format!(
                "unavailable (Statx: {})",
                std::io::Error::from_raw_os_error(errno)
            ))
        },
    }
    #[cfg(target_os = "macos")]
    yinz_sys::macos::filesystem_id(fd)
        .err()
        .map(|error| format!("unavailable (Fstatfs: {error})"))
}
