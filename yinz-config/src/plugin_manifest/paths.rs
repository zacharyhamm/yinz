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

pub(super) mod native;
pub(super) mod validation;
#[cfg(test)]
use super::path_tests::audit;
use native::*;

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
#[derive(Clone, PartialEq, Eq)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NativePathMetadata {
    pub file_type: libc::mode_t,
    pub device: libc::dev_t,
    pub inode: u64,
    pub attachment: NativeAttachment,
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
        operation: NativeOperation,
        observed: Option<NativePathMetadata>,
        component: Option<ManifestPathComponent>,
        errno: i32,
    },
    ForwardDisagreement {
        component: ManifestPathComponent,
        named: NativePathMetadata,
        held: NativePathMetadata,
    },
    RevisitedDirectory {
        phase: ManifestPathPhase,
        component: ManifestPathComponent,
        expected: NativePathMetadata,
        observed: NativePathMetadata,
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
        statx_errno: Option<i32>,
        operation: NativeOperation,
        errno: i32,
    },
    Nonregular {
        initial_selection: NativeSelection,
    },
    /// A successful lookup supplied too little evidence for the next relation.
    /// A missing phase denotes the whole operand.
    Insufficient {
        initial_selection: NativeSelection,
        phase: Option<ManifestPathPhase>,
        component: Option<ManifestPathComponent>,
        operation: NativeOperation,
        gap: EvidenceGap,
        expected: Option<NativePathMetadata>,
        observed: Option<NativePathMetadata>,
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
            Self::OriginalError { errno, .. } => f
                .debug_struct("OriginalError")
                .field("errno", errno)
                .finish(),
            Self::Insufficient {
                phase,
                component,
                operation,
                gap,
                ..
            } => write!(
                f,
                "Insufficient {phase:?} {component:?} {operation:?} {gap:?}"
            ),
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
            Self::OriginalError { errno, .. } => write!(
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
/// Linux requires statx type, inode and comparable mount IDs (unique
/// preferred). Only whole-operand ENOSYS retries via followed fstatat.
/// Its successful regular selection remains insufficient for proof.
/// Darwin requires fstatfs identity on each held directory. Named objects
/// there have only type, device and inode. Required supplemental failures
/// retain any successful object metadata and their own operation and errno.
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
    let outcome = match admitted_path(declaration)? {
        Some(path) => discover_relative_with(base, &path, dispatch),
        None => ManifestPathOutcome::Lookup,
    };
    Ok(ManifestPathDiscovery {
        declaration,
        outcome,
    })
}

fn admitted_path(
    declaration: ManifestPathDeclaration<'_>,
) -> Result<Option<CString>, ManifestPathAdmissionError<'_>> {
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
                return Ok(None);
            }
        },
        DeclarationOperand::File(_) => admit_file(spelling).map_err(refused)?,
    }
    let path =
        CString::new(spelling).map_err(|_| refused(ManifestPathAdmissionReason::EmbeddedNul))?;
    Ok(Some(path))
}

fn followed<'a>(fd: BorrowedFd<'_>, path: &'a CStr) -> Request<'a> {
    Request {
        fd: fd.as_raw_fd(),
        phase: None,
        call: Call::StatAt {
            name: path,
            flags: 0,
        },
    }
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
    let mut request_once = |request: Request<'_>| native::acquire(request, |r| Some(dispatch(r)));
    let initial_selection = match request_once(followed(base, path)) {
        Ok(reply) => reply.selection(),
        Err(Failure {
            operation,
            cause: Cause::Io(errno),
            statx_errno,
            ..
        }) => {
            return OriginalError {
                operation,
                errno,
                statx_errno,
            }
        },
        Err(_) => unreachable!("whole acquisition without a budget"),
    };
    if initial_selection
        .file_type()
        .is_some_and(|kind| kind != libc::S_IFREG)
    {
        return Nonregular { initial_selection };
    }
    let selected = match initial_selection.required() {
        Ok(m) => m,
        Err(gap) => {
            return Insufficient {
                initial_selection,
                phase: None,
                component: None,
                operation: NativeOperation::Statx,
                gap,
                expected: None,
                observed: initial_selection.metadata(),
            }
        },
    };
    let mut directories = std::collections::HashMap::new();
    walk(base, path, selected, |request, site| {
        let phase = request.phase.expect("component operation");
        let expected = if phase == ManifestPathPhase::TerminalNamedStat {
            Some(selected)
        } else {
            site.named
        };
        let insufficient = |operation, gap, observed| Insufficient {
            initial_selection,
            phase: Some(phase),
            component: site.name.cloned(),
            operation,
            gap,
            expected,
            observed,
        };
        let auxiliary = |error| AuxiliaryError {
            initial_selection: selected,
            error,
        };
        let reply = request_once(request).map_err(|failure| match failure.cause {
            Cause::Io(errno) => auxiliary(ManifestPathAuxiliaryError::Io {
                phase,
                component: site.name.cloned(),
                errno,
                operation: failure.operation,
                observed: failure.observed,
            }),
            #[cfg(target_os = "macos")]
            Cause::Gap(gap) => insufficient(failure.operation, gap, failure.observed),
            Cause::Exhausted => unreachable!("discovery has no validation budget"),
        })?;
        #[cfg(target_os = "linux")]
        if let Reply::Partial(p) = reply {
            return Err(insufficient(
                NativeOperation::Statx,
                EvidenceGap::Partial(p),
                NativeSelection::Partial(p).metadata(),
            ));
        }
        if let Reply::Metadata(observed) = reply
            && let Some(expected) = expected
        {
            let agrees = expected
                .agrees(observed)
                .map_err(|gap| insufficient(request.call.operation(), gap, Some(observed)))?;
            if let Some(named) = site.named {
                if !agrees || observed.file_type != libc::S_IFDIR {
                    return Err(auxiliary(ManifestPathAuxiliaryError::ForwardDisagreement {
                        component: site.name.expect("forward").clone(),
                        named,
                        held: observed,
                    }));
                }
            } else if observed.file_type != libc::S_IFLNK && !agrees {
                return Err(auxiliary(
                    ManifestPathAuxiliaryError::TerminalDisagreement {
                        component: site.name.expect("terminal").clone(),
                        named: observed,
                    },
                ));
            }
        }
        // Unlike adjacent directories, a return to the same held
        // directory gives us a peer for the filesystem observation.
        if let Reply::Metadata(observed) = reply
            && request.call == Call::Stat
        {
            let expected = *directories.entry(observed.object()).or_insert(observed);
            match expected.agrees(observed) {
                Ok(true) => {},
                Ok(false) => {
                    return Err(auxiliary(ManifestPathAuxiliaryError::RevisitedDirectory {
                        phase,
                        component: site.name.expect("revisited directory").clone(),
                        expected,
                        observed,
                    }))
                },
                Err(gap) => {
                    return Err(Insufficient {
                        initial_selection,
                        phase: Some(phase),
                        component: site.name.cloned(),
                        operation: request.call.operation(),
                        gap,
                        expected: Some(expected),
                        observed: Some(observed),
                    })
                },
            }
        }
        Ok(reply)
    })
    .unwrap_or_else(|outcome| outcome)
}

// Both policies see each result before the next operation or link handoff.
#[derive(Clone, Copy)]
struct WalkSite<'a> {
    position: usize,
    name: Option<&'a ManifestPathComponent>,
    from: Option<NativePathMetadata>,
    named: Option<NativePathMetadata>,
}

fn walk<'a, E>(
    base: BorrowedFd<'a>,
    path: &CStr,
    initial_selection: NativePathMetadata,
    mut observe: impl FnMut(Request<'_>, WalkSite<'_>) -> Result<Reply, E>,
) -> Result<ManifestPathOutcome<'a>, E> {
    use ManifestPathPhase::*;
    let mut parent = ManifestPathParent::BorrowedBase(base);
    let mut current = observe(
        Request {
            fd: base.as_raw_fd(),
            phase: Some(BaseHeldStat),
            call: Call::Stat,
        },
        WalkSite {
            position: 0,
            name: None,
            from: None,
            named: None,
        },
    )?
    .metadata();
    let mut steps = Vec::new();

    let mut start = 0;
    for bytes in path.to_bytes().split(|byte| *byte == b'/') {
        let range = start..start + bytes.len();
        start = range.end + 1;
        let last = range.end == path.to_bytes().len();
        if !last && matches!(bytes, b"" | b".") {
            continue;
        }
        let name = ManifestPathComponent::new(bytes, range);
        let from = current;
        let mut site = WalkSite {
            position: steps.len(),
            name: Some(&name),
            from: Some(from),
            named: None,
        };
        let fd = parent.as_fd().as_raw_fd();
        let (open, stat) = if bytes == b".." && !last {
            (ParentSearchOpen, ParentHeldStat)
        } else {
            let phase = if last {
                TerminalNamedStat
            } else {
                ForwardNamedStat
            };
            let named = observe(
                Request {
                    fd,
                    phase: Some(phase),
                    call: no_follow(name.as_c_str()),
                },
                site,
            )?
            .metadata();
            if named.file_type == libc::S_IFLNK {
                return Ok(ManifestPathOutcome::LinkHandoff {
                    initial_selection,
                    named,
                    role: if last {
                        ManifestPathLinkRole::Terminal
                    } else {
                        ManifestPathLinkRole::Intermediate
                    },
                    name,
                    steps,
                    parent,
                });
            }
            if last {
                return Ok(ManifestPathOutcome::Regular {
                    initial_selection,
                    named,
                    name,
                    steps,
                    parent,
                });
            }
            site.named = Some(named);
            (ForwardSearchOpen, ForwardHeldStat)
        };
        let reached = observe(
            Request {
                fd,
                phase: Some(open),
                call: search(name.as_c_str()),
            },
            site,
        )?
        .directory();
        current = observe(
            Request {
                fd: reached.as_raw_fd(),
                phase: Some(stat),
                call: Call::Stat,
            },
            site,
        )?
        .metadata();
        steps.push(match site.named {
            Some(named) => ManifestPathStep::Forward {
                name,
                from,
                named,
                held: current,
            },
            None => ManifestPathStep::Parent {
                name,
                from,
                to: current,
            },
        });
        parent = ManifestPathParent::OwnedReached(reached);
    }
    unreachable!("followed regular selection has a terminal component")
}

fn no_follow(name: &CStr) -> Call<'_> {
    Call::StatAt {
        name,
        flags: libc::AT_SYMLINK_NOFOLLOW,
    }
}

fn search(name: &CStr) -> Call<'_> {
    Call::OpenAt {
        name,
        flags: SEARCH_FLAGS,
    }
}

#[cfg(target_os = "linux")]
const SEARCH_ACCESS: i32 = libc::O_PATH;
#[cfg(target_os = "macos")]
const SEARCH_ACCESS: i32 = libc::O_SEARCH;
const SEARCH_FLAGS: i32 = SEARCH_ACCESS | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Call<'a> {
    StatAt {
        name: &'a CStr,
        flags: i32,
    },
    Stat,
    OpenAt {
        name: &'a CStr,
        flags: i32,
    },
    Scoped(&'a CStr),
    #[cfg(target_os = "linux")]
    Fallback(&'a CStr),
    #[cfg(target_os = "macos")]
    Filesystem,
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
    #[cfg(target_os = "linux")]
    Partial(PartialStatx),
    #[cfg(target_os = "macos")]
    Filesystem(Option<[i32; 2]>),
}

impl NativeSelection {
    fn required(self) -> Result<NativePathMetadata, EvidenceGap> {
        match self {
            Self::Partial(p) => Err(EvidenceGap::Partial(p)),
            Self::Complete(NativePathMetadata {
                attachment: NativeAttachment::StatxUnavailable { errno },
                ..
            }) => Err(EvidenceGap::StatxUnavailable { errno }),
            Self::Complete(m) => Ok(m),
        }
    }
}

impl Reply {
    fn selection(self) -> NativeSelection {
        match self {
            #[cfg(target_os = "linux")]
            Self::Partial(p) => NativeSelection::Partial(p),
            Self::Metadata(m) => NativeSelection::Complete(m),
            _ => unreachable!("whole stat dispatch"),
        }
    }

    fn metadata(self) -> NativePathMetadata {
        match self {
            Self::Metadata(value) => value,
            _ => unreachable!("stat dispatch returned a directory descriptor"),
        }
    }

    fn directory(self) -> OwnedFd {
        match self {
            Self::Directory(fd) => fd,
            _ => unreachable!("open dispatch returned metadata"),
        }
    }
}

pub(super) type NativeResult = Result<Reply, i32>;

pub(super) fn native_dispatch(request: Request<'_>) -> NativeResult {
    #[cfg(test)]
    return audit::dispatch(None, request);
    #[cfg(not(test))]
    native::dispatch(request)
}

fn errno() -> i32 {
    io::Error::last_os_error()
        .raw_os_error()
        .expect("native error has an errno")
}
