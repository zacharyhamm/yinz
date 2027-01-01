//! Compose the directory, file and declaration checks for a single selection.
use super::{
    paths::binding::{self, Binding, Mode, Pass, Refusal, Relation, Role},
    paths::{directory_at, native},
    reader, Excerpt, ManifestPathDeclaration as Declaration, ManifestPathField as Field,
    ManifestTextError, NativePathMetadata, PluginManifest,
};
use std::{
    ffi::{CString, OsStr},
    fmt, io,
    os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

/// Owned observations from one successful read. No directory handles are retained.
#[derive(Debug, PartialEq, Eq)]
pub struct ManifestFile {
    pub manifest: PluginManifest,
    /// The caller's exact spelling, including any relative components.
    pub selected: PathBuf,
    /// The caller's original Git boundary, if supplied.
    pub pinned_root: Option<PathBuf>,
    /// Physical directory used as the base for all declarations.
    pub manifest_dir: PathBuf,
    /// Physical Git root or, for local files, the manifest directory.
    pub containment_root: PathBuf,
}

/// A diagnostic with the original selection, even when its display is abbreviated.
pub struct ManifestFileError {
    pub selected: PathBuf,
    pub pinned_root: Option<PathBuf>,
    cause: Cause,
}

enum Cause {
    Invalid(&'static str),
    Binding(Box<Pass>, Option<Box<Pass>>),
    Read(Box<reader::ManifestReadError>),
    Declaration(Field, String),
}

impl ManifestFileError {
    pub fn is_build_program(&self) -> bool {
        matches!(self.cause, Cause::Declaration(Field::Build, _))
    }

    /// Borrow a parse or validation failure. Its diagnostic is already in Display,
    /// so only underlying native file errors appear in the source chain.
    pub fn text_error(&self) -> Option<&ManifestTextError> {
        match &self.cause {
            Cause::Read(error) => match error.as_ref() {
                reader::ManifestReadError::Parse(text) => Some(text),
                reader::ManifestReadError::File { .. } => None,
            },
            _ => None,
        }
    }
}

impl std::error::Error for ManifestFileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.cause {
            Cause::Read(error) => match error.as_ref() {
                reader::ManifestReadError::File { source, .. } => source.source(),
                reader::ManifestReadError::Parse(_) => None,
            },
            _ => None,
        }
    }
}

impl fmt::Debug for ManifestFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl fmt::Display for ManifestFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.cause {
            Cause::Read(error) => return write!(f, "{error}"),
            Cause::Declaration(_, message) => return f.write_str(message),
            _ => {},
        }
        write!(f, "{}: ", Excerpt::path(&self.selected))?;
        if let Some(pin) = &self.pinned_root {
            write!(f, "pinned root {}: ", Excerpt::path(pin))?;
        }
        match &self.cause {
            Cause::Invalid(rule) => f.write_str(rule),
            Cause::Binding(initial, closing) => {
                let stage = if closing.is_some() {
                    "completion"
                } else {
                    "initial"
                };
                write!(f, "{stage} binding failed: directory identity, physical spelling and containment must be confirmed")?;
                describe_pass(f, initial, closing.as_deref().unwrap_or(initial))
            },
            _ => unreachable!(),
        }
    }
}

// Report each disagreement independently. Only Binding and Completion decide
// acceptance. The passes contain owned observations, including failed probes.
fn describe_pass(f: &mut fmt::Formatter<'_>, initial: &Pass, current: &Pass) -> fmt::Result {
    describe_role(f, "manifest parent", &initial.parent, &current.parent)?;
    if let (Some(before), Some(now)) = (&initial.pin, &current.pin) {
        describe_role(f, "pinned root", before, now)?;
        for (name, relation) in [
            ("held", current.held_relation),
            ("fresh", current.fresh_relation),
        ] {
            match relation {
                Some(Relation::Outside) => write!(f, ", {name} parent outside pinned root")?,
                None => write!(f, ", {name} containment unavailable")?,
                Some(_) if relation != initial.fresh_relation => {
                    write!(f, ", {name} containment changed")?
                },
                _ => {},
            }
        }
    }
    Ok(())
}

fn describe_role(f: &mut fmt::Formatter<'_>, name: &str, before: &Role, now: &Role) -> fmt::Result {
    let baseline = before.held.as_ref().ok();
    let identity = baseline.and_then(|d| d.identity.ok()?.required().ok());
    let spelling = baseline.and_then(|d| d.spelling.as_deref().ok());
    let gap = |f: &mut fmt::Formatter<'_>, which: &str, error: &binding::Gap| {
        write!(f, ", {name} {which} unavailable")?;
        match error {
            binding::Gap::Native {
                operation, errno, ..
            } => write!(
                f,
                " ({operation:?}: {})",
                io::Error::from_raw_os_error(*errno)
            ),
            _ => write!(f, " ({error:?})"),
        }
    };
    let check = |f: &mut fmt::Formatter<'_>,
                 which: &str,
                 result: Result<super::NativeSelection, binding::Gap>| {
        match result {
            Err(error) => gap(f, which, &error),
            Ok(selection) => match selection.required() {
                Err(reason) => write!(f, ", {name} {which} identity unavailable ({reason:?})"),
                Ok(value) if identity.is_some_and(|id| id.agrees(value) == Ok(true)) => Ok(()),
                Ok(_) => write!(f, ", {name} {which} identity changed or unconfirmed"),
            },
        }
    };
    check(f, "named", now.named)?;
    for (which, dir) in [("held", &now.held), ("fresh", &now.fresh)] {
        let dir = match dir {
            Ok(dir) => dir,
            Err(error) => {
                gap(f, which, error)?;
                continue;
            },
        };
        check(f, which, dir.identity)?;
        check(f, "search", dir.search)?;
        match dir.live {
            Err(error) => gap(f, "liveness", &error)?,
            Ok((live, links))
                if links == 0 || Some(live.object()) != identity.map(|i| i.object()) =>
            {
                write!(f, ", {name} {which} liveness unconfirmed")?
            },
            _ => {},
        }
        match &dir.spelling {
            Err(error) => gap(f, "physical spelling", error)?,
            Ok(path) if Some(path.as_os_str()) != spelling.map(Path::as_os_str) => write!(
                f,
                ", {name} {which} physical spelling changed to {}",
                Excerpt::path(path)
            )?,
            _ => {},
        }
    }
    Ok(())
}

/// Read an explicitly selected regular file (at most 64 KiB of UTF-8 KDL).
/// Both inputs resolve independently from cwd. Preserve the final filename
/// for the no-follow open. The parent is the declaration base even with a Git pin.
///
/// Checks launch, build and provider paths before confirming directory bindings.
/// A build may provisionally explain a missing launch file. Revalidate after
/// building and before launch. Containment catches mistakes at check time.
/// The physical paths need not be accessible from the filesystem root.
pub fn read_manifest(
    selected: &Path,
    pinned_root: Option<&Path>,
) -> Result<ManifestFile, ManifestFileError> {
    read_with(selected, pinned_root, || {})
}

pub(super) fn read_with(
    selected: &Path,
    pinned_root: Option<&Path>,
    after_validation: impl FnOnce(),
) -> Result<ManifestFile, ManifestFileError> {
    read_selection(
        selected,
        pinned_root,
        None,
        true,
        |_, _| {},
        |_, _| {
            after_validation();
            Ok(())
        },
    )
    .map(|(file, ())| file)
}

/// Read the declared agent provider without executing the build or runner.
/// Returns the original relative spelling and at most 64 KiB of descriptor bytes.
pub fn read_agent_provider(
    selected: &Path,
    pinned_root: Option<&Path>,
) -> Result<(String, Vec<u8>), ManifestFileError> {
    read_selection(
        selected,
        pinned_root,
        None,
        true,
        |_, _| {},
        |binding, validation| {
            validation
                .read_provider(binding)?
                .ok_or(Cause::Invalid("manifest has no agent-provider declaration"))
        },
    )
    .map(|(_, provider)| provider)
}

/// Results of path validation. Declaration-only inspection leaves both fields empty.
pub struct ManifestInspection {
    /// A missing launch file explained by a declared build.
    pub pending: bool,
    /// Original relative name and bounded bytes from the validated provider.
    pub provider: Option<(String, Vec<u8>)>,
}

/// Observe declarations before any path refusal. A supplied source replaces only
/// the disk manifest read. Path validation also reads any declared provider.
pub fn inspect_manifest(
    selected: &Path,
    pinned_root: Option<&Path>,
    source: Option<&str>,
    validate_paths: bool,
    parsed: impl FnOnce(&PluginManifest, super::DeclarationLines),
) -> Result<(ManifestFile, ManifestInspection), ManifestFileError> {
    read_selection(
        selected,
        pinned_root,
        source,
        validate_paths,
        parsed,
        |binding, validation| {
            Ok(ManifestInspection {
                pending: validation.pending,
                provider: validation.read_provider(binding)?,
            })
        },
    )
}

#[derive(Default)]
struct Validation<'a> {
    pending: bool,
    provider: Option<(Declaration<'a>, NativePathMetadata)>,
}

impl Validation<'_> {
    fn read_provider(self, binding: &Binding<'_>) -> Result<Option<(String, Vec<u8>)>, Cause> {
        let Some((declaration, expected)) = self.provider else {
            return Ok(None);
        };
        let name = declaration.spelling();
        let bytes = reader::read_provider(binding.parent(), name, expected).map_err(|error| {
            Cause::Declaration(declaration.field(), format!("{declaration}: {error}"))
        })?;
        Ok(Some((name.to_owned(), bytes)))
    }
}

fn read_selection<T>(
    selected: &Path,
    pinned_root: Option<&Path>,
    source: Option<&str>,
    validate_paths: bool,
    parsed: impl FnOnce(&PluginManifest, super::DeclarationLines),
    after_validation: impl FnOnce(&Binding<'_>, Validation<'_>) -> Result<T, Cause>,
) -> Result<(ManifestFile, T), ManifestFileError> {
    let error = |cause| ManifestFileError {
        selected: selected.to_owned(),
        pinned_root: pinned_root.map(Path::to_owned),
        cause,
    };
    let binding = bind(selected, pinned_root).map_err(error)?;
    let operands = &binding.initial().operands;
    let disk;
    let text = if let Some(text) = source {
        text
    } else {
        disk = reader::read_text(
            binding.parent(),
            OsStr::from_bytes(operands.leaf.as_bytes()),
            operands.selected,
        )
        .map_err(|e| error(Cause::Read(Box::new(e))))?;

        &disk
    };
    let (manifest, lines) = super::parse_with_lines(selected, text)
        .map_err(|e| error(Cause::Read(Box::new(e.into()))))?;
    parsed(&manifest, lines);
    let mut validation = Validation::default();
    if validate_paths {
        let declarations = [
            Some(Declaration::pre_build_launch(selected, &manifest)),
            manifest
                .build
                .as_ref()
                .map(|cmd| Declaration::build(selected, cmd)),
            manifest
                .agent_provider
                .as_deref()
                .map(|path| Declaration::agent_provider(selected, path)),
        ];
        for declaration in declarations.into_iter().flatten() {
            match validate(&binding, declaration).map_err(error)? {
                Validated::Provider(expected) => {
                    validation.provider = Some((declaration, expected))
                },
                Validated::BuildOutput => validation.pending = true,
                Validated::Ready => {},
            }
        }
    }

    let extra = after_validation(&binding, validation).map_err(error)?;
    let (manifest_dir, containment_root) = confirm(binding).map_err(error)?;
    Ok((
        ManifestFile {
            manifest,
            selected: selected.to_owned(),
            pinned_root: pinned_root.map(Path::to_owned),
            manifest_dir,
            containment_root,
        },
        extra,
    ))
}

fn bind<'a>(selected: &'a Path, pinned_root: Option<&'a Path>) -> Result<Binding<'a>, Cause> {
    binding::bind(selected, pinned_root.map_or(Mode::Local, Mode::Git)).map_err(|failure| {
        match failure {
            Refusal::Invalid { selected, mode } => {
                let bytes = selected.as_os_str().as_bytes();
                let rule = match bytes.rsplit(|&b| b == b'/').next() {
                    Some(b"" | b"." | b"..") => {
                        "selected manifest must end in a filename without a trailing slash, . or .."
                    },
                    _ if bytes.contains(&0) => "selected manifest must not contain NUL",
                    _ => {
                        debug_assert!(matches!(mode, Mode::Git(_)));
                        "pinned root must be nonempty and contain no NUL"
                    },
                };
                Cause::Invalid(rule)
            },
            Refusal::Unproven(initial) => Cause::Binding(Box::new(initial.pass), None),
        }
    })
}

fn physical(role: &Role) -> Option<&PathBuf> {
    role.held.as_ref().ok()?.spelling.as_ref().ok()
}

fn confirm(binding: Binding<'_>) -> Result<(PathBuf, PathBuf), Cause> {
    let done = binding.complete();
    let parent = physical(&done.closing.parent);
    let root = done.closing.pin.as_ref().map_or(parent, physical);
    let (manifest_dir, containment_root) = match (parent, root) {
        (Some(parent), Some(root)) if done.confirmed() => (parent.clone(), root.clone()),
        _ => {
            return Err(Cause::Binding(
                Box::new(done.initial.pass),
                Some(Box::new(done.closing)),
            ))
        },
    };
    Ok((manifest_dir, containment_root))
}

impl ManifestFile {
    /// Validate the prepared operand again without reading a different manifest.
    pub fn validate_launch(&self) -> Result<(), ManifestFileError> {
        let error = |cause| ManifestFileError {
            selected: self.selected.clone(),
            pinned_root: self.pinned_root.clone(),
            cause,
        };
        let binding = bind(&self.selected, self.pinned_root.as_deref()).map_err(error)?;
        validate(
            &binding,
            Declaration::pre_build_launch(&self.selected, &self.manifest).existing_only(),
        )
        .map_err(error)?;
        let (parent, root) = confirm(binding).map_err(error)?;
        if parent != self.manifest_dir || root != self.containment_root {
            return Err(error(Cause::Invalid(
                "manifest directories changed before launch",
            )));
        }
        Ok(())
    }
}

enum Validated {
    Ready,
    BuildOutput,
    Provider(NativePathMetadata),
}

fn validate(binding: &Binding<'_>, declaration: Declaration<'_>) -> Result<Validated, Cause> {
    let refuse = |reason: &dyn fmt::Display| {
        Cause::Declaration(declaration.field(), format!("{declaration}: {reason}"))
    };
    let Some(relative) = declaration.path().map_err(|e| refuse(&e))? else {
        return Ok(Validated::Ready);
    };
    let initial = binding.initial();
    let root = physical(initial.pass.pin.as_ref().unwrap_or(&initial.pass.parent))
        .expect("bound root has a physical path");
    let base = binding.parent();
    // Let the kernel apply path and symlink limits to the declaration alone.
    match file_type_at(base, relative, 0) {
        Ok(kind) if kind != libc::S_IFREG => return Err(refuse(&"not a regular file")),
        Ok(_) => {},
        Err(error) if error.kind() == io::ErrorKind::NotFound && declaration.pre_build => {
            check_output(binding, relative, root).map_err(|e| refuse(&e))?;
            return Ok(Validated::BuildOutput);
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(refuse(&"expected an existing regular file"));
        },
        Err(error) => return Err(refuse(&error)),
    }
    let parent = file_parent(base, relative).map_err(|e| refuse(&e))?;
    check_containment(binding, parent.as_fd(), root).map_err(|e| refuse(&e))?;
    if declaration.field() == Field::AgentProvider {
        let name = CString::new(relative.as_os_str().as_bytes()).map_err(|e| refuse(&e))?;
        let expected =
            native::provider_metadata(binding.parent(), &name).map_err(|e| refuse(&e))?;
        return Ok(Validated::Provider(expected));
    }
    Ok(Validated::Ready)
}

fn file_type_at(base: BorrowedFd<'_>, path: &Path, flags: i32) -> io::Result<libc::mode_t> {
    let name = CString::new(path.as_os_str().as_bytes())?;
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: the name is terminated and fstatat initializes stat on success.
    if unsafe { libc::fstatat(base.as_raw_fd(), name.as_ptr(), stat.as_mut_ptr(), flags) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { stat.assume_init() }.st_mode & libc::S_IFMT)
}

// Open only directories so checking a command never requires read access to it.
fn file_parent(base: BorrowedFd<'_>, path: &Path) -> io::Result<OwnedFd> {
    let mut parent = directory_at(base, path.parent().expect("declared filename"))?;
    let mut leaf = path.file_name().expect("declared filename").to_owned();
    // The full lookup already succeeded. Bound retries if a link changes.
    for _ in 0..=40 {
        match file_type_at(parent.as_fd(), Path::new(&leaf), libc::AT_SYMLINK_NOFOLLOW)? {
            libc::S_IFREG => return Ok(parent),
            libc::S_IFLNK => {},
            _ => return Err(io::Error::other("not a regular file")),
        }
        let name = CString::new(leaf.as_bytes())?;
        let mut bytes = [0u8; libc::PATH_MAX as usize];
        // SAFETY: readlinkat writes at most the supplied capacity, without a NUL.
        let len = unsafe {
            libc::readlinkat(
                parent.as_raw_fd(),
                name.as_ptr(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
            )
        };
        if len < 0 {
            return Err(io::Error::last_os_error());
        }
        if len as usize == bytes.len() {
            return Err(io::Error::from_raw_os_error(libc::ENAMETOOLONG));
        }
        let target = Path::new(OsStr::from_bytes(&bytes[..len as usize]));
        leaf = target
            .file_name()
            .ok_or_else(|| io::Error::other("not a regular file"))?
            .to_owned();
        parent = directory_at(
            parent.as_fd(),
            target.parent().expect("link target filename"),
        )?;
    }
    Err(io::Error::from_raw_os_error(libc::ELOOP))
}

fn check_containment(binding: &Binding<'_>, parent: BorrowedFd<'_>, root: &Path) -> io::Result<()> {
    let resolved = binding
        .directory_path(parent)
        .map_err(|_| io::Error::other("cannot resolve containing directory"))?;
    if !resolved.starts_with(root) {
        return Err(io::Error::other("outside the containment root"));
    }
    Ok(())
}

fn check_output(binding: &Binding<'_>, mut path: &Path, root: &Path) -> io::Result<()> {
    let mut longest = 0;
    let parent = loop {
        // A missing target does not make the symlink itself a build output.
        match file_type_at(binding.parent(), path, libc::AT_SYMLINK_NOFOLLOW) {
            Ok(_) => return Err(io::Error::other("dangling symlink")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {},
            Err(e) => return Err(e),
        }
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::other("cannot use .. through a missing directory"))?;
        longest = longest.max(name.len());
        path = path.parent().expect("filename has a parent");
        match directory_at(binding.parent(), path) {
            Ok(parent) => break parent,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {},
            Err(e) => return Err(e),
        }
    };
    check_containment(binding, parent.as_fd(), root)?;
    // SAFETY: the parent directory stays open throughout the query.
    let limit = unsafe { libc::fpathconf(parent.as_raw_fd(), libc::_PC_NAME_MAX) };
    if limit <= 0 {
        return Err(io::Error::other(
            "cannot determine the maximum filename length",
        ));
    }
    if longest > limit as usize {
        return Err(io::Error::other(format!(
            "filename is {longest} bytes, limit {limit}"
        )));
    }
    Ok(())
}

#[cfg(test)]
impl ManifestFileError {
    pub(super) fn passes(&self) -> (&Pass, &Pass) {
        match &self.cause {
            Cause::Binding(initial, Some(closing)) => (initial, closing),
            _ => panic!("expected completion failure, got {self}"),
        }
    }
}
