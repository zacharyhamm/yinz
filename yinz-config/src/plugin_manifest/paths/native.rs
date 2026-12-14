//! One syscall per dispatch. The caller owns retry policy and work accounting.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MountIdKind {
    Ordinary,
    Unique,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NativeAttachment {
    Mount {
        kind: MountIdKind,
        id: u64,
    },
    /// Darwin held directory, in native fsid_t word order.
    Filesystem([i32; 2]),
    /// Common object only, as with a Darwin name or a partial Linux observation.
    Object,
    /// A successful Linux whole-operand fstatat after statx failed.
    StatxUnavailable {
        errno: i32,
    },
}

/// Successful statx with at least one required field missing. Device numbers
/// are unconditional in the Linux ABI. A missing mount requires both bits absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartialStatx {
    pub mask: u32,
    pub file_type: Option<libc::mode_t>,
    pub device: libc::dev_t,
    pub inode: Option<u64>,
    pub mount: Option<(MountIdKind, u64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeSelection {
    Complete(NativePathMetadata),
    Partial(PartialStatx),
}

impl NativeSelection {
    pub fn file_type(self) -> Option<libc::mode_t> {
        match self {
            Self::Complete(m) => Some(m.file_type),
            Self::Partial(p) => p.file_type,
        }
    }

    pub fn metadata(self) -> Option<NativePathMetadata> {
        match self {
            Self::Complete(m) => Some(m),
            Self::Partial(p) => Some(NativePathMetadata {
                file_type: p.file_type?,
                device: p.device,
                inode: p.inode?,
                attachment: NativeAttachment::Object,
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeOperation {
    Statx,
    Fstatat,
    Fstat,
    Fstatfs,
    Fpathconf,
    OpenAt,
    ScopedOpen,
    Readlinkat,
    QualificationOpen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceGap {
    Partial(PartialStatx),
    StatxUnavailable { errno: i32 },
    MissingFilesystem,
    Incomparable,
}

pub(super) type ObjectKey = (libc::mode_t, libc::dev_t, u64);

impl NativePathMetadata {
    pub(in super::super) fn object(self) -> ObjectKey {
        (self.file_type, self.device, self.inode)
    }

    // Named Darwin objects have no filesystem observation. Two held
    // observations must independently supply and agree on both words.
    pub(in super::super) fn agrees(self, other: Self) -> Result<bool, EvidenceGap> {
        use NativeAttachment::*;
        let same_attachment = match (self.attachment, other.attachment) {
            (Mount { kind: a, id: x }, Mount { kind: b, id: y }) if a == b => x == y,
            (Filesystem(a), Filesystem(b)) => a == b,
            (Object, Object | Filesystem(_)) | (Filesystem(_), Object) => true,
            (StatxUnavailable { errno }, _) | (_, StatxUnavailable { errno }) => {
                return Err(EvidenceGap::StatxUnavailable { errno })
            },
            _ => return Err(EvidenceGap::Incomparable),
        };
        Ok(same_attachment && self.object() == other.object())
    }
}

/// Result of querying the live parent. No default is substituted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestNameLimit {
    Bytes(usize),
    Indeterminate,
    Failed(i32),
    Unusable(libc::c_long),
}

impl Call<'_> {
    pub(in super::super) fn operation(self) -> NativeOperation {
        use NativeOperation::*;
        match self {
            Self::Liveness => Fstat,
            Self::NameMax => Fpathconf,
            #[cfg(target_os = "linux")]
            Self::StatAt { .. } | Self::Stat => Statx,
            #[cfg(target_os = "linux")]
            Self::Fallback(_) => Fstatat,
            #[cfg(target_os = "macos")]
            Self::StatAt { .. } => Fstatat,
            #[cfg(target_os = "macos")]
            Self::Stat => Fstat,
            #[cfg(target_os = "macos")]
            Self::Filesystem => Fstatfs,
            Self::OpenAt { .. } => OpenAt,
            Self::Scoped(_) => ScopedOpen,
            Self::ReadLink { .. } => Readlinkat,
            #[cfg(target_os = "linux")]
            Self::Qualify(_) => QualificationOpen,
            #[cfg(target_os = "linux")]
            Self::FilesystemType => Fstatfs,
        }
    }
}

pub(in super::super) fn unsupported(errno: i32) -> bool {
    #[cfg(target_os = "macos")]
    if errno == libc::ENOTSUP {
        return true;
    }
    matches!(errno, libc::ENOSYS | libc::EOPNOTSUPP | libc::EINVAL)
}

// Capture errno before any test instrumentation can disturb it.
fn checked_return(raw: i32) -> Result<i32, i32> {
    let result = if raw < 0 { Err(errno()) } else { Ok(raw) };
    #[cfg(test)]
    audit::returned(raw, result.err());
    result
}

#[cfg(target_os = "linux")]
fn statx(fd: RawFd, name: &CStr, flags: i32) -> NativeResult {
    // STATX_MNT_ID_UNIQUE is newer than the pinned libc constants.
    const UNIQUE: u32 = 0x4000;
    const REQUEST: u32 = libc::STATX_TYPE | libc::STATX_INO | libc::STATX_MNT_ID | UNIQUE;
    let mask = REQUEST;
    #[cfg(test)]
    let mask = audit::request_mask(fd, name, flags, mask)?;
    #[cfg(test)]
    audit::statx_request(fd, name, flags, mask);
    // SAFETY: statx is a plain C output buffer. Zero unreported fields and
    // padding. Call the syscall directly to avoid libc's ENOSYS emulation.
    let mut st: libc::statx = unsafe { std::mem::zeroed() };
    checked_return(unsafe {
        libc::syscall(libc::SYS_statx, fd, name.as_ptr(), flags, mask, &mut st)
    } as i32)?;
    #[cfg(test)]
    audit::statx(&mut st);
    let mask = st.stx_mask;
    let mount = if mask & UNIQUE != 0 {
        Some((MountIdKind::Unique, st.stx_mnt_id))
    } else if mask & libc::STATX_MNT_ID != 0 {
        Some((MountIdKind::Ordinary, st.stx_mnt_id))
    } else {
        None
    };
    let device = libc::makedev(st.stx_dev_major, st.stx_dev_minor);
    let file_type =
        (mask & libc::STATX_TYPE != 0).then(|| libc::mode_t::from(st.stx_mode) & libc::S_IFMT);
    let inode = if mask & libc::STATX_INO != 0 {
        Some(st.stx_ino)
    } else {
        None
    };
    match (file_type, inode, mount) {
        (Some(file_type), Some(inode), Some((kind, id))) => {
            Ok(Reply::Metadata(NativePathMetadata {
                file_type,
                device,
                inode,
                attachment: NativeAttachment::Mount { kind, id },
            }))
        },
        _ => Ok(Reply::Partial(PartialStatx {
            mask,
            file_type,
            device,
            inode,
            mount,
        })),
    }
}

#[cfg(target_os = "macos")]
fn filesystem(fd: RawFd) -> NativeResult {
    let mut stat = MaybeUninit::<libc::statfs>::zeroed();
    #[cfg(test)]
    let fd = audit::filesystem_fd(fd);
    // SAFETY: fstatfs writes into a full sized statfs. Darwin fsid_t
    // is a C struct containing int32_t val[2], private in libc. Copy only
    // this initialized field by value. transmute enforces equal sizes.
    if unsafe { libc::fstatfs(fd, stat.as_mut_ptr()) } < 0 {
        return Err(errno());
    }
    let words = unsafe { std::mem::transmute::<libc::fsid_t, [i32; 2]>((*stat.as_ptr()).f_fsid) };
    #[cfg(test)]
    let words = audit::filesystem(words);
    #[cfg(not(test))]
    let words = Some(words);
    Ok(Reply::Filesystem(words))
}

fn open(fd: RawFd, name: &CStr, flags: i32, scoped: bool) -> NativeResult {
    #[cfg(target_os = "linux")]
    let raw = if scoped {
        // SAFETY: a zeroed open_how has mode zero and no unknown flags.
        let mut how: libc::open_how = unsafe { std::mem::zeroed() };
        how.flags = flags as u64;
        how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS;
        #[cfg(test)]
        audit::scoped(fd, name, how.flags, how.resolve)?;
        unsafe {
            libc::syscall(
                libc::SYS_openat2,
                fd,
                name.as_ptr(),
                &how,
                size_of_val(&how),
            ) as RawFd
        }
    } else {
        // SAFETY: names are terminated and no creation flags are used.
        unsafe { libc::openat(fd, name.as_ptr(), flags, 0u32) }
    };
    #[cfg(target_os = "macos")]
    let raw = {
        let flags = if scoped {
            flags | libc::O_NOFOLLOW_ANY
        } else {
            flags
        };
        #[cfg(test)]
        if scoped {
            audit::scoped(fd, name, flags as u64, 0)?;
        }
        // SAFETY: as above.
        unsafe { libc::openat(fd, name.as_ptr(), flags, 0u32) }
    };
    if raw < 0 {
        return Err(errno());
    }
    // SAFETY: a successful open transfers the new directory fd to us.
    Ok(Reply::Directory(unsafe { OwnedFd::from_raw_fd(raw) }))
}

// POSIX distinguishes an indeterminate limit from failure only via errno.
pub(in super::super) fn name_limit(query: impl FnOnce() -> libc::c_long) -> ManifestNameLimit {
    let slot = validation::errno_slot();
    // SAFETY: this thread owns its errno slot. No tracing or other calls
    // intervene between the query and the capture.
    let (value, saved) = unsafe {
        *slot = 0;
        let value = query();
        (value, *slot)
    };
    match value {
        -1 if saved == 0 => ManifestNameLimit::Indeterminate,
        -1 => ManifestNameLimit::Failed(saved),
        1.. => ManifestNameLimit::Bytes(value as usize),
        _ => ManifestNameLimit::Unusable(value),
    }
}

pub(in super::super) fn dispatch(request: Request<'_>) -> NativeResult {
    let fd = request.fd;
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    let stat_at = |name: &CStr, flags, out| {
        #[cfg(test)]
        audit::fstatat_request(fd, name, flags);
        // SAFETY: name is terminated and out points to the stat buffer below.
        unsafe { libc::fstatat(fd, name.as_ptr(), out, flags) }
    };
    let status = match request.call {
        Call::NameMax => {
            // SAFETY: the cursor owns or borrows fd through this call.
            return Ok(Reply::NameMax(name_limit(|| unsafe {
                libc::fpathconf(fd, libc::_PC_NAME_MAX)
            })));
        },
        // SAFETY: fstat writes the whole stat buffer on success.
        Call::Liveness => unsafe { libc::fstat(fd, stat.as_mut_ptr()) },
        Call::OpenAt { name, flags } => return open(fd, name, flags, false),
        Call::Scoped(name) => return open(fd, name, SEARCH_FLAGS, true),
        Call::ReadLink { name, capacity } => {
            let mut bytes = vec![0u8; capacity];
            // SAFETY: the single name is terminated and the prepaid buffer is
            // writable for capacity bytes. readlinkat does not append a NUL.
            let count =
                unsafe { libc::readlinkat(fd, name.as_ptr(), bytes.as_mut_ptr().cast(), capacity) };
            if count < 0 {
                return Err(errno());
            }
            bytes.truncate(count as usize);
            #[cfg(test)]
            audit::link_read(fd, name, capacity, &bytes);
            return Ok(Reply::Link(ManifestLinkTarget(Arc::new(bytes))));
        },
        #[cfg(target_os = "linux")]
        Call::FilesystemType => {
            let mut fs = MaybeUninit::<libc::statfs>::uninit();
            // SAFETY: the caller holds fd and fstatfs initializes fs on success.
            unsafe {
                checked_return(libc::fstatfs(fd, fs.as_mut_ptr()))?;
                // libc exposes f_type as unsigned on musl.
                return Ok(Reply::FilesystemType(fs.assume_init().f_type as _));
            }
        },
        #[cfg(target_os = "linux")]
        Call::Qualify(name) => {
            // SAFETY: use the kernel ABI size and zero all reserved fields.
            let mut how: libc::open_how = unsafe { std::mem::zeroed() };
            how.flags = (libc::O_PATH | libc::O_CLOEXEC) as u64;
            how.resolve = libc::RESOLVE_NO_MAGICLINKS;
            let size = size_of_val(&how);
            #[cfg(test)]
            audit::qualification(fd, name, &how, size)?;
            // SAFETY: the original operand and how remain live through openat2.
            let raw =
                unsafe { libc::syscall(libc::SYS_openat2, fd, name.as_ptr(), &how, size) as RawFd };
            checked_return(raw)?;
            // SAFETY: successful openat2 returns a fresh owned descriptor.
            return Ok(Reply::Qualified(unsafe { OwnedFd::from_raw_fd(raw) }));
        },
        #[cfg(target_os = "linux")]
        Call::StatAt { name, flags } => return statx(fd, name, flags),
        #[cfg(target_os = "linux")]
        Call::Stat => return statx(fd, c"", libc::AT_EMPTY_PATH),
        #[cfg(target_os = "linux")]
        Call::Fallback(name) => stat_at(name, 0, stat.as_mut_ptr()),
        #[cfg(target_os = "macos")]
        Call::Filesystem => return filesystem(fd),
        #[cfg(target_os = "macos")]
        Call::StatAt { name, flags } => stat_at(name, flags, stat.as_mut_ptr()),
        #[cfg(target_os = "macos")]
        Call::Stat => unsafe { libc::fstat(fd, stat.as_mut_ptr()) },
    };
    checked_return(status)?;
    // SAFETY: fstatat or fstat initialized the buffer.
    let stat = unsafe { stat.assume_init() };
    if request.call == Call::Liveness {
        return Ok(Reply::Liveness(
            NativePathMetadata {
                file_type: stat.st_mode & libc::S_IFMT,
                device: stat.st_dev,
                inode: stat.st_ino,
                attachment: NativeAttachment::Object,
            },
            stat.st_nlink,
        ));
    }
    Ok(Reply::Metadata(NativePathMetadata {
        file_type: stat.st_mode & libc::S_IFMT,
        device: stat.st_dev,
        inode: stat.st_ino,
        #[cfg(target_os = "macos")]
        attachment: NativeAttachment::Object,
        #[cfg(target_os = "linux")]
        attachment: NativeAttachment::StatxUnavailable {
            errno: libc::ENOSYS,
        },
    }))
}

/// A failure belongs to one paid attempt. Exhaustion happens before dispatch.
/// A successful fstat survives failure of the subsequent filesystem query.
pub(super) struct Failure {
    pub statx_errno: Option<i32>,
    pub operation: NativeOperation,
    pub cause: Cause,
    pub observed: Option<NativePathMetadata>,
}

pub(super) enum Cause {
    Io(i32),
    #[cfg(target_os = "macos")]
    Gap(EvidenceGap),
    Exhausted,
}

pub(super) fn acquire(
    request: Request<'_>,
    mut attempt: impl FnMut(Request<'_>) -> Option<NativeResult>,
) -> Result<Reply, Failure> {
    let mut run = |r: Request<'_>, observed| {
        let failure = |cause| Failure {
            statx_errno: None,
            operation: r.call.operation(),
            cause,
            observed,
        };
        attempt(r)
            .ok_or_else(|| failure(Cause::Exhausted))?
            .map_err(|errno| failure(Cause::Io(errno)))
    };
    let result = run(request, None);
    #[cfg(target_os = "linux")]
    if let Call::StatAt { name, flags: 0 } = request.call
        && matches!(
            result,
            Err(Failure {
                cause: Cause::Io(libc::ENOSYS),
                ..
            })
        )
    {
        return run(
            Request {
                call: Call::Fallback(name),
                ..request
            },
            None,
        )
        .map_err(|failure| Failure {
            statx_errno: Some(libc::ENOSYS),
            ..failure
        });
    }
    #[cfg(target_os = "macos")]
    if let Call::Stat = request.call
        && let Ok(Reply::Metadata(mut object)) = result
    {
        let supplemental = Request {
            call: Call::Filesystem,
            ..request
        };
        let Reply::Filesystem(words) = run(supplemental, Some(object))? else {
            unreachable!()
        };
        object.attachment = NativeAttachment::Filesystem(words.ok_or(Failure {
            statx_errno: None,
            operation: NativeOperation::Fstatfs,
            cause: Cause::Gap(EvidenceGap::MissingFilesystem),
            observed: Some(object),
        })?);
        return Ok(Reply::Metadata(object));
    }
    result
}

/// Query the opened companion with the same attachment evidence as path validation.
pub(in super::super) fn held_file(
    fd: std::os::fd::BorrowedFd<'_>,
) -> std::io::Result<NativePathMetadata> {
    use std::io::Error;
    let request = Request {
        fd: fd.as_raw_fd(),
        call: Call::Stat,
        phase: None,
    };
    let reply =
        acquire(request, |request| Some(dispatch(request))).map_err(|failure| {
            match failure.cause {
                Cause::Io(errno) => Error::from_raw_os_error(errno),
                #[cfg(target_os = "macos")]
                Cause::Gap(gap) => Error::other(format!("missing filesystem evidence: {gap:?}")),
                Cause::Exhausted => unreachable!("always dispatch"),
            }
        })?;
    reply
        .selection()
        .required()
        .map_err(|gap| Error::other(format!("missing file identity: {gap:?}")))
}
