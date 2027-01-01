use super::{
    admit_file, admit_program, Excerpt, ManifestCommand, ManifestPathAdmissionReason,
    ManifestProgram, ProgramKind,
};
use std::{
    ffi::{CStr, CString},
    fmt, io,
    mem::MaybeUninit,
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
    path::Path,
};

pub(super) mod binding;
pub(super) mod native;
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
    pub(super) pre_build: bool,
}

impl<'a> ManifestPathDeclaration<'a> {
    /// Borrow the launch selected by this manifest. Only a declared build
    /// enables provisional missing-output validation. Lookup stays a lookup.
    pub fn pre_build_launch(source: &'a Path, manifest: &'a super::PluginManifest) -> Self {
        use super::ManifestLaunch;
        let mut declaration = match &manifest.launch {
            ManifestLaunch::Exec(command) => Self::command(source, command),
            ManifestLaunch::Configured { entrypoint, .. } => Self::entrypoint(source, entrypoint),
        };
        declaration.pre_build = manifest.build.is_some();
        declaration
    }

    /// Require fresh existing-file validation after building and again before launch.
    pub fn existing_only(self) -> Self {
        Self {
            pre_build: false,
            ..self
        }
    }

    pub fn command(source_path: &'a Path, command: &'a ManifestCommand) -> Self {
        Self {
            field: ManifestPathField::Command,
            source_path,
            pre_build: false,
            operand: DeclarationOperand::Program(command),
        }
    }

    pub fn build(source_path: &'a Path, command: &'a ManifestCommand) -> Self {
        Self {
            field: ManifestPathField::Build,
            source_path,
            pre_build: false,
            operand: DeclarationOperand::Program(command),
        }
    }

    pub fn entrypoint(source_path: &'a Path, path: &'a str) -> Self {
        Self {
            field: ManifestPathField::Entrypoint,
            source_path,
            pre_build: false,
            operand: DeclarationOperand::File(path),
        }
    }

    pub fn agent_provider(source_path: &'a Path, path: &'a str) -> Self {
        Self {
            field: ManifestPathField::AgentProvider,
            source_path,
            pre_build: false,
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

    pub(super) fn path(&self) -> Result<Option<&'a Path>, ManifestPathAdmissionReason> {
        let spelling = self.spelling();
        match self.operand {
            DeclarationOperand::Program(command) => {
                let expected = match command.program {
                    ManifestProgram::Lookup(_) => ProgramKind::Lookup,
                    ManifestProgram::RelativePath(_) => ProgramKind::RelativePath,
                };
                if admit_program(spelling, Some(expected))? == ProgramKind::Lookup {
                    return Ok(None);
                }
            },
            DeclarationOperand::File(_) => admit_file(spelling)?,
        }
        Ok(Some(Path::new(spelling)))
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

/// Common native metadata observed by one stat operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct NativePathMetadata {
    pub file_type: libc::mode_t,
    pub device: libc::dev_t,
    pub inode: u64,
    pub attachment: NativeAttachment,
}

#[cfg(target_os = "linux")]
/// Immutable native link bytes. Formatting never dumps the raw path.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ManifestLinkTarget(pub(super) std::sync::Arc<Vec<u8>>);

#[cfg(target_os = "linux")]
impl ManifestLinkTarget {
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

#[cfg(target_os = "linux")]
impl fmt::Debug for ManifestLinkTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "link target ({} bytes)", self.0.len())
    }
}

#[cfg(target_os = "linux")]
const SEARCH_ACCESS: i32 = libc::O_PATH;
#[cfg(target_os = "macos")]
const SEARCH_ACCESS: i32 = libc::O_SEARCH;

pub(super) fn directory_at(base: BorrowedFd<'_>, path: &Path) -> io::Result<OwnedFd> {
    let name = CString::new(path.as_os_str().as_encoded_bytes())?;
    native::dispatch(Request {
        fd: base.as_raw_fd(),
        call: Call::OpenAt {
            name: if name.is_empty() { c"." } else { &name },
            flags: SEARCH_ACCESS | libc::O_DIRECTORY | libc::O_CLOEXEC,
        },
    })
    .map(Reply::directory)
    .map_err(io::Error::from_raw_os_error)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Call<'a> {
    StatAt {
        name: &'a CStr,
        flags: i32,
    },
    Stat,
    Liveness,
    OpenAt {
        name: &'a CStr,
        flags: i32,
    },
    #[cfg(target_os = "linux")]
    ReadLink {
        name: &'a CStr,
        capacity: usize,
    },
    #[cfg(target_os = "linux")]
    Fallback(&'a CStr),
    #[cfg(target_os = "macos")]
    Filesystem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Request<'a> {
    pub fd: RawFd,
    pub call: Call<'a>,
}

#[derive(Debug)]
pub(super) enum Reply {
    Liveness(NativePathMetadata, libc::nlink_t),
    Metadata(NativePathMetadata),
    Directory(OwnedFd),
    #[cfg(target_os = "linux")]
    Link(ManifestLinkTarget),
    #[cfg(target_os = "linux")]
    Partial(PartialStatx),
    #[cfg(target_os = "macos")]
    Filesystem(Option<[i32; 2]>),
}

impl NativeSelection {
    pub(super) fn required(self) -> Result<NativePathMetadata, EvidenceGap> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Partial(p) => Err(EvidenceGap::Partial(p)),
            #[cfg(target_os = "linux")]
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

    fn directory(self) -> OwnedFd {
        match self {
            Self::Directory(fd) => fd,
            _ => unreachable!("open dispatch returned metadata"),
        }
    }
}

pub(super) type NativeResult = Result<Reply, i32>;

fn errno() -> i32 {
    io::Error::last_os_error()
        .raw_os_error()
        .expect("native error has an errno")
}
