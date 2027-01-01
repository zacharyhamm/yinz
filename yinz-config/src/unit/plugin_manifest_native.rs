//! Independent native witnesses for directory binding and reader fixtures.
#[cfg(target_os = "linux")]
use super::super::paths::native::PartialStatx;
use super::*;
use NativeAttachment::*;

#[cfg(target_os = "linux")]
pub(super) const DUAL: u32 = 0x5101;
#[cfg(target_os = "linux")]
pub(super) fn probe(fd: RawFd, name: &CStr, flags: i32, mask: u32) -> Result<libc::statx, i32> {
    let mut st: libc::statx = unsafe { std::mem::zeroed() };
    if unsafe { libc::syscall(libc::SYS_statx, fd, name.as_ptr(), flags, mask, &mut st) } != 0 {
        Err(errno())
    } else {
        Ok(st)
    }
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
        libc::AT_FDCWD,
        Some(&name),
        flags,
        fs::symlink_metadata(path).unwrap().mode() as libc::mode_t & libc::S_IFMT,
    )
}

#[cfg(target_os = "linux")]
pub(super) fn attachment(
    fd: RawFd,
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
    fd: RawFd,
    name: Option<&CStr>,
    flags: i32,
    kind: libc::mode_t,
) -> NativeAttachment {
    if kind != libc::S_IFDIR {
        return Object;
    }
    let mut stat = MaybeUninit::<libc::statfs>::zeroed();
    let rc = match name {
        None => unsafe { libc::fstatfs(fd, stat.as_mut_ptr()) },
        Some(n) if fd == libc::AT_FDCWD => unsafe { libc::statfs(n.as_ptr(), stat.as_mut_ptr()) },
        Some(n) => {
            let search = if flags == 0 {
                SEARCH & !libc::O_NOFOLLOW
            } else {
                SEARCH
            };
            return held(open_at(fd, n, search).unwrap().as_raw_fd()).attachment;
        },
    };
    if rc != 0 {
        return Object;
    }
    Filesystem(unsafe {
        std::ptr::read(std::ptr::addr_of!((*stat.as_ptr()).f_fsid).cast::<[i32; 2]>())
    })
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
    let fd = base.as_raw_fd();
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
    {
        let mut buf = MaybeUninit::<libc::statfs>::zeroed();
        // SAFETY: the descriptor and output buffer are live.
        (unsafe { libc::fstatfs(fd, buf.as_mut_ptr()) } < 0)
            .then(|| format!("unavailable (Fstatfs: {})", std::io::Error::last_os_error()))
    }
}
