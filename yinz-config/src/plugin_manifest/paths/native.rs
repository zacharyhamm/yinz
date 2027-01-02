//! One syscall per dispatch. The caller owns retry policy and work accounting.
use super::*;

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MountIdKind {
    Ordinary,
    Unique,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NativeAttachment {
    #[cfg(target_os = "linux")]
    Mount { kind: MountIdKind, id: u64 },
    /// Darwin held directory, in native fsid_t word order.
    #[cfg(target_os = "macos")]
    Filesystem([i32; 2]),
    /// Common object only, as with a Darwin name or a partial Linux observation.
    Object,
    /// A successful Linux whole-operand fstatat after statx failed.
    #[cfg(target_os = "linux")]
    StatxUnavailable { errno: i32 },
}

#[cfg(target_os = "linux")]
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
    #[cfg(target_os = "linux")]
    Partial(PartialStatx),
}

#[cfg(test)]
impl NativeSelection {
    pub fn metadata(self) -> Option<NativePathMetadata> {
        match self {
            Self::Complete(m) => Some(m),
            #[cfg(target_os = "linux")]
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
    #[cfg(target_os = "linux")]
    Statx,
    Fstatat,
    Fstat,
    #[cfg(target_os = "macos")]
    Fstatfs,
    OpenAt,
    #[cfg(target_os = "linux")]
    Readlinkat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceGap {
    #[cfg(target_os = "linux")]
    Partial(PartialStatx),
    #[cfg(target_os = "linux")]
    StatxUnavailable { errno: i32 },
    #[cfg(target_os = "macos")]
    MissingFilesystem,
    #[cfg(target_os = "linux")]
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
            #[cfg(target_os = "linux")]
            (Mount { kind: a, id: x }, Mount { kind: b, id: y }) if a == b => x == y,
            #[cfg(target_os = "macos")]
            (Filesystem(a), Filesystem(b)) => a == b,
            (Object, Object) => true,
            #[cfg(target_os = "macos")]
            (Object, Filesystem(_)) | (Filesystem(_), Object) => true,
            #[cfg(target_os = "linux")]
            (StatxUnavailable { errno }, _) | (_, StatxUnavailable { errno }) => {
                return Err(EvidenceGap::StatxUnavailable { errno })
            },
            #[cfg(target_os = "linux")]
            _ => return Err(EvidenceGap::Incomparable),
        };
        Ok(same_attachment && self.object() == other.object())
    }
}

impl Call<'_> {
    pub(in super::super) fn operation(self) -> NativeOperation {
        use NativeOperation::*;
        match self {
            Self::Liveness => Fstat,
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
            #[cfg(target_os = "linux")]
            Self::ReadLink { .. } => Readlinkat,
        }
    }
}

#[cfg(target_os = "linux")]
fn statx(fd: BorrowedFd<'_>, name: &CStr, flags: i32) -> NativeResult {
    // STATX_MNT_ID_UNIQUE is newer than the pinned libc constants.
    const UNIQUE: u32 = 0x4000;
    const REQUEST: u32 = libc::STATX_TYPE | libc::STATX_INO | libc::STATX_MNT_ID | UNIQUE;
    let st = yinz_sys::linux::statx(fd, name, flags, REQUEST)
        .map_err(|error| error.raw_os_error().expect("native error has an errno"))?;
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

pub(in super::super) fn dispatch(request: Request<'_>) -> NativeResult {
    use nix::{
        fcntl::{openat, AtFlags, OFlag},
        sys::stat::{fstat, fstatat, Mode},
    };
    let fd = request.fd;
    let stat = match request.call {
        Call::Liveness => fstat(fd),
        Call::OpenAt { name, flags } => {
            let flags = OFlag::from_bits_retain(flags);
            return openat(fd, name, flags, Mode::empty())
                .map(Reply::Directory)
                .map_err(errno);
        },
        #[cfg(target_os = "linux")]
        Call::ReadLink { name, capacity } => {
            let mut bytes = Vec::with_capacity(capacity);
            rustix::fs::readlinkat_raw(fd, name, rustix::buffer::spare_capacity(&mut bytes))
                .map_err(rustix::io::Errno::raw_os_error)?;
            return Ok(Reply::Link(ManifestLinkTarget(std::sync::Arc::new(bytes))));
        },
        #[cfg(target_os = "linux")]
        Call::StatAt { name, flags } => return statx(fd, name, flags),
        #[cfg(target_os = "linux")]
        Call::Stat => return statx(fd, c"", libc::AT_EMPTY_PATH),
        #[cfg(target_os = "linux")]
        Call::Fallback(name) => fstatat(fd, name, AtFlags::empty()),
        #[cfg(target_os = "macos")]
        Call::Filesystem => {
            return yinz_sys::macos::filesystem_id(fd)
                .map(|words| Reply::Filesystem(Some(words)))
                .map_err(|error| error.raw_os_error().expect("native error has an errno"))
        },
        #[cfg(target_os = "macos")]
        Call::StatAt { name, flags } => fstatat(fd, name, AtFlags::from_bits_retain(flags)),
        #[cfg(target_os = "macos")]
        Call::Stat => fstat(fd),
    }
    .map_err(errno)?;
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

pub(in super::super) fn provider_metadata(
    parent: BorrowedFd<'_>,
    name: &CStr,
) -> io::Result<NativePathMetadata> {
    file_metadata(parent, Call::StatAt { name, flags: 0 })
}

pub(in super::super) fn held_file(
    fd: std::os::fd::BorrowedFd<'_>,
) -> std::io::Result<NativePathMetadata> {
    file_metadata(fd, Call::Stat)
}

fn file_metadata(fd: BorrowedFd<'_>, call: Call<'_>) -> io::Result<NativePathMetadata> {
    use std::io::Error;
    let request = Request { fd, call };
    let reply =
        acquire(request, |request| Some(dispatch(request))).map_err(|failure| {
            match failure.cause {
                Cause::Io(errno) => Error::from_raw_os_error(errno),
                #[cfg(target_os = "macos")]
                Cause::Gap(_) => Error::other("cannot confirm provider filesystem"),
                Cause::Exhausted => unreachable!("always dispatch"),
            }
        })?;
    reply
        .selection()
        .required()
        .map_err(|_| Error::other("cannot confirm provider file identity"))
}
