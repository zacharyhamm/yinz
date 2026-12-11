use super::{
    parse_manifest,
    paths::{
        discover_relative_with, discover_with, native_dispatch, Call, NativeResult, Reply, Request,
    },
    ManifestCommand, ManifestLaunch, ManifestPathAdmissionReason as Reason,
    ManifestPathAuxiliaryError as Aux, ManifestPathComponent,
    ManifestPathDeclaration as Declaration,
    ManifestPathField::{self, *},
    ManifestPathLinkRole, ManifestPathOutcome as Outcome, ManifestPathParent,
    ManifestPathPhase::{self, *},
    ManifestPathStep as Step, ManifestProgram, NativePathMetadata as Metadata,
};
use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, OsStr},
    fs::{self, File, Permissions},
    io,
    mem::MaybeUninit,
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            ffi::OsStrExt,
            fs::{symlink, MetadataExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::TempDir;

const NOFOLLOW: i32 = libc::AT_SYMLINK_NOFOLLOW;
#[cfg(target_os = "linux")]
const SEARCH: i32 = libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
#[cfg(target_os = "macos")]
const SEARCH: i32 = libc::O_SEARCH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap()
}

fn cstr(bytes: impl AsRef<[u8]>) -> CString {
    CString::new(bytes.as_ref()).unwrap()
}

fn metadata(stat: &fs::Metadata) -> Metadata {
    Metadata {
        file_type: (stat.mode() as libc::mode_t) & libc::S_IFMT,
        device: stat.dev() as libc::dev_t,
        inode: stat.ino() as libc::ino_t,
    }
}

fn path_stat(path: impl AsRef<Path>) -> Metadata {
    metadata(&fs::metadata(path).unwrap())
}

fn named_stat(path: impl AsRef<Path>) -> Metadata {
    metadata(&fs::symlink_metadata(path).unwrap())
}

fn witness_stat(fd: RawFd, name: Option<&CStr>, flags: i32) -> Result<Metadata, i32> {
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    let status = match name {
        Some(name) => unsafe { libc::fstatat(fd, name.as_ptr(), stat.as_mut_ptr(), flags) },
        None => unsafe { libc::fstat(fd, stat.as_mut_ptr()) },
    };
    if status != 0 {
        return Err(errno());
    }
    let stat = unsafe { stat.assume_init() };
    Ok(Metadata {
        file_type: stat.st_mode & libc::S_IFMT,
        device: stat.st_dev,
        inode: stat.st_ino,
    })
}

fn held(fd: RawFd) -> Metadata {
    witness_stat(fd, None, 0).unwrap()
}

fn open_at(fd: RawFd, name: &CStr, flags: i32) -> Result<OwnedFd, i32> {
    let result = unsafe { libc::openat(fd, name.as_ptr(), flags) };
    if result < 0 {
        return Err(errno());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(result) })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CallRecord {
    StatAt(CString, i32),
    Stat,
    OpenAt(CString, i32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RequestRecord {
    fd: RawFd,
    phase: Option<ManifestPathPhase>,
    call: CallRecord,
}

impl From<Request<'_>> for RequestRecord {
    fn from(value: Request<'_>) -> Self {
        let call = match value.call {
            Call::StatAt { name, flags } => CallRecord::StatAt(name.to_owned(), flags),
            Call::Stat => CallRecord::Stat,
            Call::OpenAt { name, flags } => CallRecord::OpenAt(name.to_owned(), flags),
        };
        Self {
            fd: value.fd,
            phase: value.phase,
            call,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Observation {
    Metadata(Metadata),
    Directory(RawFd),
    Error(i32),
    Rejected,
}

fn observe(result: &NativeResult) -> Observation {
    match result {
        Ok(Reply::Metadata(stat)) => Observation::Metadata(*stat),
        Ok(Reply::Directory(fd)) => Observation::Directory(fd.as_raw_fd()),
        Err(errno) => Observation::Error(*errno),
    }
}

#[derive(Debug)]
struct Attempt {
    request: RequestRecord,
    native: Option<Observation>,
    returned: Option<Observation>,
}

impl Attempt {
    fn opened(&self) -> RawFd {
        match self.returned {
            Some(Observation::Directory(fd)) => fd,
            _ => panic!("expected a directory acquisition, got {self:?}"),
        }
    }

    fn genuine(&self, expected: Observation) {
        assert_eq!(self.native, Some(expected), "{self:?}");
        assert_eq!(self.returned, Some(expected), "{self:?}");
    }
}

enum Intervention {
    Native,
    Fail(i32),
    Substitute(&'static CStr),
    ReplaceMetadata(Metadata),
}

struct Trace {
    anchor: RawFd,
    cursor: RawFd,
    pending: Option<(ManifestPathPhase, RawFd)>,
    attempts: Vec<Attempt>,
    limit: usize,
}

impl Trace {
    fn new(anchor: &File) -> Self {
        let anchor = anchor.as_raw_fd();
        Self {
            anchor,
            cursor: anchor,
            pending: None,
            attempts: Vec::new(),
            limit: usize::MAX,
        }
    }

    fn admits(&self, request: Request<'_>) -> bool {
        let one_name = |name: &CStr| {
            let bytes = name.to_bytes();
            !bytes.is_empty() && !bytes.contains(&b'/') && !matches!(bytes, b"." | b"..")
        };
        if request.fd == libc::AT_FDCWD || self.attempts.len() > self.limit {
            return false;
        }
        match (request.phase, request.call) {
            (None, Call::StatAt { name, flags: 0 }) => {
                request.fd == self.anchor && !matches!(name.to_bytes().first(), None | Some(b'/'))
            },
            (Some(BaseHeldStat), Call::Stat) => request.fd == self.anchor,
            (
                Some(ForwardNamedStat | TerminalNamedStat),
                Call::StatAt {
                    name,
                    flags: NOFOLLOW,
                },
            )
            | (
                Some(ForwardSearchOpen),
                Call::OpenAt {
                    name,
                    flags: SEARCH,
                },
            ) => request.fd == self.cursor && one_name(name),
            (
                Some(ParentSearchOpen),
                Call::OpenAt {
                    name,
                    flags: SEARCH,
                },
            ) => request.fd == self.cursor && name == c"..",
            (Some(phase @ (ForwardHeldStat | ParentHeldStat)), Call::Stat) => {
                self.pending == Some((phase, request.fd))
            },
            _ => false,
        }
    }

    fn dispatch(&mut self, request: Request<'_>) -> NativeResult {
        self.dispatch_with(request, |_, _| Intervention::Native, |_, _| {})
    }

    fn dispatch_with(
        &mut self,
        request: Request<'_>,
        before: impl FnOnce(Request<'_>, &[Attempt]) -> Intervention,
        after: impl FnOnce(&Attempt, usize),
    ) -> NativeResult {
        let index = self.attempts.len();
        self.attempts.push(Attempt {
            request: request.into(),
            native: None,
            returned: None,
        });
        if !self.admits(request) {
            self.attempts[index].returned = Some(Observation::Rejected);
            return Err(libc::EPERM);
        }
        let intervention = before(request, &self.attempts[..index]);
        let mut actual = request;
        if let Intervention::Substitute(replacement) = intervention {
            actual.call = match request.call {
                Call::StatAt { flags, .. } => Call::StatAt {
                    name: replacement,
                    flags,
                },
                Call::OpenAt { flags, .. } => Call::OpenAt {
                    name: replacement,
                    flags,
                },
                Call::Stat => panic!("no operand to substitute in {request:?}"),
            };
        }
        let result = match intervention {
            Intervention::Fail(errno) => Err(errno),
            _ => {
                let native = native_dispatch(actual);
                self.attempts[index].native = Some(observe(&native));
                match intervention {
                    Intervention::ReplaceMetadata(replacement) => match native.unwrap() {
                        Reply::Metadata(_) => Ok(Reply::Metadata(replacement)),
                        other => panic!("expected reached metadata, got {other:?}"),
                    },
                    _ => native,
                }
            },
        };
        let returned = observe(&result);
        self.attempts[index].returned = Some(returned);
        match (request.phase, returned) {
            (Some(ForwardSearchOpen), Observation::Directory(fd)) => {
                self.pending = Some((ForwardHeldStat, fd));
            },
            (Some(ParentSearchOpen), Observation::Directory(fd)) => {
                self.pending = Some((ParentHeldStat, fd));
            },
            (Some(ForwardHeldStat | ParentHeldStat), Observation::Metadata(_)) => {
                self.cursor = request.fd;
                self.pending = None;
            },
            _ => {},
        }
        after(&self.attempts[index], index);
        result
    }

    fn run<'a>(
        &mut self,
        fixture: &'a File,
        field: ManifestPathField,
        operand: &CStr,
    ) -> Outcome<'a> {
        run(fixture, field, operand, |request| self.dispatch(request))
    }

    fn original(&self, operand: &CStr, expected: Observation) {
        assert_eq!(
            self.attempts[0].request,
            full_request(self.anchor, operand).into()
        );
        self.attempts[0].genuine(expected);
    }
}

fn run<'a>(
    anchor: &'a File,
    field: ManifestPathField,
    operand: &CStr,
    dispatch: impl FnMut(Request<'_>) -> NativeResult,
) -> Outcome<'a> {
    let spelling = operand.to_str().unwrap();
    let command = ManifestCommand {
        program: ManifestProgram::RelativePath(spelling.to_owned()),
        args: Vec::new(),
    };
    let label = Path::new("diagnostic-only/plugin.kdl");
    let declaration = match field {
        Command => Declaration::command(label, &command),
        Build => Declaration::build(label, &command),
        Entrypoint => Declaration::entrypoint(label, spelling),
        AgentProvider => Declaration::agent_provider(label, spelling),
    };
    let result = discover_with(declaration, anchor.as_fd(), dispatch).unwrap();
    assert_eq!(result.declaration().field(), field);
    result.outcome
}

fn full_request(fd: RawFd, name: &CStr) -> Request<'_> {
    Request {
        fd,
        phase: None,
        call: Call::StatAt { name, flags: 0 },
    }
}

fn named_request(fd: RawFd, phase: ManifestPathPhase, name: &CStr) -> Request<'_> {
    Request {
        fd,
        phase: Some(phase),
        call: Call::StatAt {
            name,
            flags: NOFOLLOW,
        },
    }
}

fn open_request(fd: RawFd, phase: ManifestPathPhase, name: &CStr) -> Request<'_> {
    Request {
        fd,
        phase: Some(phase),
        call: Call::OpenAt {
            name,
            flags: SEARCH,
        },
    }
}

fn stat_request(fd: RawFd, phase: ManifestPathPhase) -> Request<'static> {
    Request {
        fd,
        phase: Some(phase),
        call: Call::Stat,
    }
}

fn verify_forward(attempts: &[Attempt], from: RawFd, name: &CStr, expected: Metadata) -> RawFd {
    assert_eq!(
        attempts[0].request,
        named_request(from, ForwardNamedStat, name).into()
    );
    attempts[0].genuine(Observation::Metadata(expected));
    assert_eq!(
        attempts[1].request,
        open_request(from, ForwardSearchOpen, name).into()
    );
    let reached = attempts[1].opened();
    attempts[1].genuine(Observation::Directory(reached));
    assert_eq!(
        attempts[2].request,
        stat_request(reached, ForwardHeldStat).into()
    );
    attempts[2].genuine(Observation::Metadata(expected));
    reached
}

fn verify_parent(attempts: &[Attempt], from: RawFd, expected: Metadata) -> RawFd {
    assert_eq!(
        attempts[0].request,
        open_request(from, ParentSearchOpen, c"..").into()
    );
    let reached = attempts[0].opened();
    attempts[0].genuine(Observation::Directory(reached));
    assert_eq!(
        attempts[1].request,
        stat_request(reached, ParentHeldStat).into()
    );
    attempts[1].genuine(Observation::Metadata(expected));
    reached
}

fn verify_terminal(attempt: &Attempt, from: RawFd, name: &CStr, expected: Metadata) {
    assert_eq!(
        attempt.request,
        named_request(from, TerminalNamedStat, name).into()
    );
    attempt.genuine(Observation::Metadata(expected));
}

fn component(name: &CStr, start: usize) -> ManifestPathComponent {
    let bytes = name.to_bytes();
    ManifestPathComponent::new(bytes, start..start + bytes.len())
}

fn forward(name: &CStr, start: usize, from: Metadata, to: Metadata) -> Step {
    Step::Forward {
        name: component(name, start),
        from,
        named: to,
        held: to,
    }
}

fn parent_step(start: usize, from: Metadata, to: Metadata) -> Step {
    Step::Parent {
        name: component(c"..", start),
        from,
        to,
    }
}

fn regular<'a>(
    outcome: Outcome<'a>,
    expected: Metadata,
    terminal: &CStr,
    expected_steps: &[Step],
) -> ManifestPathParent<'a> {
    let Outcome::Regular {
        initial_selection,
        named,
        name,
        steps,
        parent,
    } = outcome
    else {
        panic!("expected regular selection, got {outcome:?}");
    };
    assert_eq!(initial_selection, expected);
    assert_eq!(named, expected);
    assert_eq!(name.as_c_str(), terminal);
    assert_eq!(steps, expected_steps);
    parent
}

fn fixture() -> (TempDir, File) {
    let dir = tempfile::tempdir().unwrap();
    let anchor = File::open(dir.path()).unwrap();
    (dir, anchor)
}

fn original_error(anchor: &File, field: ManifestPathField, operand: &CStr, raw: i32) {
    let fd = anchor.as_raw_fd();
    let base = held(fd);
    assert_eq!(witness_stat(fd, Some(operand), 0), Err(raw), "{operand:?}");
    let mut trace = Trace::new(anchor);
    let outcome = trace.run(anchor, field, operand);
    assert!(
        matches!(outcome, Outcome::OriginalError { errno } if errno == raw),
        "{outcome:?}"
    );
    trace.original(operand, Observation::Error(raw));
    assert_eq!(trace.attempts.len(), 1);
    assert_eq!(held(fd), base);
}

fn reject_operand(bad: &CStr) {
    let (_dir, anchor) = fixture();
    let mut trace = Trace::new(&anchor);
    let outcome = discover_relative_with(anchor.as_fd(), bad, |request| trace.dispatch(request));
    assert!(
        matches!(outcome, Outcome::InvalidRelativeOperand),
        "{outcome:?}"
    );
    assert!(trace.attempts.is_empty());
    let outcome = discover_relative_with(anchor.as_fd(), c"./admitted", |request| {
        trace.dispatch_with(request, |_, _| Intervention::Fail(libc::ENOENT), |_, _| {})
    });
    assert!(matches!(
        outcome,
        Outcome::OriginalError {
            errno: libc::ENOENT
        }
    ));
    assert_eq!(trace.attempts.len(), 1);
    assert_eq!(
        trace.attempts[0].request,
        full_request(anchor.as_raw_fd(), c"./admitted").into()
    );
    assert_eq!(trace.attempts[0].native, None);
    assert_eq!(
        trace.attempts[0].returned,
        Some(Observation::Error(libc::ENOENT))
    );
}

#[test]
fn portable_reject_empty_operand() {
    reject_operand(c"");
}

#[test]
fn portable_reject_absolute_operand() {
    reject_operand(c"/absolute");
}

fn field_regular(field: ManifestPathField) {
    let (dir, anchor) = fixture();
    let fd = anchor.as_raw_fd();
    File::create(dir.path().join("program")).unwrap();
    let selected = path_stat(dir.path().join("program"));
    assert_eq!(named_stat(dir.path().join("program")), selected);
    let mut trace = Trace::new(&anchor);
    let result = trace.run(&anchor, field, c"./program");
    let parent = regular(result, selected, c"program", &[]);
    assert!(matches!(parent, ManifestPathParent::BorrowedBase(base) if base.as_raw_fd() == fd));
    trace.original(c"./program", Observation::Metadata(selected));
    assert_eq!(trace.attempts.len(), 3);
    assert_eq!(
        trace.attempts[1].request,
        stat_request(fd, BaseHeldStat).into()
    );
    trace.attempts[1].genuine(Observation::Metadata(path_stat(dir.path())));
    verify_terminal(&trace.attempts[2], fd, c"program", selected);
}

macro_rules! field_tests {
    ($found:ident, $missing:ident, $field:expr) => {
        #[test]
        fn $found() {
            field_regular($field);
        }
        #[test]
        fn $missing() {
            let (_dir, anchor) = fixture();
            original_error(&anchor, $field, c"./missing", libc::ENOENT);
        }
    };
}

field_tests!(
    portable_command_regular,
    portable_command_original_error,
    Command
);
field_tests!(
    portable_build_relative_regular,
    portable_build_relative_original_error,
    Build
);
field_tests!(
    portable_entrypoint_regular,
    portable_entrypoint_original_error,
    Entrypoint
);
field_tests!(
    portable_agent_provider_regular,
    portable_agent_provider_original_error,
    AgentProvider
);

fn lookup(field: ManifestPathField, manifest: &str) {
    let (dir, anchor) = fixture();
    File::create(dir.path().join("program")).unwrap();
    let label = Path::new("diagnostic-only/plugin.kdl");
    let parsed = parse_manifest(label, manifest).unwrap();
    let command = match field {
        Command => match parsed.launch {
            ManifestLaunch::Exec(command) => command,
            other => panic!("expected exec, got {other:?}"),
        },
        Build => parsed.build.unwrap(),
        _ => unreachable!(),
    };
    assert_eq!(command.program, ManifestProgram::Lookup("program".into()));
    assert_eq!(command.args, ["kept"]);
    let declaration = match field {
        Command => Declaration::command(label, &command),
        Build => Declaration::build(label, &command),
        _ => unreachable!(),
    };
    let mut trace = Trace::new(&anchor);
    let result = discover_with(declaration, anchor.as_fd(), |request| {
        trace.dispatch(request)
    })
    .unwrap();
    assert!(matches!(result.outcome, Outcome::Lookup));
    assert_eq!(result.declaration().field(), field);
    assert_eq!(result.declaration().args().unwrap(), ["kept"]);
    assert!(trace.attempts.is_empty());
}

#[test]
fn portable_command_lookup() {
    lookup(Command, "runner \"exec\"\ncommand \"program\" \"kept\"\n");
}

#[test]
fn portable_build_lookup() {
    lookup(
        Build,
        "runner \"python\"\nentrypoint \"program.py\"\nbuild \"program\" \"kept\"\n",
    );
}

fn assert_refused(declaration: Declaration<'_>, anchor: &File, expected: Reason) {
    let mut requests = Vec::new();
    let error = discover_with(declaration, anchor.as_fd(), |request| {
        requests.push(RequestRecord::from(request));
        Err(libc::EIO)
    })
    .unwrap_err();
    assert!(requests.is_empty(), "{requests:?}");
    assert_eq!(error.reason(), expected);
    let original = error.declaration();
    assert_eq!(original.field(), declaration.field());
    assert_eq!(
        original.source_path().as_os_str().as_bytes(),
        declaration.source_path().as_os_str().as_bytes()
    );
    assert!(std::ptr::eq(original.spelling(), declaration.spelling()));
    assert_eq!(original.args(), declaration.args());
}

#[test]
fn typed_discovery_rejects_malformed_spellings_before_native_dispatch() {
    let (_dir, anchor) = fixture();
    let label = Path::new("./diagnostics//../plugin.kdl");
    for spelling in [
        "",
        "/nested/name",
        "nested/",
        "nested/.",
        "nested/..",
        "./bad\0name",
    ] {
        let command = ManifestCommand {
            program: ManifestProgram::RelativePath(spelling.into()),
            args: vec!["kept".into(), "".into()],
        };
        let reason = if spelling.contains('\0') {
            Reason::EmbeddedNul
        } else {
            Reason::MalformedSpelling
        };
        for declaration in [
            Declaration::entrypoint(label, spelling),
            Declaration::agent_provider(label, spelling),
            Declaration::command(label, &command),
            Declaration::build(label, &command),
        ] {
            assert_refused(declaration, &anchor, reason);
        }
    }
    for spelling in ["", ".", ".."] {
        let command = ManifestCommand {
            program: ManifestProgram::Lookup(spelling.into()),
            args: vec!["kept".into()],
        };
        for declaration in [
            Declaration::command(label, &command),
            Declaration::build(label, &command),
        ] {
            assert_refused(declaration, &anchor, Reason::MalformedSpelling);
        }
    }
}

#[test]
fn typed_discovery_checks_decoded_byte_limit_before_nul_or_variant() {
    let (_dir, anchor) = fixture();
    let label = Path::new("./diagnostics//../plugin.kdl");
    let padding = "é".repeat(32_766);
    for (tail, expected_nul, expected_variant) in [
        ("x", Reason::EmbeddedNul, Reason::ProgramVariantMismatch),
        (
            "xx",
            Reason::TooLong {
                actual_bytes: 65_537,
                limit: 65_536,
            },
            Reason::TooLong {
                actual_bytes: 65_537,
                limit: 65_536,
            },
        ),
    ] {
        let with_nul = format!("./{padding}\0{tail}");
        let slash_bearing = format!("./{padding}x{tail}");
        let slashless = format!("xx{padding}x{tail}");
        let byte_len = 65_535 + tail.len();
        assert_eq!(with_nul.len(), byte_len);
        assert_eq!(slash_bearing.len(), byte_len);
        assert_eq!(slashless.len(), byte_len);
        let build = ManifestCommand {
            program: ManifestProgram::RelativePath(with_nul.clone()),
            args: vec!["kept".into()],
        };
        for declaration in [
            Declaration::build(label, &build),
            Declaration::entrypoint(label, &with_nul),
            Declaration::agent_provider(label, &with_nul),
        ] {
            assert_refused(declaration, &anchor, expected_nul);
        }
        if byte_len == 65_537 {
            assert_refused(
                Declaration::entrypoint(label, &slash_bearing),
                &anchor,
                expected_variant,
            );
            assert_refused(
                Declaration::agent_provider(label, &slashless),
                &anchor,
                expected_variant,
            );
        }
        for program in [
            ManifestProgram::Lookup(slash_bearing),
            ManifestProgram::RelativePath(slashless),
        ] {
            let command = ManifestCommand {
                program,
                args: vec!["kept".into()],
            };
            assert_refused(
                Declaration::command(label, &command),
                &anchor,
                expected_variant,
            );
            assert_refused(
                Declaration::build(label, &command),
                &anchor,
                expected_variant,
            );
        }
    }

    let spelling = format!("./{padding}name");
    assert_eq!(spelling.len(), 65_538);
    let spelling = &spelling[..65_536];
    let declaration = Declaration::entrypoint(label, spelling);
    let mut requests = Vec::new();
    let result = discover_with(declaration, anchor.as_fd(), |request| {
        requests.push(RequestRecord::from(request));
        Err(libc::ENAMETOOLONG)
    })
    .unwrap();
    assert_eq!(result.declaration().spelling(), spelling);
    assert!(matches!(
        result.outcome,
        Outcome::OriginalError {
            errno: libc::ENAMETOOLONG
        }
    ));
    assert_eq!(
        requests,
        [full_request(anchor.as_raw_fd(), &cstr(spelling)).into()]
    );
}

#[test]
fn typed_lookup_admits_exactly_65536_bytes_without_native_dispatch() {
    let (_dir, anchor) = fixture();
    let label = Path::new("./diagnostics/plugin.kdl");
    let spelling = "é".repeat(32_768);
    assert_eq!(spelling.len(), 65_536);
    let mut command = ManifestCommand {
        program: ManifestProgram::Lookup(spelling.clone()),
        args: vec!["kept".into()],
    };
    for declaration in [
        Declaration::command(label, &command),
        Declaration::build(label, &command),
    ] {
        let mut requests = Vec::new();
        let result = discover_with(declaration, anchor.as_fd(), |request| {
            requests.push(RequestRecord::from(request));
            Err(libc::EIO)
        })
        .unwrap();
        assert!(requests.is_empty(), "{requests:?}");
        assert!(matches!(result.outcome, Outcome::Lookup));
        assert_eq!(result.declaration().spelling(), spelling);
    }

    command.program = ManifestProgram::Lookup(spelling + "x");
    for declaration in [
        Declaration::command(label, &command),
        Declaration::build(label, &command),
    ] {
        assert_refused(
            declaration,
            &anchor,
            Reason::TooLong {
                actual_bytes: 65_537,
                limit: 65_536,
            },
        );
    }
}

#[test]
fn discovery_formats_unicode_and_explains_the_failure_channel() {
    use super::discover_manifest_path;

    let (dir, anchor) = fixture();
    let label = Path::new("./工房/設定/plugin.kdl");
    let declaration = Declaration::entrypoint(label, "./插件.py");
    let discovery = discover_manifest_path(declaration, anchor.as_fd()).unwrap();
    assert!(matches!(
        discovery.outcome,
        Outcome::OriginalError {
            errno: libc::ENOENT
        }
    ));
    assert_eq!(discovery.declaration().spelling(), "./插件.py");
    assert_eq!(discovery.declaration().source_path(), label);
    assert_eq!(
        discovery.to_string(),
        format!(
            "./工房/設定/plugin.kdl: entrypoint ./插件.py: initial file lookup failed: {}",
            std::io::Error::from_raw_os_error(libc::ENOENT)
        )
    );
    let debug = format!("{discovery:?}");
    assert!(debug.contains(r#"source_path: "./工房/設定/plugin.kdl""#));
    assert!(debug.contains(r#"spelling: "./插件.py""#));
    assert!(debug.contains(&format!("OriginalError {{ errno: {} }}", libc::ENOENT)));

    File::create(dir.path().join("插件.py")).unwrap();
    let discovery = discover_manifest_path(declaration, anchor.as_fd()).unwrap();
    assert!(matches!(discovery.outcome, Outcome::Regular { .. }));
    assert!(discovery
        .to_string()
        .starts_with("./工房/設定/plugin.kdl: entrypoint ./插件.py: Regular"));
    for debug in [format!("{discovery:?}"), format!("{discovery:#?}")] {
        assert!(debug.contains(r#"source_path: "./工房/設定/plugin.kdl""#));
        assert!(debug.contains(r#"spelling: "./插件.py""#));
    }

    let declaration = Declaration::entrypoint(label, "./插件.py/.");
    let error = discover_manifest_path(declaration, anchor.as_fd()).unwrap_err();
    assert_eq!(error.reason(), Reason::MalformedSpelling);
    assert_eq!(
        error.to_string(),
        "./工房/設定/plugin.kdl: entrypoint ./插件.py/.: path must be nonempty and relative, \
         with no NUL, trailing slash or final dot or dot-dot component"
    );
    let lookup = ManifestCommand {
        program: ManifestProgram::Lookup(".".into()),
        args: vec![],
    };
    let error =
        discover_manifest_path(Declaration::build(label, &lookup), anchor.as_fd()).unwrap_err();
    assert_eq!(error.reason(), Reason::MalformedSpelling);
    assert_eq!(
        error.to_string(),
        "./工房/設定/plugin.kdl: build .: lookup program must be nonempty and slashless, \
         with no NUL, and differ from dot and dot-dot"
    );
}

#[test]
fn discovery_views_bound_source_and_spelling_and_omit_argv_and_steps() {
    use super::{discover_manifest_path, tests::renderings};

    let (dir, anchor) = fixture();
    let mut label = b"./label-\xff\n".to_vec();
    label.resize(255, b's');
    label.extend(b"LSourceTail");
    let label_path = Path::new(OsStr::from_bytes(&label));
    let argv = format!("PrivateArgv{}", "a".repeat(7_000));

    fs::create_dir(dir.path().join("d\n")).unwrap();
    File::create(dir.path().join("okRegularTail")).unwrap();
    symlink("okRegularTail", dir.path().join("okTerminalTail")).unwrap();
    symlink(".", dir.path().join("okIntermediateTail")).unwrap();

    let prefix = format!("{}./", "d\n/../".repeat(42));
    assert_eq!(prefix.len(), 254);
    for (program, view) in [
        (
            ManifestProgram::Lookup(format!("\n{}okLookupTail", "p".repeat(253))),
            "Lookup",
        ),
        (
            ManifestProgram::RelativePath(format!("{prefix}okRegularTail")),
            "Regular",
        ),
        (
            ManifestProgram::RelativePath(format!("{prefix}okTerminalTail")),
            "Terminal",
        ),
        (
            ManifestProgram::RelativePath(format!("{prefix}okIntermediateTail/okRegularTail")),
            "Intermediate",
        ),
    ] {
        let spelling = match &program {
            ManifestProgram::Lookup(spelling) | ManifestProgram::RelativePath(spelling) => {
                spelling.clone()
            },
        };
        assert_eq!(spelling.as_bytes()[255], b'k');
        let command = ManifestCommand {
            program,
            args: vec![argv.clone()],
        };
        let result =
            discover_manifest_path(Declaration::command(label_path, &command), anchor.as_fd())
                .unwrap();
        let original = result.declaration();
        assert_eq!(original.source_path().as_os_str().as_bytes(), label);
        assert_eq!(original.spelling(), spelling);
        assert!(std::ptr::eq(
            original.args().unwrap(),
            command.args.as_slice()
        ));
        assert_eq!(original.args().unwrap(), [argv.as_str()]);
        match &result.outcome {
            Outcome::Lookup => assert_eq!(view, "Lookup"),
            Outcome::Regular { steps, .. } => {
                assert_eq!(view, "Regular");
                assert_eq!(steps.len(), 84);
            },
            Outcome::LinkHandoff { role, steps, .. } => {
                assert_eq!(view, format!("{role:?}"));
                assert_eq!(steps.len(), 84);
            },
            other => panic!("expected a successful view, got {other:?}"),
        }
        for rendered in renderings(&result).into_iter().chain(renderings(&original)) {
            assert!(rendered.len() < 5 * 1024, "{}", rendered.len());
            assert!(rendered.contains(r"\xff\n"), "{rendered}");
            assert!(rendered.contains("sL\" [truncated]"), "{rendered}");
            assert!(rendered.contains("ok\" [truncated]"), "{rendered}");
            assert!(!rendered.contains('\u{fffd}'), "{rendered}");
            assert!(!rendered.contains("Tail"), "{rendered}");
            assert!(!rendered.contains("PrivateArgv"), "{rendered}");
        }
        for rendered in renderings(&result.outcome) {
            assert!(rendered.contains(view), "{rendered}");
            assert!(rendered.len() < 5 * 1024, "{}", rendered.len());
            for omitted in ["Tail", "d\\n", "Forward", "Parent", "PrivateArgv"] {
                assert!(!rendered.contains(omitted), "{rendered}");
            }
        }
    }

    let spelling = format!("\0{}okRefusalTail", "p".repeat(253));
    let command = ManifestCommand {
        program: ManifestProgram::Lookup(spelling.clone()),
        args: vec![argv.clone()],
    };
    let error = discover_manifest_path(Declaration::command(label_path, &command), anchor.as_fd())
        .unwrap_err();
    assert_eq!(error.reason(), Reason::EmbeddedNul);
    let original = error.declaration();
    assert_eq!(original.source_path().as_os_str().as_bytes(), label);
    assert_eq!(original.spelling(), spelling);
    assert_eq!(original.args().unwrap(), [argv]);
    for rendered in renderings(&error) {
        assert!(rendered.len() < 5 * 1024, "{}", rendered.len());
        assert!(rendered.contains(r"\xff\n"), "{rendered}");
        assert!(rendered.contains(r"\x00"), "{rendered}");
        assert!(rendered.contains("sL\" [truncated]"), "{rendered}");
        assert!(rendered.contains("ok\" [truncated]"), "{rendered}");
        assert!(!rendered.contains("Tail"), "{rendered}");
        assert!(!rendered.contains("PrivateArgv"), "{rendered}");
    }
}

fn nonregular(anchor: &File, operand: &CStr, expected: Metadata, fields: [ManifestPathField; 2]) {
    let fd = anchor.as_raw_fd();
    let base = held(fd);
    for field in fields {
        let mut trace = Trace::new(anchor);
        trace.limit = 1;
        let outcome = trace.run(anchor, field, operand);
        assert!(
            matches!(outcome, Outcome::Nonregular { initial_selection } if initial_selection == expected)
        );
        trace.original(operand, Observation::Metadata(expected));
        assert_eq!(trace.attempts.len(), 1);
        assert_eq!(held(fd), base);
    }
}

fn fifo(path: &Path) {
    let path = cstr(path.as_os_str().as_bytes());
    let status = unsafe { libc::mkfifo(path.as_ptr(), 0o600) };
    assert_eq!(status, 0, "mkfifo: {}", io::Error::last_os_error());
}

#[test]
fn portable_initial_nonregular_direct() {
    let (dir, anchor) = fixture();
    fs::create_dir(dir.path().join("directory")).unwrap();
    fifo(&dir.path().join("fifo"));
    let directory = path_stat(dir.path().join("directory"));
    let fifo = path_stat(dir.path().join("fifo"));
    assert_eq!(directory.file_type, libc::S_IFDIR);
    assert_eq!(fifo.file_type, libc::S_IFIFO);
    nonregular(&anchor, c"./directory", directory, [Entrypoint, Command]);
    nonregular(&anchor, c"./fifo", fifo, [Build, AgentProvider]);
}

#[test]
fn portable_initial_nonregular_link() {
    let (dir, anchor) = fixture();
    fifo(&dir.path().join("fifo"));
    symlink("fifo", dir.path().join("linked")).unwrap();
    let expected = path_stat(dir.path().join("fifo"));
    assert_eq!(expected.file_type, libc::S_IFIFO);
    assert_eq!(path_stat(dir.path().join("linked")), expected);
    assert_eq!(
        named_stat(dir.path().join("linked")).file_type,
        libc::S_IFLNK
    );
    nonregular(&anchor, c"./linked", expected, [Command, AgentProvider]);
}

#[test]
fn portable_original_native_errors() {
    let (dir, anchor) = fixture();
    File::create(dir.path().join("file")).unwrap();
    symlink("loop", dir.path().join("loop")).unwrap();
    for (operand, raw) in [
        (c"./missing", libc::ENOENT),
        (c"./file/child", libc::ENOTDIR),
        (c"./loop", libc::ELOOP),
        (c"./file/../file", libc::ENOTDIR),
    ] {
        original_error(&anchor, AgentProvider, operand, raw);
    }
    let limit = unsafe { libc::fpathconf(anchor.as_raw_fd(), libc::_PC_NAME_MAX) };
    assert!(
        limit > 0,
        "fixture filesystem must report a finite name limit"
    );
    let component = cstr(vec![b'x'; usize::try_from(limit).unwrap() + 1]);
    original_error(&anchor, Entrypoint, &component, libc::ENAMETOOLONG);
    let complete = cstr(format!("{}file", "./".repeat(libc::PATH_MAX as usize)));
    original_error(&anchor, Build, &complete, libc::ENAMETOOLONG);
}

#[test]
fn portable_same_directory_native_names() {
    let (dir, anchor) = fixture();
    let base = path_stat(dir.path());
    let fd = anchor.as_raw_fd();
    for (operand, name) in [
        (c"plain", c"plain"),
        (c"././a\\b", c"a\\b"),
        (c".//é.py", c"é.py"),
    ] {
        let absolute = dir.path().join(OsStr::from_bytes(name.to_bytes()));
        File::create(&absolute).unwrap();
        let expected = path_stat(&absolute);
        assert_eq!(named_stat(&absolute), expected);
        let mut trace = Trace::new(&anchor);
        {
            let result = trace.run(&anchor, AgentProvider, operand);
            let parent = regular(result, expected, name, &[]);
            assert!(
                matches!(parent, ManifestPathParent::BorrowedBase(borrowed) if borrowed.as_raw_fd() == fd)
            );
            assert_eq!(held(parent.as_fd().as_raw_fd()), base);
        }
        trace.original(operand, Observation::Metadata(expected));
        assert_eq!(trace.attempts.len(), 3);
        verify_terminal(&trace.attempts[2], fd, name, expected);
        assert_eq!(held(fd), base);
    }
}

fn chronology_fixture() -> (TempDir, File) {
    let (dir, anchor) = fixture();
    fs::create_dir(dir.path().join("step")).unwrap();
    fs::create_dir(dir.path().join("selected")).unwrap();
    File::create(dir.path().join("selected/plugin.py")).unwrap();
    (dir, anchor)
}

fn chronology(dir: &TempDir, anchor: &File, operand: &CStr) -> usize {
    let fd = anchor.as_raw_fd();
    let base = path_stat(dir.path());
    let step_path = dir.path().join("step");
    let step = named_stat(&step_path);
    let step_witness = File::open(&step_path).unwrap();
    assert_eq!(held(step_witness.as_raw_fd()), step);
    let up = witness_stat(step_witness.as_raw_fd(), Some(c".."), 0).unwrap();
    assert_eq!(up, base);
    let selected = named_stat(dir.path().join("selected"));
    let selected_witness = File::open(dir.path().join("selected")).unwrap();
    assert_eq!(held(selected_witness.as_raw_fd()), selected);
    let initial = witness_stat(fd, Some(operand), 0).unwrap();
    assert_eq!(initial, named_stat(dir.path().join("selected/plugin.py")));

    let mut trace = Trace::new(anchor);
    let result = trace.run(anchor, Command, operand);
    trace.original(operand, Observation::Metadata(initial));
    assert_eq!(trace.attempts.len(), 11);
    assert_eq!(
        trace.attempts[1].request,
        stat_request(fd, BaseHeldStat).into()
    );
    trace.attempts[1].genuine(Observation::Metadata(base));
    let step_fd = verify_forward(&trace.attempts[2..5], fd, c"step", step);
    let up_fd = verify_parent(&trace.attempts[5..7], step_fd, up);
    assert_ne!(up_fd, fd);
    let reached = verify_forward(&trace.attempts[7..10], up_fd, c"selected", selected);
    verify_terminal(&trace.attempts[10], reached, c"plugin.py", initial);
    let expected = [
        forward(c"step", 2, base, step),
        parent_step(
            operand.to_bytes().len() - "../selected/plugin.py".len(),
            step,
            up,
        ),
        forward(
            c"selected",
            operand.to_bytes().len() - "selected/plugin.py".len(),
            up,
            selected,
        ),
    ];
    let parent = regular(result, initial, c"plugin.py", &expected);
    assert!(matches!(parent, ManifestPathParent::OwnedReached(_)));
    assert_eq!(parent.as_fd().as_raw_fd(), reached);
    assert_eq!(held(reached), selected);
    drop(parent);
    assert_eq!(held(fd), base);
    trace.attempts.len()
}

#[test]
fn portable_forward_parent_chronology() {
    let (dir, anchor) = chronology_fixture();
    chronology(&dir, &anchor, c"./step//./../selected/plugin.py");
}

fn sibling_fixture() -> (TempDir, File) {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("tools")).unwrap();
    fs::create_dir(dir.path().join("shared")).unwrap();
    File::create(dir.path().join("tools/plugin.py")).unwrap();
    File::create(dir.path().join("shared/plugin.py")).unwrap();
    let tools = File::open(dir.path().join("tools")).unwrap();
    (dir, tools)
}

#[test]
fn portable_git_sibling() {
    let (dir, anchor) = sibling_fixture();
    let base = held(anchor.as_raw_fd());
    let parent = path_stat(dir.path());
    let shared = named_stat(dir.path().join("shared"));
    let expected = path_stat(dir.path().join("shared/plugin.py"));
    assert_ne!(expected, path_stat(dir.path().join("tools/plugin.py")));
    let mut trace = Trace::new(&anchor);
    let outcome = trace.run(&anchor, Entrypoint, c"../shared/plugin.py");
    let reached = regular(
        outcome,
        expected,
        c"plugin.py",
        &[
            parent_step(0, base, parent),
            forward(c"shared", 3, parent, shared),
        ],
    );
    assert_eq!(held(reached.as_fd().as_raw_fd()), shared);
    assert_ne!(shared, base);
    trace.original(c"../shared/plugin.py", Observation::Metadata(expected));
    assert_eq!(trace.attempts.len(), 8);
    let up_fd = verify_parent(&trace.attempts[2..4], anchor.as_raw_fd(), parent);
    let shared_fd = verify_forward(&trace.attempts[4..7], up_fd, c"shared", shared);
    assert_eq!(reached.as_fd().as_raw_fd(), shared_fd);
    verify_terminal(&trace.attempts[7], shared_fd, c"plugin.py", expected);
    drop(reached);
    assert_eq!(held(anchor.as_raw_fd()), base);
}

#[test]
fn portable_explicit_parent_same_identity() {
    let (dir, anchor) = sibling_fixture();
    let fd = anchor.as_raw_fd();
    let base = held(fd);
    let up = path_stat(dir.path());
    let shared = named_stat(dir.path().join("shared"));
    let expected = path_stat(dir.path().join("shared/plugin.py"));
    assert_ne!(up, base);
    let operand = c"../shared/plugin.py";
    let mut trace = Trace::new(&anchor);
    let result = run(&anchor, Build, operand, |request| {
        trace.dispatch_with(
            request,
            |request, prefix| {
                if prefix.len() == 3 {
                    assert_eq!(
                        prefix[2].request,
                        open_request(fd, ParentSearchOpen, c"..").into()
                    );
                    assert_eq!(request, stat_request(prefix[2].opened(), ParentHeldStat));
                    // Supply the caller's actual identity as the controlled observation.
                    assert_eq!(held(fd), base);
                    Intervention::ReplaceMetadata(base)
                } else {
                    Intervention::Native
                }
            },
            |_, _| {},
        )
    });
    let reached = regular(
        result,
        expected,
        c"plugin.py",
        &[
            parent_step(0, base, base),
            forward(c"shared", 3, base, shared),
        ],
    );
    trace.original(operand, Observation::Metadata(expected));
    assert_eq!(trace.attempts.len(), 8);
    assert_eq!(trace.attempts[3].native, Some(Observation::Metadata(up)));
    let up_fd = trace.attempts[2].opened();
    assert_ne!(up_fd, fd);
    let shared_fd = verify_forward(&trace.attempts[4..7], up_fd, c"shared", shared);
    assert_eq!(held(reached.as_fd().as_raw_fd()), shared);
    verify_terminal(&trace.attempts[7], shared_fd, c"plugin.py", expected);
    drop(reached);
    assert_eq!(held(fd), base);
}

fn link_handoff(
    role: ManifestPathLinkRole,
    fields: [ManifestPathField; 2],
    operand: &CStr,
    name: &CStr,
) {
    let (dir, anchor) = sibling_fixture();
    let fd = anchor.as_raw_fd();
    let base = held(fd);
    let up = path_stat(dir.path());
    let links = dir.path().join("links");
    fs::create_dir(&links).unwrap();
    symlink("../shared", links.join("hop")).unwrap();
    symlink("../shared/plugin.py", links.join("plugin-link.py")).unwrap();
    let reached = path_stat(&links);
    let link = named_stat(links.join(OsStr::from_bytes(name.to_bytes())));
    assert_eq!(link.file_type, libc::S_IFLNK);
    let expected = path_stat(dir.path().join("shared/plugin.py"));
    assert_eq!(witness_stat(fd, Some(operand), 0), Ok(expected));
    for field in fields {
        let mut trace = Trace::new(&anchor);
        let outcome = trace.run(&anchor, field, operand);
        let Outcome::LinkHandoff {
            initial_selection,
            named,
            role: actual_role,
            name: actual_name,
            steps,
            parent,
        } = outcome
        else {
            panic!("expected link handoff, got {outcome:?}");
        };
        assert_eq!(initial_selection, expected);
        assert_eq!(named, link);
        assert_eq!(actual_role, role);
        assert_eq!(actual_name.as_c_str(), name);
        assert_eq!(
            steps,
            [parent_step(0, base, up), forward(c"links", 3, up, reached)]
        );
        trace.original(operand, Observation::Metadata(expected));
        assert_eq!(trace.attempts.len(), 8);
        let up_fd = verify_parent(&trace.attempts[2..4], fd, up);
        let reached_fd = verify_forward(&trace.attempts[4..7], up_fd, c"links", reached);
        let phase = match role {
            ManifestPathLinkRole::Intermediate => ForwardNamedStat,
            ManifestPathLinkRole::Terminal => TerminalNamedStat,
        };
        assert_eq!(
            trace.attempts[7].request,
            named_request(reached_fd, phase, name).into()
        );
        trace.attempts[7].genuine(Observation::Metadata(link));
        assert_eq!(parent.as_fd().as_raw_fd(), reached_fd);
        assert_eq!(held(reached_fd), reached);
        assert_ne!(reached, base);
        drop(parent);
        assert_eq!(held(fd), base);
    }
}

#[test]
fn portable_intermediate_link() {
    link_handoff(
        ManifestPathLinkRole::Intermediate,
        [Command, AgentProvider],
        c"../links/hop/plugin.py",
        c"hop",
    );
}

#[test]
fn portable_terminal_link() {
    link_handoff(
        ManifestPathLinkRole::Terminal,
        [Build, Entrypoint],
        c"../links/plugin-link.py",
        c"plugin-link.py",
    );
}

#[test]
fn portable_ambient_denial() {
    let (dir, anchor) = chronology_fixture();
    let fd = anchor.as_raw_fd();
    for rejected in [
        full_request(fd, c"/proc/self/fd"),
        full_request(libc::AT_FDCWD, c"./ambient"),
        full_request(RawFd::MAX, c"./unknown-fd"),
        named_request(fd, ForwardNamedStat, c"./multiple/components"),
    ] {
        let mut trace = Trace::new(&anchor);
        assert!(matches!(trace.dispatch(rejected), Err(libc::EPERM)));
        assert_eq!(trace.attempts.len(), 1);
        assert_eq!(trace.attempts[0].request, rejected.into());
        assert_eq!(trace.attempts[0].native, None);
        assert_eq!(trace.attempts[0].returned, Some(Observation::Rejected));
    }
    chronology(&dir, &anchor, c"./step//./../selected/plugin.py");
}

#[test]
fn portable_near_native_relative_limit() {
    let (dir, anchor) = chronology_fixture();
    let fd = anchor.as_raw_fd();
    let prefix = "./step/";
    let suffix = "../selected/plugin.py";
    let make_operand = |len: usize| {
        let padding = len - prefix.len() - suffix.len();
        let extra_slash = if padding.is_multiple_of(2) { "" } else { "/" };
        cstr(format!(
            "{prefix}{}{extra_slash}{suffix}",
            "./".repeat(padding / 2)
        ))
    };
    let expected = path_stat(dir.path().join("selected/plugin.py"));
    let sample = |len| witness_stat(fd, Some(&make_operand(len)), 0);
    let mut low = prefix.len() + suffix.len();
    let mut high = 2 * libc::PATH_MAX as usize;
    let short = make_operand(low);
    assert_eq!(sample(low), Ok(expected));
    assert_eq!(sample(high), Err(libc::ENAMETOOLONG));
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        match sample(middle) {
            Ok(value) => {
                assert_eq!(value, expected);
                low = middle;
            },
            Err(libc::ENAMETOOLONG) => high = middle,
            other => panic!("unexpected native boundary result at {middle} bytes: {other:?}"),
        }
    }
    assert_eq!(sample(low), Ok(expected));
    assert_eq!(sample(high), Err(libc::ENAMETOOLONG));
    eprintln!(
        "native relative boundary: {low} bytes succeeded, {high} bytes returned ENAMETOOLONG"
    );
    let long = make_operand(low);
    assert_eq!(long.to_bytes().len(), low);
    assert_eq!(
        chronology(&dir, &anchor, &short),
        chronology(&dir, &anchor, &long)
    );
}

#[test]
fn portable_prepared_cstr_nonutf8_names() {
    let (dir, anchor) = fixture();
    let raw_dir = c"raw-\xff";
    let raw_file = c"plugin-\xfe.py";
    let name_path = |name: &CStr| dir.path().join(OsStr::from_bytes(name.to_bytes()));
    let ascii_dir = c"ascii-directory";
    let ascii_file = c"ascii-plugin.py";
    fs::create_dir(name_path(ascii_dir)).unwrap();
    File::create(name_path(ascii_dir).join("ascii-plugin.py")).unwrap();
    let raw_dir_path = name_path(raw_dir);
    let raw_file_path = raw_dir_path.join(OsStr::from_bytes(raw_file.to_bytes()));
    let creation = fs::create_dir(&raw_dir_path).and_then(|()| File::create(&raw_file_path));
    let (real_dir, real_file, mapped) = match creation {
        Ok(_) => (raw_dir, raw_file, false),
        Err(error) if error.raw_os_error() == Some(libc::EILSEQ) => (ascii_dir, ascii_file, true),
        other => panic!("raw name setup failed: {other:?}"),
    };
    let absolute_dir = name_path(real_dir);
    let absolute_file = absolute_dir.join(OsStr::from_bytes(real_file.to_bytes()));
    let base = held(anchor.as_raw_fd());
    let named = named_stat(&absolute_dir);
    assert_eq!(named, held(File::open(&absolute_dir).unwrap().as_raw_fd()));
    let expected = path_stat(&absolute_file);
    assert_eq!(named_stat(absolute_file), expected);
    let operand = c"./raw-\xff//./plugin-\xfe.py";
    let mut trace = Trace::new(&anchor);
    let outcome = discover_relative_with(anchor.as_fd(), operand, |request| {
        trace.dispatch_with(
            request,
            |request, prefix| {
                let fd = anchor.as_raw_fd();
                let replacement = match prefix.len() {
                    0 => {
                        assert_eq!(request, full_request(fd, operand));
                        Some(c"./ascii-directory//./ascii-plugin.py")
                    },
                    1 => {
                        assert_eq!(request, stat_request(fd, BaseHeldStat));
                        None
                    },
                    2 => {
                        assert_eq!(request, named_request(fd, ForwardNamedStat, raw_dir));
                        Some(ascii_dir)
                    },
                    3 => {
                        assert_eq!(request, open_request(fd, ForwardSearchOpen, raw_dir));
                        Some(ascii_dir)
                    },
                    4 => {
                        assert_eq!(request, stat_request(prefix[3].opened(), ForwardHeldStat));
                        None
                    },
                    5 => {
                        assert_eq!(
                            request,
                            named_request(prefix[3].opened(), TerminalNamedStat, raw_file)
                        );
                        Some(ascii_file)
                    },
                    _ => panic!("unexpected request: {request:?}"),
                };
                match replacement {
                    Some(replacement) if mapped => Intervention::Substitute(replacement),
                    _ => Intervention::Native,
                }
            },
            |_, _| {},
        )
    });
    trace.original(operand, Observation::Metadata(expected));
    assert_eq!(trace.attempts.len(), 6);
    let child = verify_forward(&trace.attempts[2..5], anchor.as_raw_fd(), raw_dir, named);
    verify_terminal(&trace.attempts[5], child, raw_file, expected);
    let reached = regular(
        outcome,
        expected,
        raw_file,
        &[forward(raw_dir, 2, base, named)],
    );
    assert_eq!(reached.as_fd().as_raw_fd(), child);
    assert_eq!(held(child), named);
    drop(reached);
    assert_eq!(held(anchor.as_raw_fd()), base);
    eprintln!(
        "raw native names: {}",
        if mapped {
            "controlled encoding fallback"
        } else {
            "native"
        }
    );
    dir.close().unwrap();
}

const CENSUS_MARKER: &str = "YINZ_MANIFEST_PATH_CENSUS_CASE";
const CASE_PREFIX: &str = "plugin_manifest::path_tests::";
const FD_CEILING: usize = 2;
const CALLER_HEADROOM: usize = 8;

fn isolated(case: &str, test: impl FnOnce(Census)) {
    let full_case = format!("{CASE_PREFIX}{case}");
    if std::env::var(CENSUS_MARKER).as_deref() == Ok(&full_case) {
        test(Census::capped());
        println!("completed descriptor census for {full_case}");
        return;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &full_case, "--nocapture"])
        .env(CENSUS_MARKER, &full_case)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success()
            && stdout.contains(&format!("completed descriptor census for {full_case}")),
        "{full_case} child status {}\n{stdout}\n{stderr}",
        output.status,
    );
    print!("{stdout}");
    eprint!("{stderr}");
}

type Inventory = BTreeMap<RawFd, Metadata>;

struct Census {
    limit: RawFd,
}

impl Census {
    fn capped() -> Self {
        let mut limits = MaybeUninit::<libc::rlimit>::uninit();
        assert_eq!(
            unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, limits.as_mut_ptr()) },
            0
        );
        let mut limits = unsafe { limits.assume_init() };
        limits.rlim_cur = limits.rlim_max.min(64);
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limits) }, 0);
        let census = Self {
            limit: RawFd::try_from(limits.rlim_cur).unwrap(),
        };
        assert!(census.inventory().len() + FD_CEILING + CALLER_HEADROOM < census.limit as usize);
        census
    }

    fn inventory(&self) -> Inventory {
        (0..self.limit)
            .filter_map(|fd| {
                if unsafe { libc::fcntl(fd, libc::F_GETFD) } == -1 {
                    assert_eq!(errno(), libc::EBADF);
                    None
                } else {
                    Some((fd, held(fd)))
                }
            })
            .collect()
    }

    fn restored(&self, baseline: &Inventory, released: &[RawFd]) {
        for fd in released {
            assert_eq!(
                unsafe { libc::fcntl(*fd, libc::F_GETFD) },
                -1,
                "descriptor {fd} is still live"
            );
            assert_eq!(errno(), libc::EBADF);
        }
        assert_eq!(&self.inventory(), baseline);
    }
}

fn new_directories(baseline: &Inventory, sample: &Inventory) -> Inventory {
    for (fd, metadata) in baseline {
        assert_eq!(
            sample.get(fd),
            Some(metadata),
            "baseline descriptor {fd} was lost"
        );
    }
    sample
        .iter()
        .filter_map(|(&fd, &metadata)| {
            if baseline.contains_key(&fd) {
                None
            } else {
                assert_eq!(
                    metadata.file_type,
                    libc::S_IFDIR,
                    "unexpected new descriptor {fd}"
                );
                Some((fd, metadata))
            }
        })
        .collect()
}

fn within_ceiling(baseline: &Inventory, sample: &Inventory) -> bool {
    new_directories(baseline, sample).len() <= FD_CEILING
}

struct Fault {
    index: usize,
    phase: ManifestPathPhase,
    component: Option<(&'static CStr, usize)>,
    errno: i32,
}

impl Fault {
    fn request(&self, anchor: RawFd, prefix: &[Attempt]) -> Request<'static> {
        match self.phase {
            BaseHeldStat => stat_request(anchor, self.phase),
            ParentSearchOpen | ForwardSearchOpen => {
                open_request(prefix[3].opened(), self.phase, self.component.unwrap().0)
            },
            ParentHeldStat | ForwardHeldStat => {
                stat_request(prefix.last().unwrap().opened(), self.phase)
            },
            ForwardNamedStat | TerminalNamedStat => {
                named_request(prefix[3].opened(), self.phase, self.component.unwrap().0)
            },
        }
    }

    fn inject(&self, anchor: RawFd, request: Request<'_>, prefix: &[Attempt]) -> Intervention {
        if prefix.len() == self.index {
            assert_eq!(request, self.request(anchor, prefix));
            Intervention::Fail(self.errno)
        } else {
            Intervention::Native
        }
    }

    fn verify(&self, outcome: Outcome<'_>, trace: &Trace, operand: &CStr, original: Metadata) {
        let Outcome::AuxiliaryError {
            initial_selection,
            error,
        } = outcome
        else {
            panic!("expected reached auxiliary error, got {outcome:?}");
        };
        assert_eq!(initial_selection, original);
        if let Aux::Io {
            component: Some(component),
            ..
        } = &error
        {
            assert_eq!(&operand.to_bytes()[component.range()], component.as_bytes());
        }
        assert_eq!(
            error,
            Aux::Io {
                phase: self.phase,
                component: self.component.map(|(name, start)| component(name, start)),
                errno: self.errno,
            }
        );
        assert_eq!(trace.attempts.len(), self.index + 1);
        let last = &trace.attempts[self.index];
        assert_eq!(
            last.request,
            self.request(trace.anchor, &trace.attempts[..self.index])
                .into()
        );
        assert_eq!(last.native, None);
        assert_eq!(last.returned, Some(Observation::Error(self.errno)));
    }
}

struct SampledTrace {
    trace: Trace,
    at_acquisition: Vec<Inventory>,
    at_last_request: Inventory,
}

fn sampled_run<'a>(
    census: &Census,
    anchor: &'a File,
    field: ManifestPathField,
    operand: &CStr,
    before: impl Fn(Request<'_>, &[Attempt]) -> Intervention,
) -> (Outcome<'a>, SampledTrace) {
    let mut trace = Trace::new(anchor);
    let mut at_acquisition = Vec::new();
    let mut at_last_request = Inventory::new();
    let outcome = run(anchor, field, operand, |request| {
        trace.dispatch_with(request, &before, |attempt, _| {
            at_last_request = census.inventory();
            if matches!(attempt.returned, Some(Observation::Directory(_))) {
                at_acquisition.push(at_last_request.clone());
            }
        })
    });
    (
        outcome,
        SampledTrace {
            trace,
            at_acquisition,
            at_last_request,
        },
    )
}

impl SampledTrace {
    fn verify_slots(&self, census: &Census, baseline: &Inventory, acquired: &[(RawFd, Metadata)]) {
        let released: Vec<_> = acquired.iter().map(|(fd, _)| *fd).collect();
        census.restored(baseline, &released);
        assert_eq!(self.at_acquisition.len(), acquired.len());
        for (index, sample) in self.at_acquisition.iter().enumerate() {
            let expected: Inventory = acquired[..=index].iter().copied().collect();
            assert_eq!(new_directories(baseline, sample), expected);
        }
        assert_eq!(
            new_directories(baseline, &self.at_last_request),
            acquired.iter().copied().collect(),
        );
    }
}

fn forward_fixture() -> (TempDir, File) {
    let (dir, anchor) = fixture();
    fs::create_dir_all(dir.path().join("prior/child")).unwrap();
    File::create(dir.path().join("prior/child/plugin.py")).unwrap();
    File::create(dir.path().join("prior/plugin.py")).unwrap();
    (dir, anchor)
}

fn verify_selection(trace: &Trace, operand: &CStr, initial: Metadata, base: Metadata) {
    trace.original(operand, Observation::Metadata(initial));
    assert_eq!(
        trace.attempts[1].request,
        stat_request(trace.anchor, BaseHeldStat).into()
    );
    trace.attempts[1].genuine(Observation::Metadata(base));
}

fn forward_io(census: Census, fault: Fault, field: ManifestPathField, operand: &CStr) {
    let (dir, anchor) = forward_fixture();
    let fd = anchor.as_raw_fd();
    let base = held(fd);
    let prior = named_stat(dir.path().join("prior"));
    let child = named_stat(dir.path().join("prior/child"));
    let initial = path_stat(dir.path().join(OsStr::from_bytes(operand.to_bytes())));
    assert_eq!(
        initial,
        named_stat(dir.path().join(OsStr::from_bytes(operand.to_bytes())))
    );
    let baseline = census.inventory();

    let (outcome, sampled) = sampled_run(&census, &anchor, field, operand, |request, prefix| {
        fault.inject(fd, request, prefix)
    });
    let trace = &sampled.trace;
    fault.verify(outcome, trace, operand, initial);
    verify_selection(trace, operand, initial, base);
    let prior_fd = verify_forward(&trace.attempts[2..5], fd, c"prior", prior);
    let mut acquired = vec![(prior_fd, prior)];
    if matches!(fault.phase, ForwardSearchOpen | ForwardHeldStat) {
        assert_eq!(
            trace.attempts[5].request,
            named_request(prior_fd, ForwardNamedStat, c"child").into()
        );
        trace.attempts[5].genuine(Observation::Metadata(child));
    }
    if fault.phase == ForwardHeldStat {
        assert_eq!(
            trace.attempts[6].request,
            open_request(prior_fd, ForwardSearchOpen, c"child").into()
        );
        let child_fd = trace.attempts[6].opened();
        trace.attempts[6].genuine(Observation::Directory(child_fd));
        acquired.push((child_fd, child));
    }
    sampled.verify_slots(&census, &baseline, &acquired);
    assert_eq!(held(fd), base);
}

#[test]
fn portable_named_forward_stat_io() {
    isolated("portable_named_forward_stat_io", |census| {
        forward_io(
            census,
            Fault {
                index: 5,
                phase: ForwardNamedStat,
                component: Some((c"child", 8)),
                errno: libc::EIO,
            },
            Entrypoint,
            c"./prior/child/plugin.py",
        );
    });
}

#[test]
fn portable_forward_search_open_io() {
    isolated("portable_forward_search_open_io", |census| {
        forward_io(
            census,
            Fault {
                index: 6,
                phase: ForwardSearchOpen,
                component: Some((c"child", 8)),
                errno: libc::ELOOP,
            },
            AgentProvider,
            c"./prior/child/plugin.py",
        );
    });
}

#[test]
fn portable_held_child_stat_io() {
    isolated("portable_held_child_stat_io", |census| {
        forward_io(
            census,
            Fault {
                index: 7,
                phase: ForwardHeldStat,
                component: Some((c"child", 8)),
                errno: libc::EIO,
            },
            Command,
            c"./prior/child/plugin.py",
        );
    });
}

#[test]
fn portable_later_identical_component_retains_its_range_after_held_stat_failure() {
    isolated(
        "portable_later_identical_component_retains_its_range_after_held_stat_failure",
        |census| {
            let (dir, anchor) = fixture();
            fs::create_dir_all(dir.path().join("d/d")).unwrap();
            File::create(dir.path().join("d/d/name")).unwrap();
            let fd = anchor.as_raw_fd();
            let base = held(fd);
            let first = named_stat(dir.path().join("d"));
            let second = named_stat(dir.path().join("d/d"));
            let original = named_stat(dir.path().join("d/d/name"));
            let operand = c"./d//./d/name";
            assert_eq!(witness_stat(fd, Some(operand), 0), Ok(original));
            assert_eq!(&operand.to_bytes()[2..3], b"d");
            assert_eq!(&operand.to_bytes()[7..8], b"d");

            let fault = Fault {
                index: 7,
                phase: ForwardHeldStat,
                component: Some((c"d", 7)),
                errno: libc::EIO,
            };
            let baseline = census.inventory();
            let (outcome, sampled) =
                sampled_run(&census, &anchor, Command, operand, |request, prefix| {
                    fault.inject(fd, request, prefix)
                });
            let trace = &sampled.trace;
            fault.verify(outcome, trace, operand, original);
            verify_selection(trace, operand, original, base);
            let first_fd = verify_forward(&trace.attempts[2..5], fd, c"d", first);
            assert_eq!(
                trace.attempts[5].request,
                named_request(first_fd, ForwardNamedStat, c"d").into()
            );
            trace.attempts[5].genuine(Observation::Metadata(second));
            assert_eq!(
                trace.attempts[6].request,
                open_request(first_fd, ForwardSearchOpen, c"d").into()
            );
            let second_fd = trace.attempts[6].opened();
            trace.attempts[6].genuine(Observation::Directory(second_fd));
            sampled.verify_slots(
                &census,
                &baseline,
                &[(first_fd, first), (second_fd, second)],
            );
            assert_eq!(held(fd), base);
        },
    );
}

#[test]
fn portable_terminal_named_stat_io() {
    isolated("portable_terminal_named_stat_io", |census| {
        forward_io(
            census,
            Fault {
                index: 5,
                phase: TerminalNamedStat,
                component: Some((c"plugin.py", 8)),
                errno: libc::ENOENT,
            },
            Build,
            c"./prior/plugin.py",
        );
    });
}

fn parent_io(census: Census, fault: Fault, field: ManifestPathField) {
    let (dir, anchor) = chronology_fixture();
    let fd = anchor.as_raw_fd();
    let base = path_stat(dir.path());
    let named_step = named_stat(dir.path().join("step"));
    let step_witness = File::open(dir.path().join("step")).unwrap();
    let parent_witness = File::open(dir.path()).unwrap();
    assert_eq!(held(step_witness.as_raw_fd()), named_step);
    let up = witness_stat(step_witness.as_raw_fd(), Some(c".."), 0).unwrap();
    assert_eq!(held(parent_witness.as_raw_fd()), up);
    let original = path_stat(dir.path().join("selected/plugin.py"));
    let operand = c"./step/../selected/plugin.py";
    assert_eq!(witness_stat(fd, Some(operand), 0), Ok(original));
    let baseline = census.inventory();

    let (outcome, sampled) = sampled_run(&census, &anchor, field, operand, |request, prefix| {
        fault.inject(fd, request, prefix)
    });
    let trace = &sampled.trace;
    fault.verify(outcome, trace, operand, original);
    trace.original(operand, Observation::Metadata(original));
    let mut acquired = Vec::new();
    if fault.phase != BaseHeldStat {
        verify_selection(trace, operand, original, base);
        let step_fd = verify_forward(&trace.attempts[2..5], fd, c"step", named_step);
        acquired.push((step_fd, named_step));
        if fault.phase == ParentHeldStat {
            let up_fd = trace.attempts[5].opened();
            trace.attempts[5].genuine(Observation::Directory(up_fd));
            assert_eq!(
                trace.attempts[5].request,
                open_request(step_fd, ParentSearchOpen, c"..").into()
            );
            assert_ne!(up_fd, fd);
            assert_ne!(up_fd, step_fd);
            acquired.push((up_fd, up));
        }
    }
    sampled.verify_slots(&census, &baseline, &acquired);
    assert_eq!(held(fd), base);
    assert_eq!(held(step_witness.as_raw_fd()), named_step);
    assert_eq!(held(parent_witness.as_raw_fd()), up);
}

#[test]
fn portable_base_held_stat_io() {
    isolated("portable_base_held_stat_io", |census| {
        parent_io(
            census,
            Fault {
                index: 1,
                phase: BaseHeldStat,
                component: None,
                errno: libc::EIO,
            },
            Entrypoint,
        );
    });
}

#[test]
fn portable_parent_search_open_io() {
    isolated("portable_parent_search_open_io", |census| {
        parent_io(
            census,
            Fault {
                index: 5,
                phase: ParentSearchOpen,
                component: Some((c"..", 7)),
                errno: libc::EACCES,
            },
            Command,
        );
    });
}

#[test]
fn portable_parent_held_stat_io() {
    isolated("portable_parent_held_stat_io", |census| {
        parent_io(
            census,
            Fault {
                index: 6,
                phase: ParentHeldStat,
                component: Some((c"..", 7)),
                errno: libc::EIO,
            },
            Build,
        );
    });
}

#[derive(Clone, Copy)]
enum Conflict {
    Device,
    Type,
    DifferentObject,
}

enum ForwardConflict {
    NamedType,
    Held(Conflict),
}

fn conflicting_identity(real: Metadata, conflict: Conflict, file_type: libc::mode_t) -> Metadata {
    match conflict {
        Conflict::Device => Metadata {
            device: real.device ^ 1,
            ..real
        },
        Conflict::Type => Metadata { file_type, ..real },
        Conflict::DifferentObject => {
            unreachable!("separate stationary objects supply their own metadata")
        },
    }
}

fn forward_disagreement(census: &Census, conflict: ForwardConflict) {
    let (dir, anchor) = forward_fixture();
    let fd = anchor.as_raw_fd();
    let base = held(fd);
    let prior_path = dir.path().join("prior");
    let child_path = prior_path.join("child");
    let alternate_path = prior_path.join("alternate");
    fs::create_dir(&alternate_path).unwrap();
    let prior = named_stat(&prior_path);
    let named = named_stat(&child_path);
    let child_witness = File::open(&child_path).unwrap();
    let alternate_witness = File::open(&alternate_path).unwrap();
    let alternate = named_stat(&alternate_path);
    assert_eq!(held(child_witness.as_raw_fd()), named);
    assert_eq!(named.file_type, libc::S_IFDIR);
    assert_eq!(held(alternate_witness.as_raw_fd()), alternate);
    assert_ne!(named, alternate);
    let initial = path_stat(child_path.join("plugin.py"));
    let operand = c"./prior/child/plugin.py";
    assert_eq!(witness_stat(fd, Some(operand), 0), Ok(initial));
    let (compared_named, real_held, compared_held) = match conflict {
        ForwardConflict::NamedType => (
            Metadata {
                file_type: libc::S_IFREG,
                ..named
            },
            named,
            named,
        ),
        ForwardConflict::Held(Conflict::DifferentObject) => (named, alternate, alternate),
        ForwardConflict::Held(conflict) => (
            named,
            named,
            conflicting_identity(named, conflict, libc::S_IFREG),
        ),
    };

    let baseline = census.inventory();
    let mut control = Trace::new(&anchor);
    let ordinary = control.run(&anchor, AgentProvider, operand);
    let parent = regular(
        ordinary,
        initial,
        c"plugin.py",
        &[
            forward(c"prior", 2, base, prior),
            forward(c"child", 8, prior, named),
        ],
    );
    assert_eq!(held(parent.as_fd().as_raw_fd()), named);
    drop(parent);
    census.restored(&baseline, &[]);

    let (outcome, sampled) = sampled_run(
        census,
        &anchor,
        AgentProvider,
        operand,
        |request, prefix| match prefix.len() {
            5 if compared_named != named => {
                assert_eq!(
                    request,
                    named_request(prefix[3].opened(), ForwardNamedStat, c"child")
                );
                Intervention::ReplaceMetadata(compared_named)
            },
            6 if real_held != named => {
                assert_eq!(
                    request,
                    open_request(prefix[3].opened(), ForwardSearchOpen, c"child")
                );
                Intervention::Substitute(c"alternate")
            },
            7 if compared_held != real_held => {
                assert_eq!(request, stat_request(prefix[6].opened(), ForwardHeldStat));
                Intervention::ReplaceMetadata(compared_held)
            },
            _ => Intervention::Native,
        },
    );
    let Outcome::AuxiliaryError {
        initial_selection,
        error,
    } = outcome
    else {
        panic!("expected forward disagreement, got {outcome:?}");
    };
    assert_eq!(initial_selection, initial);
    assert_eq!(
        error,
        Aux::ForwardDisagreement {
            component: component(c"child", 8),
            named: compared_named,
            held: compared_held,
        }
    );

    let trace = &sampled.trace;
    assert_eq!(trace.attempts.len(), 8);
    verify_selection(trace, operand, initial, base);
    let prior_fd = verify_forward(&trace.attempts[2..5], fd, c"prior", prior);
    assert_eq!(
        trace.attempts[5].request,
        named_request(prior_fd, ForwardNamedStat, c"child").into()
    );
    assert_eq!(trace.attempts[5].native, Some(Observation::Metadata(named)));
    assert_eq!(
        trace.attempts[5].returned,
        Some(Observation::Metadata(compared_named))
    );
    assert_eq!(
        trace.attempts[6].request,
        open_request(prior_fd, ForwardSearchOpen, c"child").into()
    );
    let child_fd = trace.attempts[6].opened();
    trace.attempts[6].genuine(Observation::Directory(child_fd));
    assert_eq!(
        trace.attempts[7].request,
        stat_request(child_fd, ForwardHeldStat).into()
    );
    assert_eq!(
        trace.attempts[7].native,
        Some(Observation::Metadata(real_held))
    );
    assert_eq!(
        trace.attempts[7].returned,
        Some(Observation::Metadata(compared_held))
    );
    sampled.verify_slots(
        census,
        &baseline,
        &[(prior_fd, prior), (child_fd, real_held)],
    );
    assert_eq!(held(fd), base);
    assert_eq!(held(child_witness.as_raw_fd()), named);
    assert_eq!(held(alternate_witness.as_raw_fd()), alternate);
}

fn terminal_disagreement(census: Census, conflict: Conflict) {
    let (dir, anchor) = forward_fixture();
    let fd = anchor.as_raw_fd();
    let base = held(fd);
    let prior_path = dir.path().join("prior");
    let prior = named_stat(&prior_path);
    let initially_selected = prior_path.join("plugin.py");
    let spare_path = prior_path.join("spare.py");
    File::create(&spare_path).unwrap();
    let original_witness = File::open(&initially_selected).unwrap();
    let spare_witness = File::open(&spare_path).unwrap();
    let initial = held(original_witness.as_raw_fd());
    let alternate = held(spare_witness.as_raw_fd());
    assert_eq!(named_stat(&initially_selected), initial);
    assert_eq!(named_stat(&spare_path), alternate);
    assert_eq!(alternate.file_type, libc::S_IFREG);
    assert_ne!(initial, alternate);
    let operand = c"./prior/plugin.py";
    assert_eq!(witness_stat(fd, Some(operand), 0), Ok(initial));
    let (real, comparison) = match conflict {
        Conflict::DifferentObject => (alternate, alternate),
        _ => (
            initial,
            conflicting_identity(initial, conflict, libc::S_IFIFO),
        ),
    };

    let baseline = census.inventory();
    let mut control = Trace::new(&anchor);
    let ordinary = control.run(&anchor, Build, operand);
    let parent = regular(
        ordinary,
        initial,
        c"plugin.py",
        &[forward(c"prior", 2, base, prior)],
    );
    assert_eq!(held(parent.as_fd().as_raw_fd()), prior);
    drop(parent);
    census.restored(&baseline, &[]);

    let (outcome, sampled) = sampled_run(&census, &anchor, Build, operand, |request, prefix| {
        if prefix.len() == 5 {
            assert_eq!(
                request,
                named_request(prefix[3].opened(), TerminalNamedStat, c"plugin.py")
            );
            match conflict {
                Conflict::DifferentObject => Intervention::Substitute(c"spare.py"),
                _ => Intervention::ReplaceMetadata(comparison),
            }
        } else {
            Intervention::Native
        }
    });
    let Outcome::AuxiliaryError {
        initial_selection,
        error,
    } = outcome
    else {
        panic!("expected terminal disagreement, got {outcome:?}");
    };
    assert_eq!(initial_selection, initial);
    assert_eq!(
        error,
        Aux::TerminalDisagreement {
            component: component(c"plugin.py", 8),
            named: comparison
        }
    );

    let trace = &sampled.trace;
    assert_eq!(trace.attempts.len(), 6);
    verify_selection(trace, operand, initial, base);
    let prior_fd = verify_forward(&trace.attempts[2..5], fd, c"prior", prior);
    assert_eq!(
        trace.attempts[5].request,
        named_request(prior_fd, TerminalNamedStat, c"plugin.py").into()
    );
    assert_eq!(trace.attempts[5].native, Some(Observation::Metadata(real)));
    assert_eq!(
        trace.attempts[5].returned,
        Some(Observation::Metadata(comparison))
    );
    sampled.verify_slots(&census, &baseline, &[(prior_fd, prior)]);
    assert_eq!(held(fd), base);
    assert_eq!(held(original_witness.as_raw_fd()), initial);
    assert_eq!(held(spare_witness.as_raw_fd()), alternate);
}

#[test]
fn portable_forward_device_disagreement() {
    isolated("portable_forward_device_disagreement", |census| {
        forward_disagreement(&census, ForwardConflict::Held(Conflict::Device));
    });
}

#[test]
fn portable_terminal_device_disagreement() {
    isolated("portable_terminal_device_disagreement", |census| {
        terminal_disagreement(census, Conflict::Device)
    });
}

#[test]
fn portable_forward_type_disagreement() {
    isolated("portable_forward_type_disagreement", |census| {
        forward_disagreement(&census, ForwardConflict::Held(Conflict::Type));
        forward_disagreement(&census, ForwardConflict::NamedType);
    });
}

#[test]
fn portable_terminal_type_disagreement() {
    isolated("portable_terminal_type_disagreement", |census| {
        terminal_disagreement(census, Conflict::Type)
    });
}

#[test]
fn portable_held_child_disagreement() {
    isolated("portable_held_child_disagreement", |census| {
        forward_disagreement(&census, ForwardConflict::Held(Conflict::DifferentObject));
    });
}

#[test]
fn portable_terminal_regular_disagreement() {
    isolated("portable_terminal_regular_disagreement", |census| {
        terminal_disagreement(census, Conflict::DifferentObject)
    });
}

struct DeepFixture {
    root: PathBuf,
    leaf: File,
    intermediates: Vec<Metadata>,
    component: &'static CStr,
    pending_child: bool,
    terminal_created: bool,
}

impl DeepFixture {
    fn new(dir: TempDir, component: &'static CStr) -> Self {
        let leaf = File::open(dir.path()).unwrap();
        // This owner removes the private chain iteratively, including during unwind.
        // TempDir's recursive cleanup can exhaust the capped process's fd table.
        Self {
            root: dir.into_path(),
            leaf,
            intermediates: Vec::new(),
            component,
            pending_child: false,
            terminal_created: false,
        }
    }

    fn build(dir: TempDir, depth: usize, component: &'static CStr) -> Self {
        let mut fixture = Self::new(dir, component);
        fixture.descend(depth);
        fixture.create_terminal();
        fixture
    }

    fn mkdir_child(&mut self) {
        assert_eq!(
            unsafe { libc::mkdirat(self.leaf.as_raw_fd(), self.component.as_ptr(), 0o700) },
            0,
            "mkdirat: {}",
            io::Error::last_os_error()
        );
        self.pending_child = true;
    }

    fn descend(&mut self, depth: usize) {
        for _ in 0..depth {
            self.mkdir_child();
            let fd = self.leaf.as_raw_fd();
            let named = witness_stat(fd, Some(self.component), NOFOLLOW).unwrap();
            let reached = open_at(fd, self.component, SEARCH).unwrap();
            assert_eq!(held(reached.as_raw_fd()), named);
            self.intermediates.push(named);
            self.leaf = File::from(reached);
            self.pending_child = false;
        }
    }

    fn create_terminal(&mut self) {
        let fd = unsafe {
            libc::openat(
                self.leaf.as_raw_fd(),
                c"plugin.py".as_ptr(),
                libc::O_CREAT | libc::O_EXCL | libc::O_RDWR | libc::O_CLOEXEC,
                0o600u32,
            )
        };
        assert!(fd >= 0, "openat create: {}", io::Error::last_os_error());
        self.terminal_created = true;
        drop(unsafe { OwnedFd::from_raw_fd(fd) });
    }

    fn unlink(&self, name: &CStr, flags: i32) -> io::Result<()> {
        if unsafe { libc::unlinkat(self.leaf.as_raw_fd(), name.as_ptr(), flags) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn remove(&mut self) -> io::Result<()> {
        if self.terminal_created {
            self.unlink(c"plugin.py", 0)?;
        }
        if self.pending_child {
            self.unlink(self.component, libc::AT_REMOVEDIR)?;
        }
        for _ in &self.intermediates {
            let up = open_at(self.leaf.as_raw_fd(), c"..", SEARCH)
                .map_err(io::Error::from_raw_os_error)?;
            self.leaf = File::from(up);
            self.unlink(self.component, libc::AT_REMOVEDIR)?;
        }
        fs::remove_dir(&self.root)
    }
}

impl Drop for DeepFixture {
    fn drop(&mut self) {
        if let Err(error) = self.remove() {
            if std::thread::panicking() {
                eprintln!(
                    "could not remove fixture {} during unwind: {error}",
                    self.root.display()
                );
            } else {
                panic!("could not remove fixture {}: {error}", self.root.display());
            }
        }
    }
}

fn deep_fixture_fallback(census: &Census, depth: usize) {
    let baseline = census.inventory();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let partial = || -> Result<(), &'static str> {
        let mut fixture = DeepFixture::new(dir, c"d");
        fixture.descend(depth - 1);
        fixture.mkdir_child();
        let named = witness_stat(fixture.leaf.as_raw_fd(), Some(c"d"), NOFOLLOW).unwrap();
        assert_eq!(named.file_type, libc::S_IFDIR);
        Err("forced construction error after mkdirat")
    };
    assert_eq!(partial(), Err("forced construction error after mkdirat"));
    assert_eq!(
        fs::symlink_metadata(root).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    census.restored(&baseline, &[]);

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let marker = "forced deep fixture unwind";
    let failure = std::panic::catch_unwind(|| {
        let _fixture = DeepFixture::build(dir, depth, c"d");
        std::panic::resume_unwind(Box::new(marker));
    })
    .unwrap_err();
    assert_eq!(failure.downcast_ref::<&str>(), Some(&marker));
    assert_eq!(
        fs::symlink_metadata(root).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    census.restored(&baseline, &[]);
}

fn deep_discovery(census: &Census, depth: usize, check_headroom: bool) {
    let fixture = DeepFixture::build(tempfile::tempdir().unwrap(), depth, c"d");
    let anchor = File::open(&fixture.root).unwrap();
    let fd = anchor.as_raw_fd();
    let base = held(fd);
    let expected = witness_stat(fixture.leaf.as_raw_fd(), Some(c"plugin.py"), NOFOLLOW).unwrap();
    let operand = cstr(format!("{}plugin.py", "d/".repeat(depth)));
    assert_eq!(witness_stat(fd, Some(&operand), 0), Ok(expected));
    let baseline = census.inventory();
    let mut peak = 0;
    let mut acquisitions = 0;
    let mut headroom_checks = 0;
    let mut trace = Trace::new(&anchor);
    let outcome = run(&anchor, Entrypoint, &operand, |request| {
        trace.dispatch_with(
            request,
            |_, _| Intervention::Native,
            |attempt, _| {
                if let Some(Observation::Directory(acquired)) = attempt.returned {
                    acquisitions += 1;
                    let live = census.inventory();
                    assert!(within_ceiling(&baseline, &live));
                    let new = new_directories(&baseline, &live);
                    assert_eq!(new[&acquired], fixture.intermediates[acquisitions - 1]);
                    peak = peak.max(new.len());
                    if check_headroom && new.len() == FD_CEILING && headroom_checks == 0 {
                        let unrelated = tempfile::tempdir().unwrap();
                        // Keep the caller opens live simultaneously while both discovery slots are live.
                        let caller_fds: Vec<_> = (0..CALLER_HEADROOM)
                            .map(|_| File::open(unrelated.path()).unwrap())
                            .collect();
                        let probe = census.inventory();
                        assert_eq!(probe.len(), live.len() + CALLER_HEADROOM);
                        for caller in &caller_fds {
                            assert_eq!(probe[&caller.as_raw_fd()], path_stat(unrelated.path()));
                        }
                        drop(caller_fds);
                        assert_eq!(census.inventory(), live);
                        headroom_checks += 1;
                    }
                }
            },
        )
    });
    assert_eq!(peak, FD_CEILING);
    assert_eq!(acquisitions, depth);
    assert_eq!(headroom_checks, usize::from(check_headroom));

    let mut expected_steps = Vec::new();
    let mut from = base;
    for (index, &to) in fixture.intermediates.iter().enumerate() {
        expected_steps.push(forward(c"d", index * 2, from, to));
        from = to;
    }
    let parent = regular(outcome, expected, c"plugin.py", &expected_steps);
    let reached = parent.as_fd().as_raw_fd();
    assert_eq!(held(reached), held(fixture.leaf.as_raw_fd()));
    assert_eq!(
        new_directories(&baseline, &census.inventory()),
        Inventory::from([(reached, from)])
    );

    if !check_headroom {
        let records = &trace.attempts;
        let max_attempts = 3 * depth + 3;
        assert!(records.len() <= max_attempts);
        assert_eq!(records.len(), max_attempts);
        verify_selection(&trace, &operand, expected, base);
        let mut from_fd = fd;
        let (transitions, remainder) = records[2..records.len() - 1].as_chunks::<3>();
        assert!(remainder.is_empty());
        for (attempts, &directory) in transitions.iter().zip(&fixture.intermediates) {
            from_fd = verify_forward(attempts, from_fd, c"d", directory);
        }
        assert_eq!(from_fd, reached);
        verify_terminal(records.last().unwrap(), reached, c"plugin.py", expected);
    }
    drop(parent);
    census.restored(&baseline, &[reached]);
    assert_eq!(held(fd), base);
    drop(anchor);
    drop(fixture);
}

#[test]
fn portable_fd_ceiling() {
    isolated("portable_fd_ceiling", |census| {
        let calibration = tempfile::tempdir().unwrap();
        let baseline = census.inventory();
        let first = File::open(calibration.path()).unwrap();
        let second = File::open(calibration.path()).unwrap();
        assert!(within_ceiling(&baseline, &census.inventory()));
        assert_eq!(new_directories(&baseline, &census.inventory()).len(), 2);
        let third = File::open(calibration.path()).unwrap();
        assert!(!within_ceiling(&baseline, &census.inventory()));
        let slots = [first.as_raw_fd(), second.as_raw_fd(), third.as_raw_fd()];
        drop((first, second, third));
        census.restored(&baseline, &slots);
        deep_discovery(&census, 128, false);
        #[cfg(target_os = "linux")]
        deep_discovery(&census, 512, false);
        let fallback_depth = if cfg!(target_os = "linux") { 512 } else { 128 };
        deep_fixture_fallback(&census, fallback_depth);
    });
}

#[test]
fn portable_fd_headroom() {
    isolated("portable_fd_headroom", |census| {
        deep_discovery(&census, 128, true)
    });
}

struct RestrictedMode {
    file: File,
    saved: Option<Permissions>,
}

impl RestrictedMode {
    fn new(file: File, mode: u32) -> Self {
        let saved = file.metadata().unwrap().permissions();
        let restriction = Self {
            file,
            saved: Some(saved),
        };
        restriction
            .file
            .set_permissions(Permissions::from_mode(mode))
            .unwrap();
        assert_eq!(restriction.file.metadata().unwrap().mode() & 0o7777, mode);
        restriction
    }

    fn restore(&mut self) -> io::Result<()> {
        if let Some(saved) = &self.saved {
            self.file.set_permissions(saved.clone())?;
            let mode = self.file.metadata()?.mode() & 0o7777;
            if mode != saved.mode() & 0o7777 {
                return Err(io::Error::other(format!(
                    "permission restoration produced mode {mode:o}"
                )));
            }
            self.saved = None;
        }
        Ok(())
    }
}

impl Drop for RestrictedMode {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            if std::thread::panicking() {
                eprintln!("could not restore fixture permissions during unwind: {error}");
            } else {
                panic!("could not restore fixture permissions: {error}");
            }
        }
    }
}

fn permission_scratch() -> TempDir {
    // Permission fixtures must stay outside xtask's shared TMPDIR and test-run registry.
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    tempfile::Builder::new()
        .prefix("manifest-path-permissions-")
        .tempdir_in(target)
        .unwrap()
}

fn read_denied(result: Result<OwnedFd, i32>) -> bool {
    match result {
        Err(libc::EACCES) => true,
        Ok(_) => false,
        Err(other) => panic!("unexpected permission witness errno {other}"),
    }
}

fn denied_search() -> bool {
    let dir = permission_scratch();
    let target = dir.path().join("denied");
    fs::create_dir(&target).unwrap();
    let anchor = File::open(dir.path()).unwrap();
    let fd = anchor.as_raw_fd();
    let saved = fs::metadata(&target).unwrap().mode();
    let operand = c"./denied/missing";
    let mut restriction = RestrictedMode::new(File::open(&target).unwrap(), 0o600);
    let denied = match witness_stat(fd, Some(operand), 0) {
        Err(libc::EACCES) => {
            original_error(&anchor, Entrypoint, operand, libc::EACCES);
            true
        },
        Err(libc::ENOENT) => false,
        other => panic!("unexpected denied-search witness: {other:?}"),
    };
    restriction.restore().unwrap();
    assert_eq!(fs::metadata(&target).unwrap().mode(), saved);
    assert_eq!(witness_stat(fd, Some(operand), 0), Err(libc::ENOENT));
    drop((restriction, anchor));
    dir.close().unwrap();
    denied
}

fn search_only_forward(census: &Census) -> bool {
    let dir = permission_scratch();
    let target = dir.path().join("search-only");
    fs::create_dir(&target).unwrap();
    File::create(target.join("plugin.py")).unwrap();
    let anchor = File::open(dir.path()).unwrap();
    let fd = anchor.as_raw_fd();
    let base = held(fd);
    let saved = fs::metadata(&target).unwrap().mode();
    let mut restriction = RestrictedMode::new(File::open(&target).unwrap(), 0o100);
    let denied = read_denied(open_at(
        fd,
        c"search-only",
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
    ));
    let reached = named_stat(&target);
    let expected = named_stat(target.join("plugin.py"));
    let operand = c"./search-only//./plugin.py";
    assert_eq!(witness_stat(fd, Some(operand), 0), Ok(expected));
    let mut trace = Trace::new(&anchor);
    let result = trace.run(&anchor, AgentProvider, operand);
    let parent = regular(
        result,
        expected,
        c"plugin.py",
        &[forward(c"search-only", 2, base, reached)],
    );
    trace.original(operand, Observation::Metadata(expected));
    assert_eq!(trace.attempts.len(), 6);
    let child = verify_forward(&trace.attempts[2..5], fd, c"search-only", reached);
    assert_eq!(parent.as_fd().as_raw_fd(), child);
    assert_eq!(held(child), reached);
    verify_terminal(&trace.attempts[5], child, c"plugin.py", expected);
    drop(parent);
    assert_eq!(held(fd), base);
    let confirmed = Case::new(census, &anchor, &anchor, operand.to_str().unwrap()).control();
    assert_eq!(confirmed.confirmed().original.named, expected);
    assert!(confirmed.events.iter().all(|e| e.site.side != Recovery));
    drop(confirmed);
    restriction.restore().unwrap();
    assert_eq!(fs::metadata(&target).unwrap().mode(), saved);
    drop(
        open_at(
            fd,
            c"search-only",
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        )
        .unwrap(),
    );
    drop((restriction, anchor));
    dir.close().unwrap();
    denied
}

fn unreadable_terminal(census: &Census) -> bool {
    let component = c"ordinary-directory-with-a-long-name-0123456789abcdefgh";
    let depth = libc::PATH_MAX as usize / (component.to_bytes().len() + 1) + 2;
    let fixture = DeepFixture::build(permission_scratch(), depth, component);
    let fd = fixture.leaf.as_raw_fd();
    let base = held(fd);
    let file = File::from(open_at(fd, c"plugin.py", libc::O_RDONLY | libc::O_NOFOLLOW).unwrap());
    let saved = file.metadata().unwrap().mode();
    let mut restriction = RestrictedMode::new(file, 0);
    let expected = metadata(&restriction.file.metadata().unwrap());
    let denied = read_denied(open_at(fd, c"plugin.py", libc::O_RDONLY | libc::O_NOFOLLOW));

    let mut absolute = fs::canonicalize(&fixture.root).unwrap();
    for _ in 0..depth {
        absolute.push(OsStr::from_bytes(component.to_bytes()));
    }
    absolute.push("plugin.py");
    let absolute = cstr(absolute.as_os_str().as_bytes());
    assert!(absolute.to_bytes().len() > libc::PATH_MAX as usize);
    assert_eq!(
        witness_stat(libc::AT_FDCWD, Some(&absolute), 0),
        Err(libc::ENAMETOOLONG)
    );
    assert_eq!(witness_stat(fd, Some(c"./plugin.py"), 0), Ok(expected));
    assert_eq!(witness_stat(fd, Some(c"plugin.py"), NOFOLLOW), Ok(expected));

    let mut trace = Trace::new(&fixture.leaf);
    let outcome = trace.run(&fixture.leaf, Command, c"./plugin.py");
    let parent = regular(outcome, expected, c"plugin.py", &[]);
    assert_eq!(parent.as_fd().as_raw_fd(), fd);
    trace.original(c"./plugin.py", Observation::Metadata(expected));
    assert_eq!(trace.attempts.len(), 3);
    verify_terminal(&trace.attempts[2], fd, c"plugin.py", expected);
    drop(parent);
    assert_eq!(held(fd), base);
    let confirmed = Case::new(census, &fixture.leaf, &fixture.leaf, "./plugin.py").control();
    assert_eq!(confirmed.confirmed().original.named, expected);
    assert!(confirmed.events.iter().all(|e| e.site.side != Recovery));
    drop(confirmed);
    restriction.restore().unwrap();
    assert_eq!(restriction.file.metadata().unwrap().mode(), saved);
    drop(open_at(fd, c"plugin.py", libc::O_RDONLY | libc::O_NOFOLLOW).unwrap());
    drop(restriction);
    eprintln!(
        "overlong absolute fixture: {} bytes returned ENAMETOOLONG",
        absolute.to_bytes().len()
    );
    drop(fixture);
    denied
}

fn leave_early(file: &File) -> io::Result<()> {
    let _restriction = RestrictedMode::new(file.try_clone()?, 0);
    Err(io::Error::other("forced fixture exit"))
}

#[test]
fn portable_permissions() {
    isolated("portable_permissions", permission_controls);
}

fn permission_controls(census: Census) {
    let scratch = permission_scratch();
    let sample = scratch.path().join("restore-on-error");
    let file = File::create(&sample).unwrap();
    let saved = file.metadata().unwrap().mode();
    assert_eq!(
        leave_early(&file).unwrap_err().to_string(),
        "forced fixture exit"
    );
    assert_eq!(fs::metadata(sample).unwrap().mode(), saved);
    drop(file);
    scratch.close().unwrap();

    let strict = std::env::var("YINZ_REQUIRE_MANIFEST_PATH_FIXTURES").as_deref() == Ok("1");
    let completions = [
        ("denied directory search", denied_search()),
        ("unreadable regular terminal", unreadable_terminal(&census)),
        (
            "search-only forward directory",
            search_only_forward(&census),
        ),
        ("required enumeration", unreadable_ancestor(&census)),
    ];
    for (label, completed) in completions {
        eprintln!(
            "{label}: {}",
            if completed {
                "completed native permission check"
            } else {
                "permission restriction ineffective"
            }
        );
    }
    if strict {
        assert_ne!(
            unsafe { libc::geteuid() },
            0,
            "strict fixtures require an ordinary owner"
        );
        assert!(
            completions.iter().all(|(_, completed)| *completed),
            "{completions:?}"
        );
    }
}

use super::paths::validation::{
    read_fixture, validate_with, ManifestDirectoryEdge, ManifestJoinKind as Join,
    ManifestOutsideWitness as Outside, ManifestPathDiagnostic as Site, ManifestPathProof,
    ManifestValidationOutcome as Verdict, Observations, ValidationOperation as Op,
    ValidationReason as Stop,
    ValidationSide::{self, *},
    ValidationStage::{self, *},
};
use std::cell::{Cell, RefCell};

const LABEL: &str = "./diagnostics//../plugin.kdl";
const LOCAL: &str = "./prior//./child/plugin.py";
const POPPED: &str = "../bin/plugin.py";
const RETURN: &str = "../../repo/tools/plugin.py";
const DETOUR: &str = "detour/../../../repo/shared/plugin.py";
const DIRECT: &str = "inside/../../shared/plugin.py";
const REPEAT_NAME: &str = "prior/../prior/plugin.py";
const REPEAT_PARENT: &str = "../../branch/tools/../shared/plugin.py";
const LIMIT: usize = 65_536;

#[derive(Debug)]
struct Event {
    site: Site,
    attempt: Option<Attempt>,
    comparison: bool,
}
impl Event {
    // Independent count of attempted operations, acquisition reserves and
    // comparison events. Entry comparisons are recorded after their stat.
    fn units(&self) -> usize {
        1 + usize::from(
            matches!(&self.attempt, Some(a) if matches!(a.request.call, CallRecord::OpenAt(..))),
        )
    }
    fn matches(&self, stage: ValidationStage, side: ValidationSide, op: Op) -> bool {
        (self.site.stage, self.site.side, self.site.operation) == (stage, side, op)
    }
    fn attempt(&self) -> &Attempt {
        self.attempt.as_ref().unwrap()
    }
}

#[derive(Clone, Copy, Default)]
enum Reads {
    #[default]
    Real,
    Team,
    End,
    Error,
    Raw(Option<usize>),
}

#[derive(Clone, Copy)]
enum Change {
    Fail(i32),
    Replace(Metadata),
}

#[derive(Default, Clone, Copy)]
struct Script {
    reads: Reads,
    change: Option<(usize, Change)>,
    blocked_open: Option<usize>,
}

// Retain every real acquisition until EBADF is witnessed, even if its raw
// number is reused in a subsequent traversal. Sample before each new open.
struct Monitor<'a> {
    census: &'a Census,
    baseline: Inventory,
    active: RefCell<Inventory>,
    peak: Cell<usize>,
    acquired: Cell<usize>,
    released: Cell<usize>,
    transfers: Cell<usize>,
    closed: Cell<usize>,
    dropped: Cell<usize>,
    releasing: Cell<Option<(RawFd, bool)>>,
    raw: Cell<usize>,
    script: Script,
    events: RefCell<Vec<Event>>,
    changes: Cell<usize>,
    masked: Cell<bool>,
}

impl<'a> Monitor<'a> {
    fn new(census: &'a Census, script: Script) -> Self {
        Self {
            census,
            script,
            baseline: census.inventory(),
            active: RefCell::default(),
            peak: Cell::default(),
            acquired: Cell::default(),
            released: Cell::default(),
            transfers: Cell::default(),
            closed: Cell::default(),
            dropped: Cell::default(),
            releasing: Cell::default(),
            raw: Cell::default(),
            events: RefCell::default(),
            changes: Cell::default(),
            masked: Cell::default(),
        }
    }

    fn reap(&self) {
        self.active.borrow_mut().retain(|&fd, identity| {
            if unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
                assert_eq!(errno(), libc::EBADF);
                self.released.set(self.released.get() + 1);
                false
            } else {
                assert_eq!(held(fd), *identity);
                true
            }
        });
    }

    fn acquired(&self, fd: RawFd) {
        self.acquired.set(self.acquired.get() + 1);
        assert!(self.active.borrow_mut().insert(fd, held(fd)).is_none());
        let live = self.census.inventory();
        let extra = new_directories(&self.baseline, &live);
        assert_eq!(extra, *self.active.borrow());
        assert!(extra.len() <= 3);
        if self.peak.get() < extra.len() {
            self.peak.set(extra.len());
            let probes: Vec<_> = (0..CALLER_HEADROOM)
                .map(|_| File::open(".").unwrap())
                .collect();
            assert_eq!(self.census.inventory().len(), live.len() + CALLER_HEADROOM);
            drop(probes);
            assert_eq!(self.census.inventory(), live);
        }
    }

    fn finish(&self) {
        self.reap();
        assert!(self.active.borrow().is_empty());
        assert_eq!(self.acquired.get(), self.released.get());
        assert_eq!(self.transfers.get(), self.closed.get());
        assert_eq!(self.releasing.get(), None);
        assert!(!self.masked.get());
        let readable = self
            .events
            .borrow()
            .iter()
            .filter(|e| {
                e.site.operation == Op::ReadableOpen
                    && matches!(e.attempt().returned, Some(Observation::Directory(_)))
            })
            .count();
        assert_eq!(readable, self.closed.get() + self.dropped.get());
        self.census.restored(&self.baseline, &[]);
    }

    fn change(&self) -> Option<Change> {
        let index = self.events.borrow().len();
        if self.script.blocked_open == Some(index) {
            self.masked.set(true);
            return Some(Change::Fail(libc::EACCES));
        }
        let (at, change) = self.script.change?;
        if at != index {
            return None;
        }
        assert_eq!(self.changes.replace(1), 0);
        Some(change)
    }

    fn record(&self, site: &Site, attempt: Option<Attempt>, comparison: bool) {
        let mut events = self.events.borrow_mut();
        assert!(events.len() < LIMIT);
        events.push(Event {
            site: site.clone(),
            attempt,
            comparison,
        });
    }
}

impl Observations for Monitor<'_> {
    fn dispatch(&self, site: &Site, request: Request<'_>) -> NativeResult {
        self.reap();
        let current = held(request.fd);
        let name = site.name.as_deref();
        match request.call {
            Call::StatAt { name: n, flags } if site.operation != Op::WholeStat => {
                assert_eq!(Some(n), name);
                assert_eq!(flags, NOFOLLOW);
            },
            Call::StatAt { flags, .. } => assert_eq!(flags, 0),
            Call::OpenAt { name: n, flags } => {
                if site.operation == Op::ReadableOpen {
                    assert_eq!(
                        flags,
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC
                    );
                    assert_eq!(n, c".");
                } else {
                    assert_eq!(flags, SEARCH);
                    if site.operation == Op::ParentSearchOpen {
                        assert_eq!(n, c"..");
                    } else {
                        assert_eq!(Some(n), name);
                    }
                }
            },
            Call::Stat if matches!(site.operation, Op::ForwardHeldStat | Op::ParentHeldStat) => {
                let events = self.events.borrow();
                let previous = events.last().unwrap();
                assert_eq!(previous.attempt().opened(), request.fd);
                assert_eq!(previous.site.position, site.position);
                assert_eq!(previous.site.name, site.name);
                assert_eq!(self.active.borrow()[&request.fd], current);
            },
            Call::Stat => {},
        }
        if matches!(site.operation, Op::ForwardSearchOpen) {
            let events = self.events.borrow();
            let previous = events.last().unwrap();
            // A recovered name may also have binding and parent comparisons.
            let named = events
                .iter()
                .rev()
                .find(|e| e.attempt.is_some())
                .unwrap()
                .attempt();
            assert_eq!(named.request.fd, request.fd);
            assert_eq!(
                named.request.call,
                CallRecord::StatAt(name.unwrap().to_owned(), NOFOLLOW)
            );
            assert_eq!(named.returned, site.named.map(Observation::Metadata));
            if site.side == Recovery {
                assert_eq!(self.closed.get(), self.transfers.get());
                assert_eq!(previous.site.operation, Op::EntryNamedStat);
            }
        }
        let change = self.change();
        let mut native = None;
        let result = if let Some(Change::Fail(raw)) = change {
            Err(raw)
        } else {
            let reply = native_dispatch(request);
            native = Some(observe(&reply));
            if let Ok(Reply::Directory(fd)) = &reply {
                self.acquired(fd.as_raw_fd());
            }
            if let Ok(Reply::Metadata(m)) = &reply
                && request.call == Call::Stat
            {
                assert_eq!(*m, current);
            }
            if let Some(Change::Replace(tuple)) = change {
                assert!(matches!(reply,Ok(Reply::Metadata(m)) if m!=tuple));
                Ok(Reply::Metadata(tuple))
            } else {
                reply
            }
        };
        self.record(
            site,
            Some(Attempt {
                request: request.into(),
                native,
                returned: Some(observe(&result)),
            }),
            false,
        );
        result
    }

    fn comparison(&self, site: &Site) {
        self.record(site, None, true);
    }

    fn adoption_error(&self, site: &Site, fd: RawFd) -> Option<i32> {
        assert_eq!(self.events.borrow().last().unwrap().attempt().opened(), fd);
        assert_eq!(held(fd), self.active.borrow()[&fd]);
        let change = self.change();
        self.record(site, None, false);
        match change {
            None => None,
            Some(Change::Fail(e)) => Some(e),
            _ => panic!("unexpected adoption script"),
        }
    }

    fn adopted(&self, fd: RawFd, stream_fd: RawFd) {
        assert_eq!(fd, stream_fd);
        assert_eq!(held(fd), self.active.borrow()[&fd]);
        self.transfers.set(self.transfers.get() + 1);
    }

    fn release(&self, fd: RawFd, stream: bool, before: bool) {
        if before {
            assert_eq!(self.releasing.replace(Some((fd, stream))), None);
            assert_eq!(held(fd), self.active.borrow()[&fd]);
        } else {
            assert_eq!(self.releasing.take(), Some((fd, stream)));
            assert_eq!(unsafe { libc::fcntl(fd, libc::F_GETFD) }, -1);
            assert_eq!(errno(), libc::EBADF);
            self.reap();
            let count = if stream { &self.closed } else { &self.dropped };
            count.set(count.get() + 1);
        }
    }

    fn read(&self, site: &Site) -> Option<Result<Option<CString>, i32>> {
        self.record(site, None, false);
        match self.script.reads {
            Reads::Team if site.position == 0 => Some(Ok(Some(
                [c"plugin.py", c"bin", c"nested"][site.entry.unwrap()].to_owned(),
            ))),
            Reads::Team if site.position == 1 => Some(Ok(Some(
                [c"tools", c"team"][site.entry.unwrap()].to_owned(),
            ))),
            Reads::End => Some(Ok(None)),
            Reads::Error => Some(Err(libc::EIO)),
            Reads::Raw(_) => {
                assert!(self.raw.get() < 16);
                #[cfg(target_os = "linux")]
                unsafe {
                    *libc::__errno_location() = libc::ENOENT;
                }
                #[cfg(target_os = "macos")]
                unsafe {
                    *libc::__error() = libc::ENOENT;
                }
                None
            },
            _ => None,
        }
    }

    fn raw_read_error(&self, cleared: i32) -> Option<i32> {
        assert_eq!(cleared, 0);
        let index = self.raw.get();
        self.raw.set(index + 1);
        match self.script.reads {
            Reads::Raw(Some(target)) if index == target => Some(libc::EIO),
            _ => None,
        }
    }
}

struct Case<'a> {
    census: &'a Census,
    base: &'a File,
    root: &'a File,
    spelling: &'a str,
    reads: Reads,
}

struct Run<'a> {
    outcome: Verdict<'a>,
    events: Vec<Event>,
    changes: usize,
    peak: usize,
}

impl Run<'_> {
    fn confirmed(&self) -> &ManifestPathProof {
        let Verdict::Confirmed(proof) = &self.outcome else {
            panic!("{:?}", self.outcome)
        };
        assert!(self
            .events
            .last()
            .unwrap()
            .matches(Closing, Rooted, Op::TerminalNamedStat));
        for stage in [Initial, Closing] {
            for side in [Original, Rooted] {
                assert_eq!(
                    self.events
                        .iter()
                        .filter(|e| e.matches(stage, side, Op::TerminalNamedStat))
                        .count(),
                    1
                );
            }
            for join in [Join::RootArrival, Join::TerminalParent] {
                assert_eq!(
                    self.events
                        .iter()
                        .filter(|e| e.matches(stage, Rooted, Op::Join(join)))
                        .count(),
                    1
                );
            }
        }
        proof
    }

    fn stop(&self, reason: Stop, errno: Option<i32>) -> &Site {
        let d = match (&self.outcome, reason) {
            (
                Verdict::Insufficient(d),
                Stop::Native
                | Stop::Exhausted
                | Stop::NoMatchingEntry
                | Stop::RepeatedBinding
                | Stop::RepeatedParent,
            )
            | (Verdict::Contradiction(d), Stop::Changed | Stop::LostBinding)
            | (Verdict::OriginalError(d), Stop::Native)
                if matches!(self.outcome, Verdict::OriginalError(_))
                    == (d.operation == Op::WholeStat && reason == Stop::Native) =>
            {
                d
            },
            _ => panic!("unexpected {:?}, wanted {reason:?}", self.outcome),
        };
        assert_eq!((d.reason, d.errno), (reason, errno));
        d
    }

    fn index(
        &self,
        stage: ValidationStage,
        side: ValidationSide,
        op: Op,
        name: Option<&CStr>,
    ) -> usize {
        self.events
            .iter()
            .position(|e| {
                !e.comparison && e.matches(stage, side, op) && e.site.name.as_deref() == name
            })
            .unwrap_or_else(|| panic!("missing {stage:?} {side:?} {op:?} {name:?}"))
    }

    fn cost(&self, end: usize) -> usize {
        self.events[..end].iter().map(Event::units).sum()
    }
}

impl<'a> Case<'a> {
    fn new(census: &'a Census, base: &'a File, root: &'a File, spelling: &'a str) -> Self {
        Self {
            census,
            base,
            root,
            spelling,
            reads: Reads::Real,
        }
    }

    fn run(&self, limit: usize, change: Option<(usize, Change)>) -> Run<'a> {
        let script = Script {
            reads: self.reads,
            change,
            blocked_open: None,
        };
        self.scripted(limit, script)
    }

    fn scripted(&self, limit: usize, script: Script) -> Run<'a> {
        let monitor = Monitor::new(self.census, script);
        let command = ManifestCommand {
            program: ManifestProgram::RelativePath(self.spelling.into()),
            args: vec!["kept".into()],
        };
        let result = validate_with(
            Declaration::command(Path::new(LABEL), &command),
            self.base.as_fd(),
            self.root.as_fd(),
            limit,
            &monitor,
        )
        .unwrap();
        monitor.finish();
        assert_eq!(result.declaration.field(), Command);
        assert_eq!(result.declaration.source_path(), Path::new(LABEL));
        assert_eq!(result.declaration.spelling(), self.spelling);
        assert!(std::ptr::eq(
            result.declaration.args().unwrap(),
            command.args.as_slice()
        ));
        let events = monitor.events.into_inner();
        let full = cstr(self.spelling);
        for e in &events {
            let Some(attempt) = &e.attempt else { continue };
            if e.site.operation == Op::WholeStat {
                assert_eq!(
                    attempt.request,
                    full_request(self.base.as_raw_fd(), &full).into()
                );
            }
            if e.site.operation == Op::BaseHeldStat {
                assert_eq!(attempt.request.fd, self.base.as_raw_fd());
            }
            if e.site.operation == Op::RootHeldStat {
                assert_eq!(attempt.request.fd, self.root.as_raw_fd());
            }
            if let Some(original) = &e.site.original {
                assert_eq!(
                    &self.spelling.as_bytes()[original.component.range()],
                    original.component.as_bytes()
                );
            }
        }
        if !events.is_empty() {
            assert!(events[0].matches(Initial, Original, Op::WholeStat));
            if let Some(Observation::Metadata(tuple)) = events[0].attempt().returned {
                assert_eq!(result.initial_selection, Some(tuple));
                assert_eq!(
                    witness_stat(self.base.as_raw_fd(), Some(&full), 0),
                    Ok(tuple)
                );
            } else {
                assert_eq!(result.initial_selection, None);
            }
        }
        Run {
            outcome: result.outcome,
            events,
            changes: monitor.changes.get(),
            peak: monitor.peak.get(),
        }
    }

    fn control(&self) -> Run<'a> {
        self.run(LIMIT, None)
    }
}

fn names(edges: &[ManifestDirectoryEdge]) -> Vec<&CStr> {
    edges.iter().map(|e| e.name.as_c_str()).collect()
}

struct Layout {
    dir: TempDir,
    repo: File,
    tools: File,
    nested: File,
    unrelated: File,
    branch: File,
    selected: File,
}

impl Layout {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for path in [
            "repo/tools/detour",
            "repo/inside",
            "repo/shared",
            "repo/team/nested",
            "repo/team/bin",
            "branch/tools",
            "branch/shared",
            "branch/branch",
            "unrelated",
            "spare",
            "shared",
        ] {
            fs::create_dir_all(root.join(path)).unwrap();
        }
        for path in [
            "repo/tools",
            "repo/shared",
            "repo/team",
            "repo/team/bin",
            "repo/team/nested",
            "branch/branch",
            "branch/shared",
            "shared",
        ] {
            File::create(root.join(path).join("plugin.py")).unwrap();
        }
        let open = |path: &str| File::open(root.join(path)).unwrap();
        Self {
            repo: open("repo"),
            tools: open("repo/tools"),
            nested: open("repo/team/nested"),
            unrelated: open("unrelated"),
            branch: open("branch"),
            selected: open("branch/tools"),
            dir,
        }
    }
    fn stat(&self, path: &str) -> Metadata {
        path_stat(self.dir.path().join(path))
    }
    fn team<'a>(&'a self, census: &'a Census, path: &'a str) -> Case<'a> {
        Case {
            reads: Reads::Team,
            ..Case::new(census, &self.nested, &self.repo, path)
        }
    }
}

fn unrelated_outside(run: &Run<'_>, overlap: bool) {
    let Verdict::Outside {
        witness: Outside::SelfParent { ancestry },
        root,
        joins,
        ..
    } = &run.outcome
    else {
        panic!("{:?}", run.outcome)
    };
    let last = ancestry.last().unwrap();
    assert_eq!(last.child, last.parent);
    assert!(ancestry
        .iter()
        .all(|e| e.parent != *root && e.child != *root));
    assert_eq!(
        joins
            .iter()
            .filter(|j| j.kind == Join::AncestryParent)
            .count(),
        usize::from(overlap)
    );
    assert_eq!(
        run.events
            .iter()
            .filter(|e| !e.comparison && e.matches(Initial, Recovery, Op::ParentHeldStat))
            .count(),
        ancestry.len()
    );
    assert!(run.events.iter().all(|e| e.site.stage == Initial
        && (e.site.side == Original
            || e.site.operation == Op::RootHeldStat
            || (e.site.ancestry_witness
                && matches!(
                    e.site.operation,
                    Op::BaseHeldStat | Op::ParentHeldStat | Op::ParentSearchOpen
                )))));
}

fn assert_replay(run: &Run<'_>) {
    let proof = run.confirmed();
    for stage in [Initial, Closing] {
        let visits: Vec<_> = run
            .events
            .iter()
            .filter(|e| !e.comparison && e.site.side == Original && e.site.stage == stage)
            .collect();
        let mut fd = visits[0].attempt().request.fd;
        visits[0]
            .attempt()
            .genuine(Observation::Metadata(proof.original.named));
        visits[1]
            .attempt()
            .genuine(Observation::Metadata(proof.original.base));
        let mut offset = 2;
        for (index, step) in proof.original.steps.iter().enumerate() {
            let (name, to, count) = match step {
                Step::Forward { name, held, .. } => (name, held, 3),
                Step::Parent { name, to, .. } => (name, to, 2),
            };
            for event in &visits[offset..offset + count] {
                assert_eq!(event.site.position, index);
                assert_eq!(event.site.original.as_ref().unwrap().component, *name);
            }
            assert_eq!(visits[offset].attempt().request.fd, fd);
            if count == 3 {
                visits[offset].attempt().genuine(Observation::Metadata(*to));
            }
            offset += count;
            fd = visits[offset - 2].attempt().opened();
            visits[offset - 1]
                .attempt()
                .genuine(Observation::Metadata(*to));
        }
        assert_eq!(visits.len(), offset + 1);
        verify_terminal(
            visits[offset].attempt(),
            fd,
            proof.original.terminal.as_c_str(),
            proof.original.named,
        );
    }
}

#[test]
fn confirmation_native_layouts() {
    isolated("confirmation_native_layouts", |census| {
        let tree = Layout::new();
        let repo = &tree.repo;
        let tools = &tree.tools;
        let direct = Case::new(&census, repo, repo, DIRECT).control();
        let Verdict::Outside {
            original,
            witness:
                Outside::Departure {
                    arrival: 2,
                    departure: 2,
                },
            ..
        } = &direct.outcome
        else {
            panic!("{:?}", direct.outcome)
        };
        assert_eq!(
            original.steps[1],
            parent_step(7, tree.stat("repo/inside"), tree.stat("repo"))
        );
        assert_eq!(
            original.steps[2],
            parent_step(10, tree.stat("repo"), tree.stat(""))
        );
        assert_eq!(original.terminal.as_c_str(), c"plugin.py");
        assert_eq!(original.named, tree.stat("shared/plugin.py"));
        assert!(direct.events.iter().all(|e| e.site.stage == Initial
            && (e.site.side == Original
                || matches!(
                    e.site.operation,
                    Op::RootHeldStat | Op::Join(Join::RootArrival)
                ))));
        unrelated_outside(
            &Case::new(&census, tools, &tree.unrelated, "./plugin.py").control(),
            false,
        );
        let outside = Case::new(
            &census,
            &tree.selected,
            &tree.unrelated,
            "../shared/plugin.py",
        )
        .control();
        unrelated_outside(&outside, true);
        for side in [Original, Recovery] {
            let i = outside.index(Initial, side, Op::ParentSearchOpen, Some(c".."));
            assert_eq!(
                outside.events[i].attempt().request.fd,
                tree.selected.as_raw_fd()
            );
            outside.events[i + 1]
                .attempt()
                .genuine(Observation::Metadata(tree.stat("branch")));
        }
        let popped = Case::new(&census, &tree.nested, repo, POPPED).control();
        assert_replay(&popped);
        let proof = popped.confirmed();
        assert_eq!(names(&proof.recovered), [c"team", c"nested"]);
        assert_eq!(names(&proof.endpoint), [c"team", c"bin"]);
        for stage in [Initial, Closing] {
            assert!(proof.joins.iter().any(|j| j.kind == Join::RecoveredBase
                && j.stage == stage
                && j.observed == tree.stat("repo/team/nested")));
            let up = popped.index(stage, Rooted, Op::ParentHeldStat, Some(c"nested"));
            popped.events[up]
                .attempt()
                .genuine(Observation::Metadata(tree.stat("repo/team")));
        }
        for (spelling, arrival, suffix) in [
            ("../../repo/shared/plugin.py", 3, c"shared"),
            (DETOUR, 5, c"shared"),
            (RETURN, 3, c"tools"),
        ] {
            let run = Case::new(&census, tools, repo, spelling).control();
            assert_replay(&run);
            assert!(run.events.iter().all(|e| e.site.side != Recovery));
            let proof = run.confirmed();
            assert_eq!(proof.arrival, Some(arrival));
            assert_eq!(names(&proof.endpoint), [suffix]);
            let steps = &proof.original.steps;
            if spelling == DETOUR {
                assert_eq!(
                    steps[1],
                    parent_step(7, tree.stat("repo/tools/detour"), tree.stat("repo/tools"))
                );
            }
            let start = if spelling == DETOUR { 10 } else { 0 };
            assert_eq!(
                steps[arrival - 3],
                parent_step(start, tree.stat("repo/tools"), tree.stat("repo"))
            );
            assert_eq!(
                steps[arrival - 2],
                parent_step(start + 3, tree.stat("repo"), tree.stat(""))
            );
            assert_eq!(
                steps[arrival - 1],
                forward(c"repo", start + 6, tree.stat(""), tree.stat("repo"))
            );
            if spelling == RETURN {
                assert_eq!(
                    steps[3],
                    forward(c"tools", 11, tree.stat("repo"), tree.stat("repo/tools"))
                );
                assert_eq!(proof.original.terminal.range(), 17..26);
                let hits: Vec<_> = proof
                    .joins
                    .iter()
                    .filter(|j| j.kind == Join::OriginalParent)
                    .map(|j| (j.original_index, j.observed))
                    .collect();
                assert_eq!(
                    hits,
                    [(Some(1), tree.stat("")), (Some(0), tree.stat("repo"))]
                );
            }
        }
        let base = File::open(tree.dir.path()).unwrap();
        let same = Case::new(&census, &base, &base, "branch/branch/plugin.py").control();
        assert_replay(&same);
        let edges = &same.confirmed().endpoint;
        assert_eq!(names(edges), [c"branch", c"branch"]);
        assert_ne!(edges[0].parent, edges[1].parent);

        let slash = File::open("/").unwrap();
        let path = fs::canonicalize(tree.dir.path().join("shared/plugin.py")).unwrap();
        let spelling = format!("..{}", path.to_str().unwrap());
        let native = Case::new(&census, &slash, &slash, &spelling).control();
        assert_replay(&native);
        assert_eq!(
            native.confirmed().original.steps[0],
            parent_step(0, path_stat("/"), path_stat("/"))
        );
        assert!(native.events.iter().all(|e| e.site.side != Recovery));

        let component = c"ordinary-directory-with-a-long-name-0123456789abcdefgh";
        let depth = (libc::PATH_MAX as usize / (component.to_bytes().len() + 1) + 2).max(128);
        let chain = DeepFixture::build(tempfile::tempdir().unwrap(), depth, component);
        let root = File::open(&chain.root).unwrap();
        let mut spelling = [component.to_bytes(), b"/"].concat().repeat(depth);
        spelling.extend(b"plugin.py");
        assert!(spelling.len() > libc::PATH_MAX as usize);
        assert_eq!(
            witness_stat(root.as_raw_fd(), Some(&cstr(spelling)), 0),
            Err(libc::ENAMETOOLONG)
        );
        let deep = Case::new(&census, &chain.leaf, &root, "./plugin.py").control();
        assert_eq!(deep.peak, 3);
        assert_eq!(names(&deep.confirmed().recovered), vec![component; depth]);
        assert_eq!(
            deep.confirmed()
                .recovered
                .iter()
                .map(|e| e.child)
                .collect::<Vec<_>>(),
            chain.intermediates
        );
        for bytes in [b"ascii".as_slice(), b"raw-\xff"] {
            let path = tree.dir.path().join(OsStr::from_bytes(bytes));
            if let Err(e) = fs::create_dir(&path) {
                assert_eq!(bytes, b"raw-\xff");
                assert_eq!(e.raw_os_error(), Some(libc::EILSEQ));
                continue;
            }
            File::create(path.join("plugin.py")).unwrap();
            let leaf = File::open(path).unwrap();
            let run = Case::new(&census, &leaf, &base, "./plugin.py").control();
            assert_eq!(run.confirmed().recovered[0].name.to_bytes(), bytes);
        }
    });
}

#[test]
fn confirmation_repeated_original_bindings() {
    isolated("confirmation_repeated_original_bindings", |census| {
        let (dir, anchor) = forward_fixture();
        let tree = Layout::new();
        for (base, root, spelling, first, second, op, reason) in [
            (
                &anchor,
                &anchor,
                REPEAT_NAME,
                0..5,
                9..14,
                Op::ForwardNamedStat,
                Stop::RepeatedBinding,
            ),
            (
                &tree.selected,
                &tree.branch,
                REPEAT_PARENT,
                0..2,
                19..21,
                Op::ParentHeldStat,
                Stop::RepeatedParent,
            ),
            (
                &tree.selected,
                &tree.selected,
                REPEAT_PARENT,
                0..2,
                19..21,
                Op::ParentHeldStat,
                Stop::RepeatedParent,
            ),
            (
                &tree.selected,
                &tree.unrelated,
                REPEAT_PARENT,
                0..2,
                19..21,
                Op::ParentHeldStat,
                Stop::RepeatedParent,
            ),
        ] {
            let run = Case::new(&census, base, root, spelling).control();
            let d = run.stop(reason, None);
            assert!(run
                .events
                .iter()
                .all(|e| e.site.side == Original && e.site.stage == Initial));
            assert_eq!(run.events.last().unwrap().site.operation, op);
            assert_eq!(d.operation, op);
            assert_eq!(d.related.as_ref().unwrap().component.range(), first);
            assert_eq!(d.original.as_ref().unwrap().component.range(), second);
            assert_eq!(d.from, Some(held(base.as_raw_fd())));
            let expected = if spelling == REPEAT_NAME {
                path_stat(dir.path().join("prior"))
            } else {
                tree.stat("branch")
            };
            assert_eq!((d.expected, d.observed), (Some(expected), Some(expected)));
            let baseline = census.inventory();
            let result = super::discover_manifest_path(
                Declaration::entrypoint(Path::new(LABEL), spelling),
                base.as_fd(),
            )
            .unwrap();
            let Outcome::Regular {
                steps,
                parent,
                named,
                ..
            } = result.outcome
            else {
                panic!()
            };
            if spelling == REPEAT_NAME {
                let from = held(base.as_raw_fd());
                assert_eq!(
                    steps,
                    [
                        forward(c"prior", 0, from, expected),
                        parent_step(6, expected, from),
                        forward(c"prior", 9, from, expected)
                    ]
                );
                assert_eq!(held(parent.as_fd().as_raw_fd()), expected);
            } else {
                for (i, start) in [(0, 0), (4, 19)] {
                    assert_eq!(
                        steps[i],
                        parent_step(start, tree.stat("branch/tools"), expected)
                    );
                }
            }
            assert_eq!(
                witness_stat(parent.as_fd().as_raw_fd(), Some(c"plugin.py"), NOFOLLOW),
                Ok(named)
            );
            drop(parent);
            census.restored(&baseline, &[]);
        }
    });
}

fn position(site: &Site) -> Option<std::ops::Range<usize>> {
    site.original.as_ref().map(|p| p.component.range())
}

fn check_site(actual: &Site, expected: &Site) {
    assert_eq!(
        (actual.stage, actual.side, actual.operation),
        (expected.stage, expected.side, expected.operation)
    );
    assert_eq!(
        (actual.position, actual.entry),
        (expected.position, expected.entry)
    );
    assert_eq!(actual.name, expected.name);
    assert_eq!(actual.original, expected.original);
    assert_eq!(actual.from, expected.from);
    assert_eq!(actual.ancestry_witness, expected.ancestry_witness);
    assert_eq!(actual.recovered_prefix, expected.recovered_prefix);
    assert_eq!(actual.recovering, expected.recovering);
    assert_eq!(actual.original_held, expected.original_held);
}

impl Case<'_> {
    // Compare the entire paid prefix, including raw fds and actual syscall
    // arguments, against the stationary control in the same isolated process.
    fn fault(&self, control: &Run<'_>, index: usize, change: Change, reason: Stop) -> Site {
        let target = &control.events[index];
        let mask =
            matches!(change, Change::Replace(_)) && target.site.operation == Op::ForwardNamedStat;
        let run = self.scripted(
            LIMIT,
            Script {
                reads: self.reads,
                change: Some((index, change)),
                blocked_open: mask.then_some(index + 1),
            },
        );
        assert_eq!(run.changes, 1);
        let raw = match change {
            Change::Fail(e) => Some(e),
            Change::Replace(_) => None,
        };
        let d = run.stop(reason, raw);
        let hit = target.site.operation == Op::EntryNamedStat && target.site.original.is_some();
        assert_eq!(run.events.len(), index + 1 + usize::from(hit), "{d:?}");
        if hit {
            assert!(run.events.last().unwrap().comparison);
        }
        check_site(d, &target.site);
        for (i, (a, b)) in run.events.iter().zip(&control.events).enumerate() {
            check_site(&a.site, &b.site);
            assert_eq!(a.comparison, b.comparison);
            if let Some(attempt) = &a.attempt {
                assert_eq!(attempt.request, b.attempt().request);
                if i != index {
                    assert_eq!(attempt.native, b.attempt().native);
                    assert_eq!(attempt.returned, attempt.native);
                }
            }
        }
        let event = &run.events[index];
        match change {
            Change::Replace(m) => {
                let attempt = event.attempt();
                assert_eq!(attempt.native, target.attempt().returned);
                assert_eq!(attempt.returned, Some(Observation::Metadata(m)));
                assert_eq!(d.observed, Some(m));
                if let Some(expected) = d.expected {
                    assert_eq!(attempt.native, Some(Observation::Metadata(expected)));
                }
            },
            Change::Fail(e) => {
                assert_eq!(d.observed, None);
                if let Some(attempt) = &event.attempt {
                    assert_eq!(attempt.returned, Some(Observation::Error(e)));
                }
            },
        }
        assert_eq!(d.named, target.site.named);
        d.clone()
    }
}

fn early_controls(census: &Census, anchor: &File) {
    let label = Path::new(LABEL);
    let monitor = Monitor::new(census, Script::default());
    let validate = |d| validate_with(d, anchor.as_fd(), anchor.as_fd(), 0, &monitor);
    let padding = "é".repeat(32768);
    let lookup = ManifestCommand {
        program: ManifestProgram::Lookup(padding.clone()),
        args: Vec::new(),
    };
    for d in [
        Declaration::command(label, &lookup),
        Declaration::build(label, &lookup),
    ] {
        assert!(matches!(validate(d).unwrap().outcome, Verdict::Lookup));
    }
    let long = format!("{padding}\0");
    let oversized = ManifestCommand {
        program: ManifestProgram::Lookup(long.clone()),
        args: Vec::new(),
    };
    let relative = ManifestCommand {
        program: ManifestProgram::RelativePath(long.clone()),
        args: Vec::new(),
    };
    for d in [
        Declaration::entrypoint(label, &long),
        Declaration::command(label, &oversized),
        Declaration::build(label, &relative),
    ] {
        assert_eq!(
            validate(d).unwrap_err().reason(),
            Reason::TooLong {
                actual_bytes: 65537,
                limit: 65536
            }
        );
    }
    assert_eq!(
        validate(Declaration::entrypoint(label, "/bad"))
            .unwrap_err()
            .reason(),
        Reason::MalformedSpelling
    );
    monitor.finish();
    assert!(monitor.events.borrow().is_empty());
    let exact = format!("./{}", &padding[2..]);
    let run = Case::new(census, anchor, anchor, &exact)
        .run(1, Some((0, Change::Fail(libc::ENAMETOOLONG))));
    assert_eq!(run.events.len(), 1);
    assert_eq!(
        run.stop(Stop::Native, Some(libc::ENAMETOOLONG)).operation,
        Op::WholeStat
    );
    let directory = held(anchor.as_raw_fd());
    let selected = witness_stat(anchor.as_raw_fd(), Some(c"./prior"), 0).unwrap();
    nonregular(anchor, c"./prior", selected, [Entrypoint, Command]);
    let run = Case::new(census, anchor, anchor, "./prior").control();
    assert_eq!(run.events.len(), 1);
    assert!(matches!(run.outcome, Verdict::Nonregular));
    assert_eq!(held(anchor.as_raw_fd()), directory);
}

fn local_contrasts(census: &Census, tree: &Layout) {
    let local = Case::new(census, &tree.tools, &tree.tools, "./plugin.py");
    let control = local.control();
    assert_replay(&control);
    let root = control.index(Initial, Rooted, Op::RootHeldStat, None);
    let tools = tree.stat("repo/tools");
    control.events[root]
        .attempt()
        .genuine(Observation::Metadata(tools));
    let sibling = tree.stat("repo/team");
    let d = local.fault(&control, root, Change::Replace(sibling), Stop::Changed);
    assert_eq!((d.expected, d.observed), (Some(tools), Some(sibling)));

    let (dir, base) = forward_fixture();
    early_controls(census, &base);
    forward_disagreement(census, ForwardConflict::NamedType);
    let case = Case::new(census, &base, &base, LOCAL);
    let control = case.control();
    assert_replay(&control);
    let prior = path_stat(dir.path().join("prior"));
    let child = path_stat(dir.path().join("prior/child"));
    let other = path_stat(dir.path().join("prior/plugin.py"));
    let selected = control.confirmed().original.named;
    assert_ne!(other, selected);
    for stage in [Initial, Closing] {
        let whole = control.index(stage, Original, Op::WholeStat, None);
        for raw in [libc::ENOENT, libc::EACCES, libc::ENOTDIR] {
            case.fault(&control, whole, Change::Fail(raw), Stop::Native);
        }
        if stage == Closing {
            for tuple in [
                other,
                Metadata {
                    file_type: libc::S_IFDIR,
                    ..selected
                },
            ] {
                case.fault(&control, whole, Change::Replace(tuple), Stop::Changed);
            }
        }
        for side in [Original, Rooted] {
            let (name, range, tuple) = if side == Rooted {
                (c"prior", 2..7, prior)
            } else {
                (c"child", 11..16, child)
            };
            let named = control.index(stage, side, Op::ForwardNamedStat, Some(name));
            let at = &control.events[named];
            assert_eq!(position(&at.site), Some(range.clone()));
            at.attempt().genuine(Observation::Metadata(tuple));
            if name == c"prior" {
                assert_eq!(at.attempt().request.fd, base.as_raw_fd());
            }
            let first = stage == Initial && side == Original;
            let changed = if first {
                Metadata {
                    file_type: libc::S_IFREG,
                    ..tuple
                }
            } else {
                conflicting_identity(tuple, Conflict::Device, 0)
            };
            case.fault(&control, named, Change::Replace(changed), Stop::Changed);
            case.fault(&control, named, Change::Fail(libc::EACCES), Stop::Native);
            if !first {
                let lost = case.fault(
                    &control,
                    named,
                    Change::Fail(libc::ENOENT),
                    Stop::LostBinding,
                );
                assert_eq!(lost.named, Some(tuple));
            }
            let open = named + 1;
            assert_eq!(control.events[open].site.operation, Op::ForwardSearchOpen);
            for raw in [libc::ENOENT, libc::ENOTDIR, libc::EACCES] {
                let reason = if raw == libc::EACCES {
                    Stop::Native
                } else {
                    Stop::LostBinding
                };
                let d = case.fault(&control, open, Change::Fail(raw), reason);
                assert_eq!(d.named, Some(tuple));
                assert_eq!(position(&d), Some(range.clone()));
            }
            let held = open + 1;
            assert_eq!(control.events[held].site.operation, Op::ForwardHeldStat);
            let d = case.fault(
                &control,
                held,
                Change::Replace(conflicting_identity(tuple, Conflict::Device, 0)),
                Stop::Changed,
            );
            assert_eq!(d.named, Some(tuple));
            assert_eq!(position(&d), Some(range));
            let terminal = control.index(stage, side, Op::TerminalNamedStat, Some(c"plugin.py"));
            let t = &control.events[terminal];
            assert_eq!(position(&t.site), Some(17..26));
            assert_eq!(t.site.from, Some(child));
            t.attempt().genuine(Observation::Metadata(selected));
            case.fault(&control, terminal, Change::Replace(other), Stop::Changed);
            if !first {
                case.fault(
                    &control,
                    terminal,
                    Change::Fail(libc::ENOENT),
                    Stop::LostBinding,
                );
                case.fault(&control, terminal, Change::Fail(libc::EACCES), Stop::Native);
            }
            if stage == Closing && side == Original {
                for (index, real) in [(named, child), (terminal, selected)] {
                    case.fault(
                        &control,
                        index,
                        Change::Replace(Metadata {
                            file_type: libc::S_IFLNK,
                            ..real
                        }),
                        Stop::Changed,
                    );
                }
            }
        }
    }
    for (spelling, op, name, tuple, range) in [
        (
            "./prior/child/plugin.py",
            Op::ForwardHeldStat,
            c"child",
            child,
            8..13,
        ),
        (
            "./prior/plugin.py",
            Op::TerminalNamedStat,
            c"plugin.py",
            other,
            8..17,
        ),
    ] {
        let case = Case::new(census, &base, &base, spelling);
        let control = case.control();
        let index = control.index(Initial, Original, op, Some(name));
        let change = if op == Op::ForwardHeldStat {
            Conflict::Device
        } else {
            Conflict::Type
        };
        let d = case.fault(
            &control,
            index,
            Change::Replace(conflicting_identity(tuple, change, libc::S_IFDIR)),
            Stop::Changed,
        );
        assert_eq!(position(&d), Some(range));
    }
    let fault = Fault {
        index: 6,
        phase: ForwardSearchOpen,
        component: Some((c"child", 11)),
        errno: libc::ENOENT,
    };
    let (outcome, trace) = sampled_run(
        census,
        &base,
        Command,
        c"./prior//./child/plugin.py",
        |request, prefix| fault.inject(base.as_raw_fd(), request, prefix),
    );
    fault.verify(
        outcome,
        &trace.trace,
        c"./prior//./child/plugin.py",
        selected,
    );
}

fn parent_contrasts(census: &Census, t: &Layout) {
    let spare = t.stat("spare");
    for (base, path, child) in [
        (&t.tools, DETOUR, t.stat("repo/tools/detour")),
        (&t.repo, DIRECT, t.stat("repo/inside")),
    ] {
        let case = Case::new(census, base, &t.repo, path);
        let control = case.control();
        for m in [spare, child] {
            let i = control.index(Initial, Original, Op::ParentHeldStat, Some(c".."));
            let d = case.fault(&control, i, Change::Replace(m), Stop::Changed);
            assert_eq!(position(&d), Some(7..9));
            assert_eq!(d.expected, Some(held(base.as_raw_fd())));
        }
        if path == DETOUR {
            let i = control.index(Closing, Original, Op::ParentHeldStat, Some(c".."));
            case.fault(&control, i, Change::Replace(spare), Stop::Changed);
        }
    }
    for (base, root, path) in [
        (&t.tools, &t.repo, RETURN),
        (&t.selected, &t.unrelated, "../shared/plugin.py"),
    ] {
        let case = Case::new(census, base, root, path);
        let control = case.control();
        let i = control.index(Initial, Original, Op::ParentHeldStat, Some(c".."));
        let run = case.run(LIMIT, Some((i, Change::Replace(spare))));
        assert_eq!(run.changes, 1);
        let d = run.stop(Stop::Changed, None);
        assert_eq!(
            (d.stage, d.operation, position(d), d.from),
            (
                Initial,
                Op::ParentHeldStat,
                Some(0..2),
                Some(held(base.as_raw_fd()))
            )
        );
        assert!(run.events.last().unwrap().comparison);
        assert_eq!(
            run.events
                .iter()
                .filter(|e| e.comparison && e.site.comparison == d.comparison)
                .count(),
            1
        );
        let genuine = held(if path == RETURN {
            t.repo.as_raw_fd()
        } else {
            t.branch.as_raw_fd()
        });
        assert_eq!(
            run.events[i].attempt().native,
            Some(Observation::Metadata(genuine))
        );
        assert_eq!(
            run.events[i].attempt().returned,
            Some(Observation::Metadata(spare))
        );
        let previous = &run.events[run.events.len() - 2];
        if path == RETURN {
            assert_eq!(d.side, Original);
            assert_eq!(d.related.as_ref().unwrap().component.range(), 11..16);
            assert_eq!((d.expected, d.observed), (Some(genuine), Some(spare)));
            assert_eq!(
                run.events[i + 1].attempt().request.fd,
                run.events[i - 1].attempt().opened()
            );
            assert!(previous.matches(Initial, Original, Op::ForwardNamedStat));
            previous
                .attempt()
                .genuine(Observation::Metadata(t.stat("repo/tools")));
            assert_eq!(previous.site.name.as_deref(), Some(c"tools"));
            assert_eq!(
                run.events[i + 2].attempt().native,
                Some(Observation::Metadata(t.stat("")))
            );
            assert_eq!(
                run.events[i + 5].attempt().native,
                Some(Observation::Metadata(genuine))
            );
        } else {
            assert_eq!(d.side, Recovery);
            assert_eq!((d.expected, d.observed), (Some(spare), Some(genuine)));
            assert!(
                previous.matches(Initial, Recovery, Op::ParentHeldStat)
                    && previous.site.ancestry_witness
            );
            previous.attempt().genuine(Observation::Metadata(genuine));
            let open = &run.events[run.events.len() - 3];
            assert_eq!(open.attempt().request.fd, base.as_raw_fd());
        }
    }
}

fn recovery_entry_parent(case: &Case<'_>, run: &Run<'_>, t: &Layout) {
    let p = run.confirmed();
    let nested = t.stat("repo/team/nested");
    let team = t.stat("repo/team");
    let found = run.index(Initial, Recovery, Op::EntryNamedStat, Some(c"nested"));
    run.events[found]
        .attempt()
        .genuine(Observation::Metadata(nested));
    let agreement = &run.events[found + 1];
    assert!(agreement.comparison);
    assert_eq!(agreement.site.comparison, Some(Join::EntryParent));
    assert_eq!(position(&agreement.site), Some(0..2));
    assert_eq!(agreement.site.named, Some(nested));
    assert_eq!(agreement.site.expected, Some(team));
    assert_eq!(agreement.site.observed, Some(team));
    assert_eq!(
        run.index(Initial, Recovery, Op::ForwardSearchOpen, Some(c"nested")),
        found + 2
    );
    assert!(p.joins.iter().any(|j| j.kind == Join::EntryParent
        && j.position == 0
        && j.original_index == Some(0)
        && j.expected == team
        && j.observed == team));

    // The second scan names team in repo. An unrelated name can
    // still identify the child of the original '..' from nested.
    let tools = run.index(Initial, Recovery, Op::EntryNamedStat, Some(c"tools"));
    let entry = &run.events[tools];
    let repo = t.stat("repo");
    assert_eq!((entry.site.position, entry.site.entry), (1, Some(0)));
    assert_eq!(entry.site.from, Some(repo));
    assert_eq!(entry.site.original, None);
    entry
        .attempt()
        .genuine(Observation::Metadata(t.stat("repo/tools")));
    assert_eq!(run.events[tools + 1].site.operation, Op::Read);
    assert_eq!(run.events[tools + 2].site.name.as_deref(), Some(c"team"));
    let conflict = case.run(LIMIT, Some((tools, Change::Replace(nested))));
    assert_eq!(conflict.changes, 1);
    let d = conflict.stop(Stop::Changed, None);
    let stat = conflict.events[tools].attempt();
    assert_eq!(stat.request, entry.attempt().request);
    assert_eq!(stat.native, entry.attempt().native);
    assert_eq!(stat.returned, Some(Observation::Metadata(nested)));
    assert_eq!(conflict.events.len(), tools + 2);
    let comparison = &conflict.events[tools + 1];
    assert!(comparison.comparison);
    assert!(comparison.matches(Initial, Recovery, Op::EntryNamedStat));
    check_site(d, &comparison.site);
    assert_eq!(d.comparison, Some(Join::EntryParent));
    assert_eq!((d.position, d.entry), (1, Some(0)));
    assert_eq!(d.name.as_deref(), Some(c"tools"));
    assert_eq!(d.recovering, Some(p.ancestry[1]));
    assert_eq!((d.from, d.named), (Some(repo), Some(nested)));
    let hop = d.original.as_ref().unwrap();
    assert_eq!(hop.index, 0);
    assert_eq!(hop.component.as_c_str(), c"..");
    assert_eq!(position(d), Some(0..2));
    assert_eq!((d.expected, d.observed), (Some(team), Some(repo)));
}

fn recovery_contrasts(census: &Census, t: &Layout) {
    let spare = t.stat("spare");
    let simple = Case::new(census, &t.tools, &t.repo, "./plugin.py");
    let control = simple.control();
    control.confirmed();
    let i = control.index(Initial, Rooted, Op::ForwardNamedStat, Some(c"tools"));
    assert_eq!(control.events[i].attempt().request.fd, t.repo.as_raw_fd());
    simple.fault(&control, i, Change::Replace(spare), Stop::Changed);
    for path in [POPPED, "../plugin.py"] {
        let case = t.team(census, path);
        let run = case.control();
        assert_replay(&run);
        let p = run.confirmed();
        let forward = path == POPPED;
        let team = t.stat("repo/team");
        let nested = t.stat("repo/team/nested");
        assert_eq!(p.original.steps[0], parent_step(0, nested, team));
        assert_eq!(names(&p.recovered), [c"team", c"nested"]);
        assert_eq!(
            p.original.named,
            t.stat(if forward {
                "repo/team/bin/plugin.py"
            } else {
                "repo/team/plugin.py"
            })
        );
        assert_eq!(
            names(&p.endpoint),
            if forward {
                vec![c"team", c"bin"]
            } else {
                vec![c"team"]
            }
        );
        let first = run.index(Initial, Recovery, Op::EntryNamedStat, Some(c"plugin.py"));
        let bin = run.index(Initial, Recovery, Op::EntryNamedStat, Some(c"bin"));
        let (hit, range, expected) = if forward {
            (bin, 3..6, t.stat("repo/team/bin"))
        } else {
            (first, 3..12, p.original.named)
        };
        let probe = &run.events[hit];
        assert_eq!(probe.site.entry, Some(usize::from(forward)));
        assert_eq!(probe.site.position, 0);
        assert_eq!(probe.site.from, Some(team));
        assert_eq!(probe.site.named, Some(expected));
        assert_eq!(probe.site.original_held, forward.then_some(expected));
        assert_eq!(probe.site.recovering, Some(p.ancestry[0]));
        assert_eq!(position(&probe.site), Some(range));
        assert!(run.events[hit + 1].comparison);
        assert_eq!(run.events[hit + 2].site.operation, Op::Read);
        case.fault(&run, hit, Change::Fail(libc::ENOENT), Stop::LostBinding);
        case.fault(&run, hit, Change::Fail(libc::EACCES), Stop::Native);
        if forward {
            recovery_entry_parent(&case, &run, t);
            assert_eq!(run.events[first].site.original, None);
            let skip = case.run(LIMIT, Some((first, Change::Fail(libc::ENOENT))));
            assert_eq!(skip.changes, 1);
            assert!(skip.events[hit + 1].comparison);
            assert_replay(&skip);
            case.fault(&run, hit, Change::Replace(spare), Stop::Changed);
            let open = run.index(Initial, Recovery, Op::ForwardSearchOpen, Some(c"nested"));
            let held = open + 1;
            assert_eq!(run.events[held].site.operation, Op::ForwardHeldStat);
            let d = case.fault(&run, held, Change::Replace(spare), Stop::Changed);
            assert_eq!((d.entry, d.position, d.original), (Some(2), 0, None));
            assert_eq!(
                (d.from, d.expected, d.named),
                (Some(team), Some(nested), Some(nested))
            );
            for raw in [libc::ENOENT, libc::ENOTDIR, libc::EACCES] {
                case.fault(
                    &run,
                    open,
                    Change::Fail(raw),
                    if raw == libc::EACCES {
                        Stop::Native
                    } else {
                        Stop::LostBinding
                    },
                );
            }
            let repeat = run
                .events
                .iter()
                .position(|e| {
                    e.matches(Initial, Recovery, Op::ParentHeldStat) && !e.site.ancestry_witness
                })
                .unwrap();
            case.fault(&run, repeat, Change::Replace(spare), Stop::Changed);
            for stage in [Initial, Closing] {
                let i = run.index(stage, Rooted, Op::ParentHeldStat, Some(c"nested"));
                assert_eq!(
                    run.events[i - 1].attempt().request.fd,
                    run.events[i - 3].attempt().opened()
                );
                let d = case.fault(&run, i, Change::Replace(spare), Stop::Changed);
                assert_eq!(
                    (d.position, d.original, d.from, d.expected),
                    (1, None, Some(nested), Some(team))
                );
            }
        }
    }
}

#[test]
fn confirmation_closing_observations() {
    isolated("confirmation_closing_observations", |census| {
        let tree = Layout::new();
        local_contrasts(&census, &tree);
        parent_contrasts(&census, &tree);
        recovery_contrasts(&census, &tree);
    });
}

fn check_cutoffs(
    case: &Case<'_>,
    change: Option<(usize, Change)>,
    reason: Option<(Stop, Option<i32>)>,
) {
    let control = case.run(LIMIT, change);
    let n = control.cost(control.events.len());
    let paid = case.run(n, change);
    assert_eq!(paid.events.len(), control.events.len());
    assert_eq!(paid.changes, usize::from(change.is_some()));
    match reason {
        Some((why, raw)) => {
            let d = control.stop(why, raw);
            check_site(paid.stop(why, raw), d);
        },
        None if matches!(paid.outcome, Verdict::Outside { .. }) => unrelated_outside(&paid, true),
        None => {
            paid.confirmed();
        },
    }
    // Sweep every adjacent boundary. An entry hit prepays the comparison
    // recorded immediately after it. The other joins pay separately.
    let mut i = 0;
    while i < control.events.len() {
        let event = &control.events[i];
        let hit = !event.comparison
            && event.site.operation == Op::EntryNamedStat
            && event.site.original.is_some();
        if hit {
            assert!(control.events[i + 1].comparison);
        }
        let count = 1 + usize::from(hit);
        for allowance in control.cost(i)..control.cost(i + count) {
            let run = case.run(allowance, change);
            let d = run.stop(Stop::Exhausted, None);
            assert_eq!(run.events.len(), i, "allowance {allowance} at {d}");
            check_site(d, &event.site);
            if event.comparison {
                assert_eq!(d.comparison, event.site.comparison);
                assert_eq!(d.named, event.site.named);
                assert_eq!(d.expected, event.site.expected);
                assert_eq!(d.observed, event.site.observed);
                assert_eq!(d.related, event.site.related);
            }
        }
        i += count;
    }
}

#[test]
fn confirmation_resource_bounds() {
    isolated("confirmation_resource_bounds", |census| {
        let tree = Layout::new();
        let baseline = census.inventory();
        let four: Vec<_> = (0..4)
            .map(|_| File::open(tree.dir.path()).unwrap())
            .collect();
        assert!(new_directories(&baseline, &census.inventory()).len() > 3);
        drop(four);
        census.restored(&baseline, &[]);
        let case = tree.team(&census, POPPED);
        let run = case.control();
        assert_eq!(run.peak, 3);
        let index = |op, name| run.index(Initial, Recovery, op, name);
        let first = index(Op::EntryNamedStat, Some(c"plugin.py"));
        let hit = index(Op::EntryNamedStat, Some(c"bin"));
        let tools = index(Op::EntryNamedStat, Some(c"tools"));
        let open = index(Op::ForwardSearchOpen, Some(c"nested"));
        let held = index(Op::ForwardHeldStat, Some(c"nested"));
        let adopt = index(Op::Adopt, None);
        let spare = tree.stat("spare");
        assert!(run
            .events
            .iter()
            .any(|e| e.site.comparison == Some(Join::AncestryParent)));
        for witness in [true, false] {
            for op in [Op::ParentSearchOpen, Op::ParentHeldStat] {
                assert!(run.events.iter().any(
                    |e| e.matches(Initial, Recovery, op) && e.site.ancestry_witness == witness
                ));
            }
        }
        check_cutoffs(&case, None, None);
        check_cutoffs(&case, Some((first, Change::Fail(libc::ENOENT))), None);
        for (i, change, why, raw) in [
            (
                hit,
                Change::Fail(libc::ENOENT),
                Stop::LostBinding,
                Some(libc::ENOENT),
            ),
            (hit, Change::Replace(spare), Stop::Changed, None),
            (
                tools,
                Change::Replace(tree.stat("repo/team/nested")),
                Stop::Changed,
                None,
            ),
            (
                open,
                Change::Fail(libc::ENOTDIR),
                Stop::LostBinding,
                Some(libc::ENOTDIR),
            ),
            (held, Change::Replace(spare), Stop::Changed, None),
            (
                adopt,
                Change::Fail(libc::EMFILE),
                Stop::Native,
                Some(libc::EMFILE),
            ),
        ] {
            check_cutoffs(&case, Some((i, change)), Some((why, raw)));
        }
        for (reads, why, raw) in [
            (Reads::End, Stop::NoMatchingEntry, None),
            (Reads::Error, Stop::Native, Some(libc::EIO)),
        ] {
            let short = Case {
                reads,
                ..tree.team(&census, POPPED)
            };
            check_cutoffs(&short, None, Some((why, raw)));
            assert_eq!(
                short.control().events.last().unwrap().site.operation,
                Op::Read
            );
        }
        let terminal = tree.team(&census, "../plugin.py");
        let hit =
            terminal
                .control()
                .index(Initial, Recovery, Op::EntryNamedStat, Some(c"plugin.py"));
        check_cutoffs(&terminal, None, None);
        check_cutoffs(
            &terminal,
            Some((hit, Change::Fail(libc::ENOENT))),
            Some((Stop::LostBinding, Some(libc::ENOENT))),
        );
        let local = Case::new(&census, &tree.tools, &tree.tools, "./plugin.py");
        let root = local
            .control()
            .index(Initial, Rooted, Op::RootHeldStat, None);
        check_cutoffs(
            &local,
            Some((root, Change::Replace(tree.stat("repo/team")))),
            Some((Stop::Changed, None)),
        );
        let returning = Case::new(&census, &tree.tools, &tree.repo, RETURN);
        check_cutoffs(&returning, None, None);
        let hop = returning
            .control()
            .index(Initial, Original, Op::ParentHeldStat, Some(c".."));
        check_cutoffs(
            &returning,
            Some((hop, Change::Replace(spare))),
            Some((Stop::Changed, None)),
        );
        check_cutoffs(
            &Case::new(
                &census,
                &tree.selected,
                &tree.unrelated,
                "../shared/plugin.py",
            ),
            None,
            None,
        );
        let (_dir, base) = forward_fixture();
        check_cutoffs(
            &Case::new(&census, &base, &base, REPEAT_NAME),
            None,
            Some((Stop::RepeatedBinding, None)),
        );
        let repeated = Case::new(&census, &tree.selected, &tree.branch, REPEAT_PARENT);
        assert_eq!(
            repeated
                .control()
                .events
                .iter()
                .filter(|e| e.site.comparison == Some(Join::OriginalParent))
                .count(),
            2
        );
        check_cutoffs(&repeated, None, Some((Stop::RepeatedParent, None)));
    });
}

#[test]
fn confirmation_native_readdir_errno() {
    isolated("confirmation_native_readdir_errno", |census| {
        let (dir, base) = fixture();
        File::create(dir.path().join("known")).unwrap();
        for error_at in [None, Some(1)] {
            let read = |limit| {
                let monitor = Monitor::new(
                    &census,
                    Script {
                        reads: Reads::Raw(error_at),
                        ..Script::default()
                    },
                );
                let result = read_fixture(base.as_fd(), limit, &monitor);
                monitor.finish();
                assert_eq!(monitor.closed.get(), 1);
                assert_eq!(monitor.dropped.get(), 0);
                let calls = monitor.raw.get();
                let events = monitor.events.borrow();
                assert_eq!(calls + 2, events.len());
                assert_eq!(events[0].site.operation, Op::ReadableOpen);
                assert_eq!(events[1].site.operation, Op::Adopt);
                (result, calls)
            };
            let (_, calls) = read(20);
            assert!((2..=16).contains(&calls));
            let prefix = 2 + 1 + calls - 1;
            let (blocked, count) = read(prefix);
            assert_eq!(count, calls - 1);
            let d = blocked.unwrap_err();
            assert_eq!(
                (d.reason, d.operation, d.errno),
                (Stop::Exhausted, Op::Read, None)
            );
            let (paid, count) = read(prefix + 1);
            assert_eq!(count, calls);
            if error_at.is_some() {
                assert_eq!(calls, 2);
                let d = paid.unwrap_err();
                assert_eq!(
                    (d.reason, d.operation, d.errno),
                    (Stop::Native, Op::Read, Some(libc::EIO))
                );
            } else {
                let names = paid.unwrap();
                assert!(names.contains(&c"known".to_owned()));
                assert_eq!(names.len() + 1, calls);
            }
        }
    });
}

fn unreadable_ancestor(census: &Census) -> bool {
    let scratch = permission_scratch();
    let ancestor = scratch.path().join("repo/team");
    let nested = ancestor.join("nested");
    let outside = scratch.path().join("unrelated");
    fs::create_dir_all(&nested).unwrap();
    fs::create_dir(&outside).unwrap();
    File::create(nested.join("plugin.py")).unwrap();
    let base = File::open(nested).unwrap();
    let git = File::open(scratch.path().join("repo")).unwrap();
    let other = File::open(outside).unwrap();
    let mut guard = RestrictedMode::new(File::open(&ancestor).unwrap(), 0o100);
    let readable = || {
        open_at(
            guard.file.as_raw_fd(),
            c".",
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        )
    };
    let denied = read_denied(readable());
    if denied {
        let candidate = Case::new(census, &base, &git, "./plugin.py").control();
        let d = candidate.stop(Stop::Native, Some(libc::EACCES));
        assert_eq!(
            (d.stage, d.side, d.operation),
            (Initial, Recovery, Op::ReadableOpen)
        );
        assert_eq!(d.from, Some(held(guard.file.as_raw_fd())));
        assert!(candidate
            .events
            .last()
            .unwrap()
            .matches(Initial, Recovery, Op::ReadableOpen));
        unrelated_outside(
            &Case::new(census, &base, &other, "./plugin.py").control(),
            false,
        );
        assert!(read_denied(readable()));
    }
    guard.restore().unwrap();
    drop(File::open(ancestor).unwrap());
    denied
}

#[test]
fn confirmation_views_bound_source_and_spelling_and_omit_argv_and_routes() {
    use super::{tests::renderings, validate_manifest_path};
    let (dir, root) = fixture();
    let nested = dir.path().join("RecoveredSecret");
    fs::create_dir_all(nested.join("InteriorSecret")).unwrap();
    File::create(nested.join("InteriorSecret/endpoint")).unwrap();
    let base = File::open(&nested).unwrap();
    let mut label = b"./label-\xff\n".to_vec();
    label.resize(255, b's');
    label.extend(b"LSourceTail");
    let source = Path::new(OsStr::from_bytes(&label));
    let spelling = format!("{}ok/../InteriorSecret/endpoint", "./".repeat(127));
    fs::create_dir(nested.join("ok")).unwrap();
    let command = ManifestCommand {
        program: ManifestProgram::RelativePath(spelling.clone()),
        args: vec![format!("PrivateArgv{}", "a".repeat(7000))],
    };
    let decl = Declaration::command(source, &command);
    let result = validate_manifest_path(decl, base.as_fd(), root.as_fd()).unwrap();
    assert_eq!(
        result.declaration.source_path().as_os_str().as_bytes(),
        label
    );
    assert_eq!(result.declaration.spelling(), spelling);
    assert_eq!(result.declaration.args().unwrap(), command.args);
    let Verdict::Confirmed(proof) = &result.outcome else {
        panic!("{result}")
    };
    assert_eq!(names(&proof.recovered), [c"RecoveredSecret"]);
    assert_eq!(
        names(&proof.endpoint),
        [c"RecoveredSecret", c"InteriorSecret"]
    );
    assert_eq!(proof.original.steps.len(), 3);
    for text in renderings(&result) {
        assert!(
            text.contains(r"\xff\n")
                && text.contains("sL\" [truncated]")
                && text.contains("ok\" [truncated]"),
            "{text}"
        );
    }
    for text in renderings(&result)
        .into_iter()
        .chain(renderings(&result.outcome))
        .chain(renderings(proof))
    {
        assert!(text.len() < 5120);
        for omitted in [
            "PrivateArgv",
            "SourceTail",
            "RecoveredSecret",
            "InteriorSecret",
            "Forward",
            "TerminalParent",
        ] {
            assert!(!text.contains(omitted), "{text}");
        }
    }
    struct Deny;
    impl Observations for Deny {
        fn dispatch(&self, site: &Site, r: Request<'_>) -> NativeResult {
            if site.operation == Op::TerminalNamedStat
                && site.side == Rooted
                && site.stage == Closing
            {
                Err(libc::EACCES)
            } else {
                native_dispatch(r)
            }
        }
    }
    let refusal = validate_with(decl, base.as_fd(), root.as_fd(), LIMIT, &Deny).unwrap();
    let Verdict::Insufficient(d) = &refusal.outcome else {
        panic!("{refusal}")
    };
    assert_eq!(d.errno, Some(libc::EACCES));
    for text in renderings(&refusal)
        .into_iter()
        .chain(renderings(&refusal.outcome))
        .chain(renderings(d))
    {
        assert!(
            text.len() < 5120
                && text.contains("Closing Rooted TerminalNamedStat")
                && !text.contains("PrivateArgv"),
            "{text}"
        );
    }
}
