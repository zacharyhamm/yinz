use std::{
    ffi::{CStr, CString},
    io,
    mem::MaybeUninit,
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
};

/// The declaration that supplied the operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestPathField {
    Command,
    Build,
    Entrypoint,
    AgentProvider,
}

/// A program lookup or a prepared, NUL-terminated native path.
#[derive(Debug, Clone, Copy)]
pub enum ManifestPathOperand<'a> {
    Lookup,
    Relative(&'a CStr),
}

/// Common native metadata observed by one stat operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativePathMetadata {
    pub file_type: libc::mode_t,
    pub device: libc::dev_t,
    pub inode: libc::ino_t,
}

/// A directory transition in the order it was encountered in the original operand.
#[derive(Debug, PartialEq, Eq)]
pub enum ManifestPathStep {
    Forward {
        name: CString,
        from: NativePathMetadata,
        named: NativePathMetadata,
        held: NativePathMetadata,
    },
    Parent {
        name: CString,
        from: NativePathMetadata,
        to: NativePathMetadata,
    },
}

/// The live directory in which discovery observed the terminal name or link.
#[derive(Debug)]
pub enum ManifestPathParent<'a> {
    BorrowedBase(BorrowedFd<'a>),
    OwnedReached(OwnedFd),
}

impl AsFd for ManifestPathParent<'_> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::BorrowedBase(fd) => *fd,
            Self::OwnedReached(fd) => fd.as_fd(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestPathLinkRole {
    Intermediate,
    Terminal,
}

/// The auxiliary native operation that failed after the original lookup succeeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestPathPhase {
    BaseHeldStat,
    ForwardNamedStat,
    ForwardSearchOpen,
    ForwardHeldStat,
    ParentSearchOpen,
    ParentHeldStat,
    TerminalNamedStat,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ManifestPathAuxiliaryError {
    Io {
        phase: ManifestPathPhase,
        component: Option<CString>,
        errno: i32,
    },
    ForwardDisagreement {
        component: CString,
        named: NativePathMetadata,
        held: NativePathMetadata,
    },
    TerminalDisagreement {
        component: CString,
        named: NativePathMetadata,
    },
}

#[derive(Debug)]
pub enum ManifestPathOutcome<'a> {
    Lookup,
    InvalidRelativeOperand,
    OriginalError {
        errno: i32,
    },
    Nonregular {
        initial_selection: NativePathMetadata,
    },
    Regular {
        initial_selection: NativePathMetadata,
        named: NativePathMetadata,
        name: CString,
        steps: Vec<ManifestPathStep>,
        parent: ManifestPathParent<'a>,
    },
    LinkHandoff {
        initial_selection: NativePathMetadata,
        named: NativePathMetadata,
        role: ManifestPathLinkRole,
        name: CString,
        steps: Vec<ManifestPathStep>,
        parent: ManifestPathParent<'a>,
    },
    AuxiliaryError {
        initial_selection: NativePathMetadata,
        error: ManifestPathAuxiliaryError,
    },
}

#[derive(Debug)]
pub struct ManifestPathDiscovery<'a> {
    pub field: ManifestPathField,
    pub outcome: ManifestPathOutcome<'a>,
}

/// Discover an existing declaration from the caller's held manifest-parent directory.
///
/// The caller prepares and retains the operand and owns the base descriptor. A lookup-only
/// program returns without examining the base or consulting PATH. An admitted path first goes
/// unchanged to a followed native metadata lookup. The result keeps the supplied field and
/// distinguishes that lookup's error or nonregular selection from subsequent observations.
/// Auxiliary errors preserve the original regular selection alongside their own evidence.
///
/// The ordered steps and one-name metadata carry native name bytes. The returned parent borrows
/// the exact base when discovery made no directory transition and owns the reached directory
/// otherwise. A link handoff stops at the first named link. These metadata tuples and live handles
/// describe point-in-time observations for later link traversal, containment and validation.
pub fn discover_manifest_path<'a>(
    field: ManifestPathField,
    manifest_parent: BorrowedFd<'a>,
    operand: ManifestPathOperand<'_>,
) -> ManifestPathDiscovery<'a> {
    discover_with(field, manifest_parent, operand, native_dispatch)
}

pub(super) fn discover_with<'a>(
    field: ManifestPathField,
    base: BorrowedFd<'a>,
    operand: ManifestPathOperand<'_>,
    mut dispatch: impl FnMut(Request<'_>) -> NativeResult,
) -> ManifestPathDiscovery<'a> {
    use ManifestPathOutcome::*;
    let outcome = match operand {
        ManifestPathOperand::Lookup => Lookup,
        ManifestPathOperand::Relative(path)
            if matches!(path.to_bytes().first(), None | Some(b'/')) =>
        {
            InvalidRelativeOperand
        },
        ManifestPathOperand::Relative(path) => {
            match dispatch(Request {
                fd: base.as_raw_fd(),
                phase: None,
                call: Call::StatAt {
                    name: path,
                    flags: 0,
                },
            })
            .map(Reply::metadata)
            {
                Err(errno) => OriginalError { errno },
                Ok(initial_selection) if initial_selection.file_type != libc::S_IFREG => {
                    Nonregular { initial_selection }
                },
                Ok(initial_selection) => walk(base, path, initial_selection, &mut dispatch)
                    .unwrap_or_else(|error| AuxiliaryError {
                        initial_selection,
                        error,
                    }),
            }
        },
    };
    ManifestPathDiscovery { field, outcome }
}

fn walk<'a>(
    base: BorrowedFd<'a>,
    path: &CStr,
    initial_selection: NativePathMetadata,
    dispatch: &mut impl FnMut(Request<'_>) -> NativeResult,
) -> Result<ManifestPathOutcome<'a>, ManifestPathAuxiliaryError> {
    use ManifestPathPhase::*;
    let mut parent = ManifestPathParent::BorrowedBase(base);
    let mut current = auxiliary(dispatch, base, BaseHeldStat, Call::Stat)
        .map_err(|error| error.with_component(None))?
        .metadata();
    let mut steps = Vec::new();

    let mut components = path.to_bytes().split(|byte| *byte == b'/');
    // A followed regular selection has an ordinary last component. Reserve it for the
    // terminal comparison and walk the preceding components in native order.
    let terminal = components.next_back().unwrap_or_default();
    for bytes in components.filter(|bytes| !matches!(*bytes, b"" | b".")) {
        let name = component_name(bytes);
        let from = current;
        if bytes == b".." {
            let (name, (reached, to)) = observe_component(name, |name| {
                reach(
                    dispatch,
                    parent.as_fd(),
                    name,
                    ParentSearchOpen,
                    ParentHeldStat,
                )
            })?;
            steps.push(ManifestPathStep::Parent { name, from, to });
            current = to;
            parent = ManifestPathParent::OwnedReached(reached);
            continue;
        }

        let (name, named) = observe_component(name, |name| {
            named_stat(dispatch, parent.as_fd(), name, ForwardNamedStat)
        })?;
        if named.file_type == libc::S_IFLNK {
            return Ok(ManifestPathOutcome::LinkHandoff {
                initial_selection,
                named,
                role: ManifestPathLinkRole::Intermediate,
                name,
                steps,
                parent,
            });
        }
        let (name, (reached, held)) = observe_component(name, |name| {
            reach(
                dispatch,
                parent.as_fd(),
                name,
                ForwardSearchOpen,
                ForwardHeldStat,
            )
        })?;
        if named != held || held.file_type != libc::S_IFDIR {
            return Err(ManifestPathAuxiliaryError::ForwardDisagreement {
                component: name,
                named,
                held,
            });
        }
        steps.push(ManifestPathStep::Forward {
            name,
            from,
            named,
            held,
        });
        current = held;
        parent = ManifestPathParent::OwnedReached(reached);
    }

    let (name, named) = observe_component(component_name(terminal), |name| {
        named_stat(dispatch, parent.as_fd(), name, TerminalNamedStat)
    })?;
    if named.file_type == libc::S_IFLNK {
        return Ok(ManifestPathOutcome::LinkHandoff {
            initial_selection,
            named,
            role: ManifestPathLinkRole::Terminal,
            name,
            steps,
            parent,
        });
    }
    if named != initial_selection {
        return Err(ManifestPathAuxiliaryError::TerminalDisagreement {
            component: name,
            named,
        });
    }
    Ok(ManifestPathOutcome::Regular {
        initial_selection,
        named,
        name,
        steps,
        parent,
    })
}

fn component_name(bytes: &[u8]) -> CString {
    // The bytes came from the non-NUL portion of a CStr.
    CString::new(bytes).expect("native path component contains no NUL")
}

fn observe_component<T>(
    name: CString,
    observe: impl FnOnce(&CStr) -> Result<T, AuxiliaryIo>,
) -> Result<(CString, T), ManifestPathAuxiliaryError> {
    match observe(&name) {
        Ok(observation) => Ok((name, observation)),
        Err(error) => Err(error.with_component(Some(name))),
    }
}

fn named_stat(
    dispatch: &mut impl FnMut(Request<'_>) -> NativeResult,
    parent: BorrowedFd<'_>,
    name: &CStr,
    phase: ManifestPathPhase,
) -> Result<NativePathMetadata, AuxiliaryIo> {
    auxiliary(
        dispatch,
        parent,
        phase,
        Call::StatAt {
            name,
            flags: libc::AT_SYMLINK_NOFOLLOW,
        },
    )
    .map(Reply::metadata)
}

fn reach(
    dispatch: &mut impl FnMut(Request<'_>) -> NativeResult,
    parent: BorrowedFd<'_>,
    name: &CStr,
    open_phase: ManifestPathPhase,
    stat_phase: ManifestPathPhase,
) -> Result<(OwnedFd, NativePathMetadata), AuxiliaryIo> {
    let reached = auxiliary(
        dispatch,
        parent,
        open_phase,
        Call::OpenAt {
            name,
            flags: SEARCH_FLAGS,
        },
    )?
    .directory();
    let held = auxiliary(dispatch, reached.as_fd(), stat_phase, Call::Stat)?.metadata();
    Ok((reached, held))
}

struct AuxiliaryIo {
    phase: ManifestPathPhase,
    errno: i32,
}

impl AuxiliaryIo {
    fn with_component(self, component: Option<CString>) -> ManifestPathAuxiliaryError {
        ManifestPathAuxiliaryError::Io {
            phase: self.phase,
            component,
            errno: self.errno,
        }
    }
}

fn auxiliary(
    dispatch: &mut impl FnMut(Request<'_>) -> NativeResult,
    fd: BorrowedFd<'_>,
    phase: ManifestPathPhase,
    call: Call<'_>,
) -> Result<Reply, AuxiliaryIo> {
    dispatch(Request {
        fd: fd.as_raw_fd(),
        phase: Some(phase),
        call,
    })
    .map_err(|errno| AuxiliaryIo { phase, errno })
}

#[cfg(target_os = "linux")]
const SEARCH_ACCESS: i32 = libc::O_PATH;
#[cfg(target_os = "macos")]
const SEARCH_ACCESS: i32 = libc::O_SEARCH;
const SEARCH_FLAGS: i32 = SEARCH_ACCESS | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Call<'a> {
    StatAt { name: &'a CStr, flags: i32 },
    Stat,
    OpenAt { name: &'a CStr, flags: i32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Request<'a> {
    pub fd: RawFd,
    pub phase: Option<ManifestPathPhase>,
    pub call: Call<'a>,
}

#[derive(Debug)]
pub(super) enum Reply {
    Metadata(NativePathMetadata),
    Directory(OwnedFd),
}

impl Reply {
    fn metadata(self) -> NativePathMetadata {
        match self {
            Self::Metadata(value) => value,
            Self::Directory(_) => unreachable!("stat dispatch returned a directory descriptor"),
        }
    }

    fn directory(self) -> OwnedFd {
        match self {
            Self::Directory(fd) => fd,
            Self::Metadata(_) => unreachable!("open dispatch returned metadata"),
        }
    }
}

pub(super) type NativeResult = Result<Reply, i32>;

pub(super) fn native_dispatch(request: Request<'_>) -> NativeResult {
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    let result = match request.call {
        Call::StatAt { name, flags } => {
            // SAFETY: the name is NUL-terminated and stat is writable.
            unsafe { libc::fstatat(request.fd, name.as_ptr(), stat.as_mut_ptr(), flags) }
        },
        Call::Stat => {
            // SAFETY: stat is writable.
            unsafe { libc::fstat(request.fd, stat.as_mut_ptr()) }
        },
        Call::OpenAt { name, flags } => {
            // SAFETY: the name is NUL-terminated. The search flags ignore the mode argument.
            let fd = unsafe { libc::openat(request.fd, name.as_ptr(), flags, 0u32) };
            return if fd < 0 {
                Err(errno())
            } else {
                // SAFETY: successful openat transfers ownership of the new descriptor.
                Ok(Reply::Directory(unsafe { OwnedFd::from_raw_fd(fd) }))
            };
        },
    };
    if result < 0 {
        return Err(errno());
    }
    // SAFETY: fstatat or fstat initialized the buffer.
    let stat = unsafe { stat.assume_init() };
    Ok(Reply::Metadata(NativePathMetadata {
        file_type: stat.st_mode & libc::S_IFMT,
        device: stat.st_dev,
        inode: stat.st_ino,
    }))
}

fn errno() -> i32 {
    io::Error::last_os_error()
        .raw_os_error()
        .expect("native error has an errno")
}
