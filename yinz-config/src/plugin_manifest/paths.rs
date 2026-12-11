use super::{
    admit_file, admit_program, Excerpt, ManifestCommand, ManifestPathAdmissionReason,
    ManifestProgram, ProgramKind, RELATIVE_FILE,
};
use std::{
    ffi::{CStr, CString},
    fmt, io,
    mem::MaybeUninit,
    ops::Range,
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
    path::Path,
};

/// The declaration that supplied the operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestPathField {
    Command,
    Build,
    Entrypoint,
    AgentProvider,
}

impl ManifestPathField {
    pub fn as_kdl_name(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Build => "build",
            Self::Entrypoint => "entrypoint",
            Self::AgentProvider => "agent-provider",
        }
    }
}

#[derive(Clone, Copy)]
enum DeclarationOperand<'a> {
    Program(&'a ManifestCommand),
    File(&'a str),
}

/// Exact decoded spelling and its source label. The label is used for diagnostics.
/// Command and build declarations also borrow the original argv.
#[derive(Clone, Copy)]
pub struct ManifestPathDeclaration<'a> {
    field: ManifestPathField,
    source_path: &'a Path,
    operand: DeclarationOperand<'a>,
}

impl<'a> ManifestPathDeclaration<'a> {
    pub fn command(source_path: &'a Path, command: &'a ManifestCommand) -> Self {
        Self {
            field: ManifestPathField::Command,
            source_path,
            operand: DeclarationOperand::Program(command),
        }
    }

    pub fn build(source_path: &'a Path, command: &'a ManifestCommand) -> Self {
        Self {
            field: ManifestPathField::Build,
            source_path,
            operand: DeclarationOperand::Program(command),
        }
    }

    pub fn entrypoint(source_path: &'a Path, path: &'a str) -> Self {
        Self {
            field: ManifestPathField::Entrypoint,
            source_path,
            operand: DeclarationOperand::File(path),
        }
    }

    pub fn agent_provider(source_path: &'a Path, path: &'a str) -> Self {
        Self {
            field: ManifestPathField::AgentProvider,
            source_path,
            operand: DeclarationOperand::File(path),
        }
    }

    pub fn field(&self) -> ManifestPathField {
        self.field
    }

    pub fn source_path(&self) -> &'a Path {
        self.source_path
    }

    pub fn spelling(&self) -> &'a str {
        match self.operand {
            DeclarationOperand::Program(command) => match &command.program {
                ManifestProgram::Lookup(spelling) | ManifestProgram::RelativePath(spelling) => {
                    spelling
                },
            },
            DeclarationOperand::File(spelling) => spelling,
        }
    }

    pub fn args(&self) -> Option<&'a [String]> {
        match self.operand {
            DeclarationOperand::Program(command) => Some(&command.args),
            DeclarationOperand::File(_) => None,
        }
    }
}

impl fmt::Display for ManifestPathDeclaration<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {} {}",
            Excerpt::path(self.source_path),
            self.field.as_kdl_name(),
            Excerpt(self.spelling().as_bytes())
        )
    }
}

impl fmt::Debug for ManifestPathDeclaration<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManifestPathDeclaration")
            .field("field", &self.field)
            .field("source_path", &Excerpt::path(self.source_path))
            .field("spelling", &Excerpt(self.spelling().as_bytes()))
            .finish()
    }
}

/// A refused declaration, with its original spelling, label and argument slice still available.
#[derive(Debug)]
pub struct ManifestPathAdmissionError<'a> {
    declaration: ManifestPathDeclaration<'a>,
    reason: ManifestPathAdmissionReason,
}

impl<'a> ManifestPathAdmissionError<'a> {
    pub fn declaration(&self) -> ManifestPathDeclaration<'a> {
        self.declaration
    }

    pub fn reason(&self) -> ManifestPathAdmissionReason {
        self.reason
    }
}

impl fmt::Display for ManifestPathAdmissionError<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.declaration)?;
        match (self.reason, self.declaration.operand) {
            (
                ManifestPathAdmissionReason::MalformedSpelling,
                DeclarationOperand::Program(ManifestCommand {
                    program: ManifestProgram::Lookup(_),
                    ..
                }),
            ) => f.write_str(
                "lookup program must be nonempty and slashless, with no NUL, and differ from dot and dot-dot",
            ),
            (ManifestPathAdmissionReason::MalformedSpelling, _) => f.write_str(RELATIVE_FILE),
            (reason, _) => fmt::Display::fmt(&reason, f),
        }
    }
}

impl std::error::Error for ManifestPathAdmissionError<'_> {}

/// A native component and its half-open byte range in the original decoded spelling.
#[derive(PartialEq, Eq)]
pub struct ManifestPathComponent {
    name: CString,
    range: Range<usize>,
}

impl ManifestPathComponent {
    pub(super) fn new(bytes: &[u8], range: Range<usize>) -> Self {
        Self {
            // The bytes came from the non-NUL portion of a CStr.
            name: CString::new(bytes).expect("native path component contains no NUL"),
            range,
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.name.to_bytes()
    }

    pub fn as_c_str(&self) -> &CStr {
        &self.name
    }

    pub fn range(&self) -> Range<usize> {
        self.range.clone()
    }
}

impl fmt::Debug for ManifestPathComponent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManifestPathComponent")
            .field("range", &self.range)
            .finish()
    }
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
        name: ManifestPathComponent,
        from: NativePathMetadata,
        named: NativePathMetadata,
        held: NativePathMetadata,
    },
    Parent {
        name: ManifestPathComponent,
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
        component: Option<ManifestPathComponent>,
        errno: i32,
    },
    ForwardDisagreement {
        component: ManifestPathComponent,
        named: NativePathMetadata,
        held: NativePathMetadata,
    },
    TerminalDisagreement {
        component: ManifestPathComponent,
        named: NativePathMetadata,
    },
}

pub enum ManifestPathOutcome<'a> {
    Lookup,
    /// The internal native operand guard refused an empty or absolute C string.
    /// The public declaration API rejects these spellings during admission.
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
        name: ManifestPathComponent,
        steps: Vec<ManifestPathStep>,
        parent: ManifestPathParent<'a>,
    },
    LinkHandoff {
        initial_selection: NativePathMetadata,
        named: NativePathMetadata,
        role: ManifestPathLinkRole,
        name: ManifestPathComponent,
        steps: Vec<ManifestPathStep>,
        parent: ManifestPathParent<'a>,
    },
    AuxiliaryError {
        initial_selection: NativePathMetadata,
        error: ManifestPathAuxiliaryError,
    },
}

impl fmt::Debug for ManifestPathOutcome<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lookup => f.write_str("Lookup"),
            Self::InvalidRelativeOperand => f.write_str("InvalidRelativeOperand"),
            Self::OriginalError { errno } => f
                .debug_struct("OriginalError")
                .field("errno", errno)
                .finish(),
            Self::Nonregular { initial_selection } => f
                .debug_struct("Nonregular")
                .field("initial_selection", initial_selection)
                .finish(),
            Self::Regular {
                initial_selection,
                named,
                name,
                steps,
                ..
            } => f
                .debug_struct("Regular")
                .field("initial_selection", initial_selection)
                .field("named", named)
                .field("range", &name.range())
                .field("step_count", &steps.len())
                .finish(),
            Self::LinkHandoff {
                initial_selection,
                named,
                role,
                name,
                steps,
                ..
            } => f
                .debug_struct("LinkHandoff")
                .field("initial_selection", initial_selection)
                .field("named", named)
                .field("role", role)
                .field("range", &name.range())
                .field("step_count", &steps.len())
                .finish(),
            Self::AuxiliaryError {
                initial_selection,
                error,
            } => f
                .debug_struct("AuxiliaryError")
                .field("initial_selection", initial_selection)
                .field("error", error)
                .finish(),
        }
    }
}

impl fmt::Display for ManifestPathOutcome<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OriginalError { errno } => write!(
                f,
                "initial file lookup failed: {}",
                io::Error::from_raw_os_error(*errno)
            ),
            _ => fmt::Debug::fmt(self, f),
        }
    }
}

/// The admitted declaration and the outcome of discovery. The declaration can be retained
/// independently of the outcome and the caller's base descriptor.
#[derive(Debug)]
pub struct ManifestPathDiscovery<'decl, 'fd> {
    declaration: ManifestPathDeclaration<'decl>,
    pub outcome: ManifestPathOutcome<'fd>,
}

impl<'decl> ManifestPathDiscovery<'decl, '_> {
    pub fn declaration(&self) -> ManifestPathDeclaration<'decl> {
        self.declaration
    }
}

impl fmt::Display for ManifestPathDiscovery<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.declaration, self.outcome)
    }
}

/// Discover an existing declaration from the caller's held manifest-parent directory.
///
/// Admission checks the decoded byte length against [super::MAX_MANIFEST_DECLARATION_BYTES]
/// before scanning or copying the spelling. Admission refusals return `Err`. The `Ok` value
/// contains the admitted declaration and its outcome, including native failures. A lookup-only
/// program returns without examining the base or consulting PATH. An admitted path first goes
/// unchanged to a followed native metadata lookup, subject to native limits. Its errno or
/// nonregular selection takes precedence over subsequent observations. Auxiliary errors
/// preserve the initial regular selection alongside their own evidence.
///
/// Component ranges index the original decoded UTF-8 bytes, including any skipped separators
/// and dots in that spelling. The parent borrows the exact base when discovery made no directory
/// transition and owns the reached directory otherwise. A link handoff stops at the first named
/// link. These metadata tuples and live handles describe point-in-time observations for later
/// link traversal, containment and validation. Views format at most 256 bytes of each text input
/// before escaping and omit argv and the component chronology.
pub fn discover_manifest_path<'decl, 'fd>(
    declaration: ManifestPathDeclaration<'decl>,
    manifest_parent: BorrowedFd<'fd>,
) -> Result<ManifestPathDiscovery<'decl, 'fd>, ManifestPathAdmissionError<'decl>> {
    discover_with(declaration, manifest_parent, native_dispatch)
}

pub(super) fn discover_with<'decl, 'fd>(
    declaration: ManifestPathDeclaration<'decl>,
    base: BorrowedFd<'fd>,
    dispatch: impl FnMut(Request<'_>) -> NativeResult,
) -> Result<ManifestPathDiscovery<'decl, 'fd>, ManifestPathAdmissionError<'decl>> {
    let refused = |reason| ManifestPathAdmissionError {
        declaration,
        reason,
    };
    let spelling = declaration.spelling();
    match declaration.operand {
        DeclarationOperand::Program(command) => {
            let expected = match command.program {
                ManifestProgram::Lookup(_) => ProgramKind::Lookup,
                ManifestProgram::RelativePath(_) => ProgramKind::RelativePath,
            };
            if admit_program(spelling, Some(expected)).map_err(refused)? == ProgramKind::Lookup {
                return Ok(ManifestPathDiscovery {
                    declaration,
                    outcome: ManifestPathOutcome::Lookup,
                });
            }
        },
        DeclarationOperand::File(_) => admit_file(spelling).map_err(refused)?,
    }
    let path =
        CString::new(spelling).map_err(|_| refused(ManifestPathAdmissionReason::EmbeddedNul))?;
    Ok(ManifestPathDiscovery {
        declaration,
        outcome: discover_relative_with(base, &path, dispatch),
    })
}

pub(super) fn discover_relative_with<'a>(
    base: BorrowedFd<'a>,
    path: &CStr,
    mut dispatch: impl FnMut(Request<'_>) -> NativeResult,
) -> ManifestPathOutcome<'a> {
    use ManifestPathOutcome::*;
    if matches!(path.to_bytes().first(), None | Some(b'/')) {
        return InvalidRelativeOperand;
    }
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
        Ok(initial_selection) => {
            walk(base, path, initial_selection, &mut dispatch).unwrap_or_else(|error| {
                AuxiliaryError {
                    initial_selection,
                    error,
                }
            })
        },
    }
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

    let bytes = path.to_bytes();
    let mut components = bytes.split(|byte| *byte == b'/');
    // A followed regular selection has an ordinary last component. Reserve it for the
    // terminal comparison and walk the preceding components in native order.
    let terminal = components.next_back().unwrap_or_default();
    let mut start = 0;
    for bytes in components {
        let range = start..start + bytes.len();
        start = range.end + 1;
        if matches!(bytes, b"" | b".") {
            continue;
        }
        let name = ManifestPathComponent::new(bytes, range);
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

    let terminal = ManifestPathComponent::new(terminal, bytes.len() - terminal.len()..bytes.len());
    let (name, named) = observe_component(terminal, |name| {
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

fn observe_component<T>(
    name: ManifestPathComponent,
    observe: impl FnOnce(&CStr) -> Result<T, AuxiliaryIo>,
) -> Result<(ManifestPathComponent, T), ManifestPathAuxiliaryError> {
    match observe(name.as_c_str()) {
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
    fn with_component(
        self,
        component: Option<ManifestPathComponent>,
    ) -> ManifestPathAuxiliaryError {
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
