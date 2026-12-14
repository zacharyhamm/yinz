//! Independent native witnesses and invocation-local audit of the borrowed APIs.
use super::super::paths::native;
#[cfg(target_os = "linux")]
use super::super::PartialStatx;
use super::super::{discover_manifest_path, validate_manifest_path};
pub(in super::super) use super::links::{closing, fstatat_request, link_read, returned};
#[cfg(target_os = "linux")]
pub(in super::super) use super::links::{qualification, statx_request};
use super::*;
use NativeAttachment::*;

#[cfg(target_os = "linux")]
pub(super) const DUAL: u32 = 0x5101;
#[cfg(target_os = "linux")]
const ORDINARY: u32 = 0x1101;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edit {
    Fail(i32),
    #[cfg(target_os = "linux")]
    Mask(u32),
    #[cfg(target_os = "linux")]
    Kind,
    #[cfg(target_os = "linux")]
    Id(u64),
    #[cfg(target_os = "macos")]
    Word(usize),
    #[cfg(target_os = "macos")]
    Missing,
    #[cfg(target_os = "macos")]
    BadFd,
}

#[derive(Clone, Copy, Default)]
struct Plan {
    #[cfg(target_os = "linux")]
    ordinary_files: bool,
    #[cfg(target_os = "linux")]
    ordinary_at: Option<usize>,
    setup: Option<(usize, i32)>,
    change: Option<(usize, Edit)>,
}

#[derive(Debug, PartialEq, Eq)]
struct Record {
    operation: Op,
    stage: ValidationStage,
    side: ValidationSide,
    position: usize,
    prefix: bool,
    request: RequestRecord,
    native: NativeOperation,
    parent: Metadata,
    result: Option<Observation>,
    setup: Option<i32>,
    edit: Option<Edit>,
    reads: usize,
    scoped: Option<(u64, u64)>,
    #[cfg(target_os = "linux")]
    mask: Option<u32>,
    #[cfg(target_os = "linux")]
    raw: Option<(u32, u64)>,
    #[cfg(target_os = "macos")]
    raw: Option<[i32; 2]>,
}

impl Record {
    fn matches(&self, stage: ValidationStage, side: ValidationSide, op: Op) -> bool {
        (self.stage, self.side, self.operation) == (stage, side, op)
    }
    fn metadata(&self) -> Metadata {
        let Some(Observation::Metadata(m)) = self.result else {
            panic!("{self:?}")
        };
        m
    }
    fn opened(&self) -> RawFd {
        let Some(Observation::Directory(fd)) = self.result else {
            panic!("{self:?}")
        };
        fd
    }
}

struct Recorder {
    base: RawFd,
    root: RawFd,
    path: CString,
    plan: Plan,
    calls: Vec<Record>,
    active: Vec<RawFd>,
    stream: Option<RawFd>,
    reads: usize,
}

impl Recorder {
    fn reap(&mut self) {
        self.active.retain(|fd| {
            if unsafe { libc::fcntl(*fd, libc::F_GETFD) } < 0 {
                assert_eq!(errno(), libc::EBADF);
                false
            } else {
                true
            }
        });
    }
    // Guard the verifier's dispatch, independent of startup or a process
    // fd census. Only the two borrowed directories and live acquisitions
    // may supply operands. These fixtures have a closed set of native names.
    fn admits(&self, r: Request<'_>) -> bool {
        if r.fd < 0 || !(r.fd == self.base || r.fd == self.root || self.active.contains(&r.fd)) {
            return false;
        }
        let whole = |n: &CStr| {
            r.fd == self.base
                && n == self.path.as_c_str()
                && !n.to_bytes().starts_with(b"/")
                && !n
                    .to_bytes()
                    .split(|b| *b == b'/')
                    .any(|part| part == b"proc")
        };
        let directory = |n: &CStr| {
            matches!(
                n.to_bytes(),
                b"target" | b"release" | b"shared" | b"tools" | b"detour"
            )
        };
        match r.call {
            Call::Stat | Call::NameMax | Call::Liveness => true,
            Call::StatAt { name, flags: 0 } => whole(name),
            Call::StatAt { name, flags } => {
                flags == NOFOLLOW
                    && (directory(name) || matches!(name.to_bytes(), b"my-plugin" | b"plugin.py"))
            },
            Call::ReadLink { .. } => false,
            #[cfg(target_os = "linux")]
            Call::Qualify(_) | Call::FilesystemType => false,
            Call::Scoped(name) => directory(name),
            Call::OpenAt { name, flags } => {
                (flags == SEARCH && (name == c".." || directory(name)))
                    || (name == c"."
                        && flags
                            == libc::O_DIRECTORY
                                | libc::O_NOFOLLOW
                                | libc::O_CLOEXEC
                                | libc::O_RDONLY)
            },
            #[cfg(target_os = "linux")]
            Call::Fallback(name) => whole(name),
            #[cfg(target_os = "macos")]
            Call::Filesystem => true,
        }
    }
}

thread_local! {
    static RECORD: RefCell<Option<Recorder>> = const { RefCell::new(None) };
}

fn recording<T>(f: impl FnOnce(&mut Recorder) -> T) -> Option<T> {
    RECORD.with_borrow_mut(|slot| slot.as_mut().map(f))
}

pub(in super::super) fn read() {
    recording(|log| {
        assert!(log.stream.is_some());
        log.reads += 1;
    });
}

pub(in super::super) fn stream(fd: RawFd, start: bool) {
    recording(|log| {
        assert!(log.active.contains(&fd));
        if start {
            assert_eq!(log.stream.replace(fd), None);
        } else {
            assert_eq!(log.stream.take(), Some(fd));
            assert_eq!(unsafe { libc::fcntl(fd, libc::F_GETFD) }, -1);
            assert_eq!(errno(), libc::EBADF);
        }
    });
}

pub(in super::super) fn dispatch(site: Option<&Site>, r: Request<'_>) -> NativeResult {
    #[cfg(target_os = "linux")]
    if let Some(s) = site
        && let Some(reply) = super::roster::directory::dispatch(s, r)
    {
        return reply;
    }
    let forced = recording(|log| {
        log.reap();
        assert!(log.admits(r), "denied {r:?}");
        let i = log.calls.len();
        let setup = log.plan.setup.filter(|(at, _)| *at == i).map(|(_, e)| e);
        let edit = log.plan.change.filter(|(at, _)| *at == i).map(|(_, e)| e);
        assert!(setup.is_none() || edit.is_none());
        let (operation, stage, side, position, prefix) = match site {
            Some(s) => (s.operation, s.stage, s.side, s.position, s.recovered_prefix),
            None => (
                r.phase.map_or(Op::WholeStat, Into::into),
                Initial,
                Original,
                log.calls
                    .iter()
                    .filter(|c| {
                        matches!(c.operation, Op::ForwardHeldStat | Op::ParentHeldStat)
                            && c.native != NativeOperation::Fstatfs
                    })
                    .count(),
                false,
            ),
        };
        let parent = held(r.fd);
        match operation {
            Op::WholeStat | Op::BaseHeldStat => assert_eq!(r.fd, log.base),
            Op::RootHeldStat => assert_eq!(r.fd, log.root),
            Op::TerminalNamedStat => {
                let name = log.path.to_bytes().rsplit(|b| *b == b'/').next().unwrap();
                assert_eq!(
                    r.call,
                    Call::StatAt {
                        name: &cstr(name),
                        flags: NOFOLLOW
                    }
                );
            },
            _ => {},
        }
        if matches!(operation, Op::ForwardHeldStat | Op::ParentHeldStat) && r.call == Call::Stat {
            assert_eq!(log.calls.last().unwrap().opened(), r.fd);
        }
        log.calls.push(Record {
            request: r.into(),
            operation,
            stage,
            side,
            position,
            prefix,
            native: r.call.operation(),
            parent,
            setup,
            edit,
            result: None,
            reads: log.reads,
            scoped: None,
            raw: None,
            #[cfg(target_os = "linux")]
            mask: None,
        });
        if matches!(r.call, Call::Scoped(_)) {
            return None;
        }
        #[cfg(target_os = "linux")]
        if matches!(r.call, Call::StatAt { .. } | Call::Stat) {
            return None;
        }
        setup.or(match edit {
            Some(Edit::Fail(e)) => Some(e),
            _ => None,
        })
    });
    let Some(forced) = forced else {
        return native::dispatch(r);
    };
    let result = forced.map_or_else(|| native::dispatch(r), Err);
    recording(|log| {
        let call = log.calls.last_mut().unwrap();
        call.result = match &result {
            Ok(Reply::Directory(fd)) => {
                let raw = fd.as_raw_fd();
                assert!(!log.active.contains(&raw));
                log.active.push(raw);
                assert!(log.active.len() <= if site.is_some() { 3 } else { 2 });
                Some(Observation::Directory(raw))
            },
            Ok(Reply::Metadata(m)) => {
                let witness = match r.call {
                    Call::Stat => call.parent,
                    Call::StatAt { name, flags } => witness_stat(r.fd, Some(name), flags).unwrap(),
                    #[cfg(target_os = "linux")]
                    Call::Fallback(name) => witness_stat(r.fd, Some(name), 0).unwrap(),
                    _ => unreachable!(),
                };
                assert_eq!(m.object(), witness.object());
                #[cfg(target_os = "linux")]
                if call.native == NativeOperation::Statx
                    && call.edit.is_none()
                    && call.mask == Some(DUAL)
                {
                    assert_eq!(m.attachment, witness.attachment);
                }
                Some(Observation::Metadata(*m))
            },
            Err(e) => Some(Observation::Error(*e)),
            _ => None,
        };
    });
    result
}

pub(in super::super) fn scoped(
    fd: RawFd,
    name: &CStr,
    flags: u64,
    resolve: u64,
) -> Result<(), i32> {
    super::links::scoped(fd, name, flags, resolve)?;
    recording(|log| {
        let call = log.calls.last_mut().unwrap();
        assert_eq!(call.request.fd, fd);
        assert_eq!(
            call.request.call,
            CallRecord::OpenAt(name.to_owned(), SEARCH)
        );
        assert_eq!(call.side, Rooted);
        assert_eq!(call.operation, Op::ForwardSearchOpen);
        #[cfg(target_os = "linux")]
        assert_eq!((flags, resolve), (SEARCH as u64, 0x0c));
        #[cfg(target_os = "macos")]
        assert_eq!(
            (flags, resolve),
            ((SEARCH | libc::O_NOFOLLOW_ANY) as u64, 0)
        );
        call.scoped = Some((flags, resolve));
        match (call.setup, call.edit) {
            (Some(e), _) | (_, Some(Edit::Fail(e))) => Err(e),
            _ => Ok(()),
        }
    })
    .unwrap_or(Ok(()))
}

#[cfg(target_os = "linux")]
pub(in super::super) fn request_mask(
    fd: RawFd,
    name: &CStr,
    flags: i32,
    mask: u32,
) -> Result<u32, i32> {
    recording(|log| {
        let i = log.calls.len() - 1;
        let call = &mut log.calls[i];
        assert_eq!(mask, DUAL);
        assert_eq!(call.request.fd, fd);
        match &call.request.call {
            CallRecord::Stat => assert_eq!((name, flags), (c"", libc::AT_EMPTY_PATH)),
            CallRecord::StatAt(n, f) => assert_eq!((name, flags), (n.as_c_str(), *f)),
            _ => unreachable!(),
        }
        let file = matches!(call.operation, Op::WholeStat | Op::TerminalNamedStat);
        let requested = if log.plan.ordinary_at == Some(i) || (log.plan.ordinary_files && file) {
            ORDINARY
        } else {
            mask
        };
        call.mask = Some(requested);
        if let Some(Edit::Fail(errno)) = call.edit {
            return Err(errno);
        }
        Ok(requested)
    })
    .unwrap_or(Ok(mask))
}

#[cfg(target_os = "linux")]
pub(in super::super) fn statx(st: &mut libc::statx) {
    super::links::statx_reply(st);
    super::roster::directory::mask(st.stx_mask);
    recording(|log| {
        let call = log.calls.last_mut().unwrap();
        call.raw = Some((st.stx_mask, st.stx_mnt_id));
        match call.edit {
            Some(Edit::Mask(bits)) => st.stx_mask &= bits,
            Some(Edit::Id(bits)) => st.stx_mnt_id ^= bits,
            Some(Edit::Kind) => {
                st.stx_mask = st.stx_mask & !0x5000
                    | if st.stx_mask & 0x4000 != 0 {
                        0x1000
                    } else {
                        0x4000
                    }
            },
            None => {},
            _ => unreachable!(),
        }
    });
}

#[cfg(target_os = "macos")]
pub(in super::super) fn filesystem_fd(fd: RawFd) -> RawFd {
    recording(|log| {
        let call = log.calls.last().unwrap();
        assert_eq!(call.request.fd, fd);
        let object = &log.calls[log.calls.len() - 2];
        assert_eq!(object.native, NativeOperation::Fstat);
        assert_eq!(object.request.fd, fd);
        if call.edit == Some(Edit::BadFd) {
            -1
        } else {
            fd
        }
    })
    .unwrap_or(fd)
}

#[cfg(target_os = "macos")]
pub(in super::super) fn filesystem(mut words: [i32; 2]) -> Option<[i32; 2]> {
    recording(|log| {
        let call = log.calls.last_mut().unwrap();
        assert_eq!(call.parent.attachment, Filesystem(words));
        call.raw = Some(words);
        match call.edit {
            Some(Edit::Word(i)) => words[i] ^= 1,
            Some(Edit::Missing) => return None,
            None => {},
            _ => unreachable!(),
        }
        Some(words)
    })
    .unwrap_or(Some(words))
}

const COMMAND: &str = "./target/release/my-plugin";
const SIBLING: &str = "../shared/plugin.py";
const NESTED: &str = "plugin.py";

struct Fixtures {
    local: File,
    tools: File,
    repo: File,
    #[cfg(target_os = "linux")]
    release: File,
    _owner: TempDir,
}

impl Fixtures {
    fn new() -> Self {
        let owner = tempfile::tempdir().unwrap();
        for file in [
            "local/target/release/my-plugin",
            "repo/tools/plugin.py",
            "repo/shared/plugin.py",
        ] {
            let path = owner.path().join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            File::create(path).unwrap();
        }
        let open = |path: &str| File::open(owner.path().join(path)).unwrap();
        Self {
            local: open("local"),
            tools: open("repo/tools"),
            repo: open("repo"),
            #[cfg(target_os = "linux")]
            release: open("local/target/release"),
            _owner: owner,
        }
    }
    fn case<'a>(&'a self, path: &'a str, validation: bool) -> Fixture<'a> {
        let local = path.starts_with("./target");
        Fixture {
            path,
            validation,
            base: if local { &self.local } else { &self.tools },
            root: if local { &self.local } else { &self.repo },
            local,
        }
    }
}

struct Fixture<'a> {
    path: &'a str,
    validation: bool,
    base: &'a File,
    root: &'a File,
    local: bool,
}

#[derive(Debug)]
enum End {
    Regular,
    Confirmed(Box<ManifestPathProof>),
    Nonregular,
    OriginalError(NativeOperation, i32),
    Auxiliary(Aux),
    Insufficient(
        Option<ManifestPathPhase>,
        Option<ManifestPathComponent>,
        NativeOperation,
        EvidenceGap,
        Option<Metadata>,
        Option<Metadata>,
    ),
    Refused(Box<Site>),
}

struct Sample {
    calls: Vec<Record>,
    initial: Option<NativeSelection>,
    end: End,
}

impl Fixture<'_> {
    fn run(&self, plan: Plan) -> Sample {
        let base = self.base.as_raw_fd();
        let root = self.root.as_raw_fd();
        let borrowed = (held(base), held(root));
        let path = cstr(self.path);
        let recorder = Recorder {
            base,
            root,
            path,
            plan,
            calls: Vec::new(),
            active: Vec::new(),
            stream: None,
            reads: 0,
        };
        for denied in [
            full_request(base, c"/proc/self/fd"),
            full_request(base, c"/absolute"),
            full_request(libc::AT_FDCWD, c"plugin.py"),
            full_request(RawFd::MAX, c"plugin.py"),
            named_request(base, ForwardNamedStat, c"proc"),
        ] {
            assert!(!recorder.admits(denied));
        }
        let command = ManifestCommand {
            program: ManifestProgram::RelativePath(self.path.to_owned()),
            args: vec!["kept".into()],
        };
        let source = Path::new("./source//plugin.kdl");
        let declaration = if self.local {
            Declaration::command(source, &command)
        } else {
            Declaration::entrypoint(source, self.path)
        };
        let check = |actual: Declaration<'_>| {
            assert_eq!(actual.field(), declaration.field());
            assert_eq!(
                actual.source_path().as_os_str().as_bytes(),
                source.as_os_str().as_bytes()
            );
            assert_eq!(actual.spelling(), self.path);
            if self.local {
                assert!(std::ptr::eq(
                    actual.args().unwrap(),
                    command.args.as_slice()
                ));
            } else {
                assert!(actual.args().is_none());
            }
        };
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                RECORD.take();
            }
        }
        let _reset = Reset;
        assert!(RECORD.replace(Some(recorder)).is_none());
        let (initial, end) = if self.validation {
            let result =
                validate_manifest_path(declaration, self.base.as_fd(), self.root.as_fd()).unwrap();
            check(result.declaration);
            let initial = result
                .initial_partial
                .map(NativeSelection::Partial)
                .or(result.initial_selection.map(NativeSelection::Complete));
            assert_eq!(
                result.initial_selection,
                initial.and_then(NativeSelection::metadata)
            );
            let end = match result.outcome {
                Verdict::Confirmed(p) => End::Confirmed(p),
                Verdict::Nonregular => End::Nonregular,
                Verdict::Insufficient(d) => {
                    assert!(matches!(d.reason, Stop::Evidence(_) | Stop::Native));
                    assert!(d.operation != Op::WholeStat || d.errno.is_none());
                    End::Refused(d)
                },
                Verdict::Contradiction(d) => {
                    assert_eq!((d.reason, d.errno), (Stop::Changed, None));
                    End::Refused(d)
                },
                Verdict::OriginalError(d) => {
                    assert_eq!(
                        (d.operation, d.reason, d.side),
                        (Op::WholeStat, Stop::Native, Original)
                    );
                    assert_eq!(d.stage, Initial);
                    assert!(initial.is_none());
                    #[cfg(target_os = "linux")]
                    if d.native == Some(NativeOperation::Fstatat) {
                        assert_eq!(d.statx_errno, Some(libc::ENOSYS));
                    }
                    End::OriginalError(d.native.unwrap(), d.errno.unwrap())
                },
                other => panic!("{other:?}"),
            };
            (initial, end)
        } else {
            let result = discover_manifest_path(declaration, self.base.as_fd()).unwrap();
            check(result.declaration());
            match result.outcome {
                Outcome::Regular {
                    initial_selection,
                    named,
                    name,
                    parent,
                    ..
                } => {
                    assert_eq!(initial_selection, named);
                    assert_eq!(&self.path.as_bytes()[name.range()], name.as_bytes());
                    assert_eq!(
                        held(parent.as_fd().as_raw_fd()),
                        recording(|log| log.calls.last().unwrap().parent).unwrap()
                    );
                    (
                        Some(NativeSelection::Complete(initial_selection)),
                        End::Regular,
                    )
                },
                Outcome::Nonregular { initial_selection } => {
                    (Some(initial_selection), End::Nonregular)
                },
                Outcome::AuxiliaryError {
                    initial_selection,
                    error,
                } => (
                    Some(NativeSelection::Complete(initial_selection)),
                    End::Auxiliary(error),
                ),
                Outcome::Insufficient {
                    initial_selection,
                    phase,
                    component,
                    operation,
                    gap,
                    expected,
                    observed,
                } => (
                    Some(initial_selection),
                    End::Insufficient(phase, component, operation, gap, expected, observed),
                ),
                Outcome::OriginalError {
                    errno,
                    operation,
                    statx_errno,
                } => {
                    assert_eq!(
                        statx_errno,
                        (cfg!(target_os = "linux") && operation == NativeOperation::Fstatat)
                            .then_some(libc::ENOSYS)
                    );
                    (None, End::OriginalError(operation, errno))
                },
                other => panic!("{other:?}"),
            }
        };
        let mut log = RECORD.take().unwrap();
        log.reap();
        assert!(log.active.is_empty() && log.stream.is_none());
        assert_eq!((held(base), held(root)), borrowed);
        assert_eq!(
            log.calls.last().unwrap().reads,
            log.reads,
            "unexpected later read"
        );
        assert_eq!(
            log.calls.iter().filter(|c| c.setup.is_some()).count(),
            usize::from(plan.setup.is_some())
        );
        assert_eq!(
            log.calls.iter().filter(|c| c.edit.is_some()).count(),
            usize::from(plan.change.is_some())
        );
        if let Some(selection) = initial {
            let first = log
                .calls
                .iter()
                .find(|c| {
                    c.operation == Op::WholeStat && !matches!(c.result, Some(Observation::Error(_)))
                })
                .unwrap();
            match selection {
                NativeSelection::Complete(m) => assert_eq!(first.metadata(), m),
                NativeSelection::Partial(_) => assert_eq!(first.result, None),
            }
        }
        if let End::Refused(d) = &end {
            let last = log.calls.last().unwrap();
            assert!(last.matches(d.stage, d.side, d.operation));
            assert_eq!(
                (last.position, last.prefix),
                (d.position, d.recovered_prefix)
            );
            if let Some(pos) = &d.original {
                assert_eq!(
                    &self.path.as_bytes()[pos.component.range()],
                    pos.component.as_bytes()
                );
            }
        }
        Sample {
            calls: log.calls,
            initial,
            end,
        }
    }
}

impl Sample {
    fn index(&self, stage: ValidationStage, side: ValidationSide, op: Op) -> usize {
        self.calls
            .iter()
            .position(|r| r.matches(stage, side, op))
            .unwrap()
    }

    fn changed(&self, case: &Fixture<'_>, plan: Plan, i: usize, edit: Edit) -> Self {
        let run = case.run(Plan {
            change: Some((i, edit)),
            ..plan
        });
        assert_eq!(run.calls[..i], self.calls[..i]);
        let actual = &run.calls[i];
        let expected = &self.calls[i];
        assert_eq!(actual.request, expected.request);
        assert_eq!(actual.parent, expected.parent);
        assert_eq!(actual.native, expected.native);
        #[cfg(target_os = "linux")]
        assert_eq!(actual.mask, expected.mask);
        if !matches!(edit, Edit::Fail(_)) {
            #[cfg(target_os = "linux")]
            assert_eq!(actual.raw, expected.raw);
            #[cfg(target_os = "macos")]
            if edit != Edit::BadFd {
                assert_eq!(actual.raw, expected.raw);
            }
        }
        if i != 0 {
            assert_eq!(run.initial, self.initial);
        }
        run
    }

    fn refusal(&self, reason: Stop, raw: Option<i32>) -> &Site {
        let End::Refused(d) = &self.end else {
            panic!("{:?}", self.end)
        };
        assert_eq!((d.reason, d.errno), (reason, raw));
        d
    }

    fn success(&self, case: &Fixture<'_>) -> Metadata {
        let selection = self.initial.unwrap().metadata().unwrap();
        assert_eq!(selection.file_type, libc::S_IFREG);
        assert_eq!(
            self.calls[0].request,
            full_request(case.base.as_raw_fd(), &cstr(case.path)).into()
        );
        assert_eq!(self.calls.last().unwrap().metadata(), selection);
        let terminal = self.index(Initial, Original, Op::TerminalNamedStat);
        assert_eq!(self.calls[terminal].metadata(), selection);
        if !case.validation {
            assert!(matches!(self.end, End::Regular));
            return selection;
        }
        let End::Confirmed(p) = &self.end else {
            panic!("{:?}", self.end)
        };
        assert_eq!(p.root, held(case.root.as_raw_fd()));
        assert_eq!(p.original.base, held(case.base.as_raw_fd()));
        assert_eq!(p.original.named, selection);
        assert_eq!(p.original.terminal_parent, self.calls[terminal].parent);
        assert_eq!(
            p.arrival,
            match case.path {
                NESTED => None,
                SIBLING => Some(1),
                _ => Some(0),
            }
        );
        if case.path == NESTED {
            assert_eq!(names(&p.recovered), [c"tools"]);
            assert_eq!(p.recovered[0].child, p.original.base);
            assert!(self.calls.iter().any(|r| r.operation == Op::EntryNamedStat
                && r.reads > 0
                && r.request.call == CallRecord::StatAt(c"tools".into(), NOFOLLOW)));
        }
        for stage in [Initial, Closing] {
            for (side, op) in [
                (Original, Op::WholeStat),
                (Original, Op::TerminalNamedStat),
                (Rooted, Op::TerminalNamedStat),
            ] {
                let i = self.index(stage, side, op);
                assert_eq!(self.calls[i].metadata(), selection);
                assert_eq!(
                    self.calls
                        .iter()
                        .filter(|r| r.matches(stage, side, op))
                        .count(),
                    1
                );
            }
            for kind in [Join::TerminalParent, Join::RecoveredBase] {
                if kind == Join::RecoveredBase && case.path != NESTED {
                    continue;
                }
                assert!(p
                    .joins
                    .iter()
                    .any(|j| j.kind == kind && j.stage == stage && j.expected == j.observed));
            }
            for prefix in [true, false] {
                if prefix && case.path != NESTED {
                    continue;
                }
                assert!(self
                    .calls
                    .iter()
                    .any(|r| r.matches(stage, Rooted, Op::ForwardHeldStat) && r.prefix == prefix));
            }
        }
        assert!(self
            .calls
            .last()
            .unwrap()
            .matches(Closing, Rooted, Op::TerminalNamedStat));
        let attempts: Vec<_> = self
            .calls
            .iter()
            .filter(|c| c.native == NativeOperation::ScopedOpen)
            .collect();
        assert_eq!(p.scoped.len(), attempts.len());
        for (saved, r) in p.scoped.iter().zip(attempts) {
            assert_eq!(
                (saved.stage, saved.position, saved.recovered_prefix),
                (r.stage, r.position, r.prefix)
            );
            assert_eq!(
                saved.errno,
                match r.result {
                    Some(Observation::Error(e)) => Some(e),
                    _ => None,
                }
            );
        }
        selection
    }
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

#[cfg(target_os = "linux")]
fn linux_controls(tree: &Fixtures) {
    let fd = tree.local.as_raw_fd();
    let mut pairs = Vec::new();
    for mode in [DUAL, ORDINARY] {
        let followed = probe(fd, &cstr(COMMAND), 0, mode).unwrap();
        let terminal = probe(tree.release.as_raw_fd(), c"my-plugin", NOFOLLOW, mode).unwrap();
        let a = partial(&followed, followed.stx_mask);
        let b = partial(&terminal, terminal.stx_mask);
        eprintln!("Linux native request {mode:#x}, followed {a:?}, named {b:?}");
        if mode == ORDINARY && (a.mount.is_none() || b.mount.is_none()) {
            eprintln!("native ordinary pair unavailable");
            continue;
        }
        assert_eq!(
            (a.device, a.file_type, a.inode, a.mount),
            (b.device, b.file_type, b.inode, b.mount)
        );
        let (kind, id) = a.mount.unwrap();
        if mode == ORDINARY {
            assert_eq!(kind, MountIdKind::Ordinary);
            if pairs.contains(&(kind, id)) {
                continue;
            }
        }
        pairs.push((kind, id));
        let plan = Plan {
            ordinary_files: mode == ORDINARY,
            ..Plan::default()
        };
        for validation in [false, true] {
            let case = tree.case(COMMAND, validation);
            let matched = case.run(plan);
            let expected = matched.success(&case);
            assert_eq!(expected.attachment, Mount { kind, id });
            let mut count = 0;
            for call in &matched.calls {
                if call.native != NativeOperation::Statx {
                    continue;
                }
                let file = matches!(call.operation, Op::WholeStat | Op::TerminalNamedStat);
                assert_eq!(call.mask, Some(if file { mode } else { DUAL }));
                if file {
                    count += 1;
                    let witness = if call.operation == Op::WholeStat {
                        a
                    } else {
                        b
                    };
                    assert_eq!(call.raw, Some((witness.mask, id)));
                    assert_eq!(call.metadata(), expected);
                }
            }
            assert_eq!(count, if validation { 6 } else { 2 });
            let terminal = matched.index(Initial, Original, Op::TerminalNamedStat);
            let mut indices = vec![terminal];
            if validation {
                indices.push(matched.index(Closing, Original, Op::WholeStat));
            }
            for i in indices {
                for edit in [Edit::Id(1 << 40), Edit::Kind, Edit::Id(1)] {
                    let run = matched.changed(&case, plan, i, edit);
                    assert_eq!(run.calls.len(), i + 1);
                    let observed = run.calls[i].metadata();
                    let mixed = edit == Edit::Kind;
                    let (new_kind, new_id) = match edit {
                        Edit::Id(delta) => (kind, id ^ delta),
                        _ => (
                            if kind == MountIdKind::Ordinary {
                                MountIdKind::Unique
                            } else {
                                MountIdKind::Ordinary
                            },
                            id,
                        ),
                    };
                    assert_eq!(
                        observed,
                        Metadata {
                            attachment: Mount {
                                kind: new_kind,
                                id: new_id
                            },
                            ..expected
                        }
                    );
                    check_terminal(&run, expected, observed, mixed);
                }
            }
            if mode == ORDINARY && pairs[0].1 != id {
                let mixed = case.run(Plan {
                    ordinary_at: Some(terminal),
                    ..Plan::default()
                });
                assert_eq!(mixed.calls.len(), terminal + 1);
                assert_eq!(mixed.calls[terminal].mask, Some(ORDINARY));
                assert!(mixed.calls[..terminal]
                    .iter()
                    .filter_map(|r| r.mask)
                    .all(|m| m == DUAL));
                assert_eq!(mixed.calls[terminal].metadata(), expected);
                let first = mixed.calls[0].metadata();
                assert_eq!(
                    first,
                    Metadata {
                        attachment: Mount {
                            kind: pairs[0].0,
                            id: pairs[0].1
                        },
                        ..expected
                    }
                );
                check_terminal(&mixed, first, expected, true);
                eprintln!(
                    "native mixed kinds with unequal numbers refused, validation={validation}"
                );
            }
        }
    }
    if pairs.len() != 2 || pairs[0].1 == pairs[1].1 {
        eprintln!("native unequal mixed-kind pair unavailable {pairs:?}");
    }
    for validation in [false, true] {
        let case = tree.case(COMMAND, validation);
        let plan = Plan::default();
        let good = case.run(plan);
        let selected = good.success(&case);
        for (i, call) in good
            .calls
            .iter()
            .enumerate()
            .filter(|(_, c)| c.native == NativeOperation::Statx)
        {
            let (raw_mask, _) = call.raw.unwrap();
            let m = call.metadata();
            for keep in [1, 0x100, !1, !0x100, !0x5000] {
                let run = good.changed(&case, plan, i, Edit::Mask(keep));
                assert_eq!(run.calls.len(), i + 1);
                let mask = raw_mask & keep;
                let p = PartialStatx {
                    mask,
                    file_type: (mask & 1 != 0).then_some(m.file_type),
                    inode: (mask & 0x100 != 0).then_some(m.inode),
                    device: m.device,
                    mount: match m.attachment {
                        Mount { kind, id } if mask & 0x5000 != 0 => Some((kind, id)),
                        _ => None,
                    },
                };
                let gap = EvidenceGap::Partial(p);
                let observed = NativeSelection::Partial(p);
                if i == 0 {
                    assert_eq!(run.initial, Some(observed));
                }
                if validation {
                    let d = run.refusal(Stop::Evidence(gap), None);
                    assert_eq!(
                        (d.native, d.observed),
                        (Some(NativeOperation::Statx), observed.metadata())
                    );
                } else {
                    let End::Insufficient(
                        phase,
                        component,
                        NativeOperation::Statx,
                        actual,
                        _,
                        seen,
                    ) = run.end
                    else {
                        panic!("{:?}", run.end)
                    };
                    assert_eq!(
                        (phase, actual, seen),
                        (call.request.phase, gap, observed.metadata())
                    );
                    if let Some(name) = component {
                        assert_eq!(&COMMAND.as_bytes()[name.range()], name.as_bytes());
                    }
                }
            }
        }
        for (i, c) in good.calls.iter().enumerate() {
            let whole = c.operation == Op::WholeStat;
            if !(whole
                || c.side == Original
                    && c.position == 0
                    && (c.operation == Op::ForwardHeldStat
                        || c.stage == Initial && c.operation == Op::ForwardNamedStat))
            {
                continue;
            }
            if !whole {
                assert_eq!(
                    c.request.phase,
                    Some(if c.operation == Op::ForwardHeldStat {
                        ForwardHeldStat
                    } else {
                        ForwardNamedStat
                    })
                );
            }
            let run = good.changed(&case, plan, i, Edit::Fail(libc::ENOSYS));
            assert_eq!(run.calls.len(), i + 1 + usize::from(whole));
            if whole {
                let fallback = &run.calls[i + 1];
                assert_eq!(fallback.native, NativeOperation::Fstatat);
                assert_eq!(fallback.request, c.request);
                let object = Metadata {
                    attachment: StatxUnavailable {
                        errno: libc::ENOSYS,
                    },
                    ..selected
                };
                assert_eq!(fallback.metadata(), object);
                let gap = EvidenceGap::StatxUnavailable {
                    errno: libc::ENOSYS,
                };
                if validation {
                    let d = run.refusal(Stop::Evidence(gap), None);
                    assert_eq!(
                        (d.statx_errno, d.observed),
                        (Some(libc::ENOSYS), Some(object))
                    );
                    if c.stage == Closing {
                        assert_eq!(d.expected, Some(selected));
                    }
                } else {
                    assert!(
                        matches!(run.end,End::Insufficient(None,None,NativeOperation::Statx,g,_,Some(m)) if g==gap&&m==object)
                    );
                }
            } else if validation {
                let d = run.refusal(Stop::Native, Some(libc::ENOSYS));
                assert_eq!(d.native, Some(NativeOperation::Statx));
                assert_eq!(position(d), Some(2..8));
                if c.stage == Closing {
                    assert!(!d.scoped.is_empty());
                }
            } else {
                let End::Auxiliary(Aux::Io {
                    phase,
                    component: Some(name),
                    operation: NativeOperation::Statx,
                    errno: libc::ENOSYS,
                    ..
                }) = run.end
                else {
                    panic!()
                };
                assert_eq!(Some(phase), c.request.phase);
                assert_eq!(name.range(), 2..8);
            }
        }
        let force = Plan {
            change: Some((0, Edit::Fail(libc::ENOSYS))),
            ..plan
        };
        let failed = tree.case("./plugin.py/child", validation).run(force);
        assert_eq!(failed.calls.len(), 2);
        assert_eq!(failed.calls[0].request, failed.calls[1].request);
        assert_eq!(
            failed.calls[1].request,
            full_request(tree.tools.as_raw_fd(), c"./plugin.py/child").into()
        );
        assert!(matches!(
            failed.end,
            End::OriginalError(NativeOperation::Fstatat, libc::ENOTDIR)
        ));
        let dir = tree.case("./target", validation);
        let raw = probe(fd, c"./target", 0, DUAL).unwrap();
        for bits in [1, 0x100] {
            let p = partial(&raw, bits);
            let run = dir.run(Plan {
                change: Some((0, Edit::Mask(bits))),
                ..plan
            });
            assert_eq!(run.initial, Some(NativeSelection::Partial(p)));
            assert_eq!(run.calls.len(), 1);
            if bits == 1 {
                assert_eq!(p.file_type, Some(libc::S_IFDIR));
                assert!(matches!(run.end, End::Nonregular));
            } else if validation {
                run.refusal(Stop::Evidence(EvidenceGap::Partial(p)), None);
            } else {
                assert!(
                    matches!(run.end,End::Insufficient(None,None,_,EvidenceGap::Partial(actual),_,_) if actual==p)
                );
            }
        }
        let nonregular = dir.run(force);
        assert!(matches!(nonregular.end, End::Nonregular));
        assert_eq!(nonregular.calls.len(), 2);
        assert_eq!(nonregular.calls[0].request, nonregular.calls[1].request);
        assert_eq!(nonregular.calls[1].metadata().file_type, libc::S_IFDIR);
        assert_eq!(
            nonregular.calls[1].metadata().attachment,
            StatxUnavailable {
                errno: libc::ENOSYS
            }
        );
    }
    let nested = tree.case(NESTED, true);
    let control = nested.run(Plan::default());
    let i = control
        .calls
        .iter()
        .position(|r| {
            r.operation == Op::EntryNamedStat
                && r.request.call == CallRecord::StatAt(c"tools".into(), NOFOLLOW)
        })
        .unwrap();
    let run = control.changed(&nested, Plan::default(), i, Edit::Mask(!0x5000));
    assert_eq!(run.calls.len(), i + 1);
    let End::Refused(d) = run.end else { panic!() };
    assert!(matches!(
        d.reason,
        Stop::Evidence(EvidenceGap::Partial(PartialStatx { mount: None, .. }))
    ));
    assert_eq!(
        (d.stage, d.side, d.operation, d.position),
        (Initial, Recovery, Op::EntryNamedStat, 0)
    );
    assert_eq!(d.entry, Some(run.calls[i].reads - 1));
    assert_eq!(d.name.as_deref(), Some(c"tools"));
    assert_eq!(d.errno, None);
    eprintln!("synthetic Linux controls passed: high/low ID, kinds, partial masks including recovery, auxiliary ENOSYS, whole ENOSYS with real fstatat success and ENOTDIR, nonregular precedence");
}

#[cfg(target_os = "linux")]
fn check_terminal(run: &Sample, expected: Metadata, observed: Metadata, mixed: bool) {
    use EvidenceGap::Incomparable;
    match &run.end {
        End::Insufficient(
            Some(TerminalNamedStat),
            Some(name),
            NativeOperation::Statx,
            Incomparable,
            Some(a),
            Some(b),
        ) if mixed => {
            assert_eq!((*a, *b), (expected, observed));
            assert_eq!(name.range(), 17..26);
        },
        End::Auxiliary(Aux::TerminalDisagreement { component, named }) if !mixed => {
            assert_eq!(component.range(), 17..26);
            assert_eq!(*named, observed);
        },
        End::Refused(_) => {
            let d = run.refusal(
                if mixed {
                    Stop::Evidence(Incomparable)
                } else {
                    Stop::Changed
                },
                None,
            );
            assert_eq!((d.expected, d.observed), (Some(expected), Some(observed)));
        },
        other => panic!("{other:?}"),
    }
}

pub(super) fn scoped_probe(fd: RawFd, name: &CStr) -> Result<Metadata, i32> {
    #[cfg(target_os = "linux")]
    let result = {
        let how = [SEARCH as u64, 0, 0x0c];
        let raw =
            unsafe { libc::syscall(libc::SYS_openat2, fd, name.as_ptr(), how.as_ptr(), 24usize) };
        if raw < 0 {
            return Err(errno());
        }
        unsafe { OwnedFd::from_raw_fd(raw as RawFd) }
    };
    #[cfg(target_os = "macos")]
    let result = open_at(fd, name, SEARCH | libc::O_NOFOLLOW_ANY)?;
    Ok(held(result.as_raw_fd()))
}

fn scoped_controls(tree: &Fixtures) {
    let case = tree.case(COMMAND, true);
    let plan = Plan::default();
    let matched = case.run(plan);
    matched.success(&case);
    let i = matched.index(Initial, Rooted, Op::ForwardSearchOpen);
    let call = &matched.calls[i];
    let fd = case.base.as_raw_fd();
    assert_eq!(call.request.fd, fd);
    assert_eq!(
        call.request.call,
        CallRecord::OpenAt(c"target".into(), SEARCH)
    );
    assert_eq!(call.native, NativeOperation::ScopedOpen);
    assert_eq!((call.position, call.prefix), (0, false));
    let target = held(open_at(fd, c"target", SEARCH).unwrap().as_raw_fd());
    let capability = scoped_probe(fd, c"target");
    match capability {
        Ok(m) => {
            assert_eq!(m, target);
            assert!(call.scoped.is_some());
            assert_eq!(matched.calls[i + 1].request.fd, call.opened());
            assert_eq!(matched.calls[i + 1].operation, Op::ForwardHeldStat);
        },
        Err(e) => {
            assert!(native::unsupported(e));
            assert_eq!(call.result, Some(Observation::Error(e)));
            assert_eq!(matched.calls[i + 1].native, NativeOperation::OpenAt);
            assert_eq!(
                matched.calls[i + 2].request.fd,
                matched.calls[i + 1].opened()
            );
            eprintln!("native scoped success outstanding");
        },
    }
    let denied = matched.changed(&case, plan, i, Edit::Fail(libc::EACCES));
    assert_eq!(denied.calls.len(), i + 1);
    assert_eq!(
        denied.refusal(Stop::Native, Some(libc::EACCES)).native,
        Some(NativeOperation::ScopedOpen)
    );
    #[cfg(target_os = "linux")]
    let unsupported = [libc::ENOSYS, libc::EINVAL, libc::EOPNOTSUPP];
    #[cfg(target_os = "macos")]
    let unsupported = {
        assert_eq!((libc::ENOTSUP, libc::EOPNOTSUPP), (45, 102));
        [libc::ENOSYS, libc::ENOTSUP, libc::EOPNOTSUPP, libc::EINVAL]
    };
    for raw in unsupported {
        let setup = Plan {
            setup: Some((i, raw)),
            ..plan
        };
        let good = case.run(setup);
        good.success(&case);
        assert_eq!(good.calls[..i], matched.calls[..i]);
        assert_eq!(good.calls[i - 1].operation, Op::ForwardNamedStat);
        assert_eq!(good.calls[i - 1].metadata().object(), target.object());
        assert!(good.calls[i].scoped.is_some());
        assert_eq!(good.calls[i].result, Some(Observation::Error(raw)));
        let retry = &good.calls[i + 1];
        assert_eq!(retry.request, call.request);
        assert_eq!(retry.native, NativeOperation::OpenAt);
        assert_eq!(good.calls[i + 2].request.fd, retry.opened());
        assert_eq!(good.calls[i + 2].parent, target);
        assert_eq!(good.calls[i + 2].operation, Op::ForwardHeldStat);
        let End::Confirmed(proof) = &good.end else {
            unreachable!()
        };
        let saved = &proof.scoped[0];
        assert_eq!(
            (
                saved.stage,
                saved.position,
                saved.recovered_prefix,
                saved.errno
            ),
            (Initial, 0, false, Some(raw))
        );
        assert_eq!(saved.name.as_c_str(), c"target");
        assert_eq!(proof.endpoint[0].child, target);
        #[cfg(target_os = "macos")]
        {
            assert_eq!(good.calls[i + 3].request.fd, retry.opened());
            assert_eq!(good.calls[i + 3].native, NativeOperation::Fstatfs);
            assert_eq!(
                Filesystem(good.calls[i + 3].raw.unwrap()),
                target.attachment
            );
        }
        if raw != libc::ENOSYS {
            continue;
        }
        let failed = good.changed(&case, setup, i + 1, Edit::Fail(libc::EACCES));
        let d = failed.refusal(Stop::Native, Some(libc::EACCES));
        assert_eq!(failed.calls.len(), i + 2);
        assert_eq!(d.native, Some(NativeOperation::OpenAt));
        assert_eq!(position(d), Some(2..8));
        assert_eq!(d.scoped, std::slice::from_ref(saved));
        #[cfg(target_os = "linux")]
        let (at, edit) = (i + 2, Edit::Id(1));
        #[cfg(target_os = "macos")]
        let (at, edit) = (i + 3, Edit::Word(1));
        let bad = good.changed(&case, setup, at, edit);
        assert_eq!(bad.calls.len(), at + 1);
        let d = bad.refusal(Stop::Changed, None);
        assert_eq!(d.scoped, std::slice::from_ref(saved));
        assert_eq!(position(d), Some(2..8));
        assert_eq!(d.expected, Some(target));
        assert_eq!(d.observed.unwrap().object(), target.object());
        assert_ne!(d.observed.unwrap().attachment, target.attachment);
        #[cfg(target_os = "macos")]
        {
            let failed = good.changed(&case, setup, at, Edit::Fail(libc::ENOTSUP));
            let d = failed.refusal(Stop::Native, Some(45));
            assert_eq!(failed.calls.len(), at + 1);
            assert_eq!(d.native, Some(NativeOperation::Fstatfs));
            assert_eq!(d.observed, Some(failed.calls[at - 1].metadata()));
            assert_eq!(d.scoped, std::slice::from_ref(saved));
        }
    }
    eprintln!("scoped capability {capability:?}, forced unsupported {unsupported:?} retained through closing, held conflict and ordinary EACCES refused");
}

#[cfg(target_os = "macos")]
fn darwin_controls(tree: &Fixtures) {
    let plan = Plan::default();
    for validation in [false, true] {
        let case = tree.case(COMMAND, validation);
        let control = case.run(plan);
        control.success(&case);
        let mut reached = 0;
        for (i, call) in control.calls.iter().enumerate().filter(|(_, r)| {
            r.native == NativeOperation::Fstatfs
                && if validation {
                    r.operation == Op::RootHeldStat
                } else {
                    matches!(r.operation, Op::BaseHeldStat | Op::ForwardHeldStat)
                        && (r.operation == Op::BaseHeldStat || control_is_target(r, tree))
                }
        }) {
            reached += 1;
            let object = control.calls[i - 1].metadata();
            let expected = call.parent;
            assert_eq!(expected.attachment, Filesystem(call.raw.unwrap()));
            if validation {
                for word in 0..2 {
                    let run = control.changed(&case, plan, i, Edit::Word(word));
                    assert_eq!(run.calls.len(), i + 1);
                    let d = run.refusal(Stop::Changed, None);
                    let mut words = call.raw.unwrap();
                    words[word] ^= 1;
                    assert_eq!(d.expected, Some(expected));
                    assert_eq!(
                        d.observed,
                        Some(Metadata {
                            attachment: Filesystem(words),
                            ..object
                        })
                    );
                }
            }
            for (edit, raw) in [
                (Edit::Missing, None),
                (Edit::BadFd, Some(libc::EBADF)),
                (Edit::Fail(libc::EIO), Some(libc::EIO)),
                (Edit::Fail(libc::ENOTSUP), Some(45)),
            ] {
                let run = control.changed(&case, plan, i, edit);
                assert_eq!(run.calls.len(), i + 1);
                let component = if call.operation == Op::ForwardHeldStat {
                    Some(component(c"target", 2))
                } else {
                    None
                };
                if validation {
                    let d = run.refusal(
                        if raw.is_some() {
                            Stop::Native
                        } else {
                            Stop::Evidence(EvidenceGap::MissingFilesystem)
                        },
                        raw,
                    );
                    assert_eq!(d.native, Some(NativeOperation::Fstatfs));
                    assert_eq!(d.observed, Some(object));
                } else if let Some(errno) = raw {
                    let End::Auxiliary(actual) = run.end else {
                        panic!()
                    };
                    assert_eq!(
                        actual,
                        Aux::Io {
                            phase: call.request.phase.unwrap(),
                            operation: NativeOperation::Fstatfs,
                            component,
                            observed: Some(object),
                            errno
                        }
                    );
                } else {
                    let End::Insufficient(
                        phase,
                        name,
                        NativeOperation::Fstatfs,
                        EvidenceGap::MissingFilesystem,
                        expected,
                        seen,
                    ) = run.end
                    else {
                        panic!()
                    };
                    assert_eq!(
                        (phase, name, seen),
                        (call.request.phase, component, Some(object))
                    );
                    assert_eq!(expected.is_some(), phase == Some(ForwardHeldStat));
                }
            }
        }
        assert_eq!(reached, 2);
        let missing = tree.case("./plugin.py/child", validation).run(plan);
        assert!(matches!(
            missing.end,
            End::OriginalError(NativeOperation::Fstatat, libc::ENOTDIR)
        ));
    }
    eprintln!("Darwin held controls passed: both words, withheld identity, real EBADF, forced EIO and ENOTSUP");
}

#[cfg(target_os = "macos")]
fn control_is_target(call: &Record, tree: &Fixtures) -> bool {
    call.parent
        == held(
            open_at(tree.local.as_raw_fd(), c"target", SEARCH)
                .unwrap()
                .as_raw_fd(),
        )
}

pub(super) fn filesystem_name(fd: RawFd) -> String {
    let mut stat = MaybeUninit::<libc::statfs>::zeroed();
    assert_eq!(unsafe { libc::fstatfs(fd, stat.as_mut_ptr()) }, 0);
    let stat = unsafe { stat.assume_init() };
    #[cfg(target_os = "linux")]
    return format!("magic {:#x}", stat.f_type);
    #[cfg(target_os = "macos")]
    unsafe { CStr::from_ptr(stat.f_fstypename.as_ptr()) }
        .to_str()
        .unwrap()
        .to_owned()
}

pub(super) fn suite(strict: bool) {
    let tree = Fixtures::new();
    let mut completed = 0;
    for path in [COMMAND, SIBLING, NESTED] {
        let case = tree.case(path, true);
        let fd = case.base.as_raw_fd();
        let command = ManifestCommand {
            program: ManifestProgram::RelativePath(path.into()),
            args: vec!["kept".into()],
        };
        let declaration = if case.local {
            Declaration::command(Path::new(LABEL), &command)
        } else {
            Declaration::entrypoint(Path::new(LABEL), path)
        };
        if !minimum_for(case.base, case.root, declaration) {
            assert!(!strict, "missing minimum for {path}");
            continue;
        }
        let filesystem = filesystem_name(fd);
        assert_eq!(filesystem, filesystem_name(case.root.as_raw_fd()));
        #[cfg(target_os = "macos")]
        if strict {
            assert_eq!(filesystem, "apfs");
        }
        let validation = case.run(Plan::default());
        let discovery = tree.case(path, false);
        let found = discovery.run(Plan::default());
        let selected = found.success(&discovery);
        assert_eq!(validation.success(&case), selected);
        for sample in [&found, &validation] {
            #[cfg(target_os = "linux")]
            for call in sample
                .calls
                .iter()
                .filter(|c| c.native == NativeOperation::Statx)
            {
                assert_eq!(call.mask, Some(DUAL));
                let (mask, id) = call.raw.unwrap();
                assert_eq!(mask & 0x101, 0x101);
                assert_ne!(mask & 0x5000, 0);
                assert_eq!(
                    call.metadata().attachment,
                    Mount {
                        kind: if mask & 0x4000 != 0 {
                            MountIdKind::Unique
                        } else {
                            MountIdKind::Ordinary
                        },
                        id
                    }
                );
            }
            #[cfg(target_os = "macos")]
            for (i, call) in sample
                .calls
                .iter()
                .enumerate()
                .filter(|(_, c)| c.native == NativeOperation::Fstat)
            {
                assert_eq!(sample.calls[i + 1].native, NativeOperation::Fstatfs);
                assert_eq!(
                    Filesystem(sample.calls[i + 1].raw.unwrap()),
                    call.parent.attachment
                );
            }
        }
        let End::Confirmed(proof) = &validation.end else {
            unreachable!()
        };
        let optional = proof.scoped.iter().map(|s| s.errno).collect::<Vec<_>>();
        completed += 1;
        eprintln!("{} {filesystem} {path} selected {selected:?}, held {:?}, discovery {} calls, validation {} calls, reads {}, scoped errnos {optional:?}, recovered {}, closing confirmed",std::env::consts::OS,proof.root.attachment,found.calls.len(),validation.calls.len(),validation.calls.last().unwrap().reads,proof.recovered.len());
    }
    if completed != 3 {
        assert!(!strict);
        return;
    }
    let returned = tree.case("./target/../target/release/my-plugin", false);
    let good = returned.run(Plan::default());
    good.success(&returned);
    let at = good.index(Initial, Original, Op::ParentHeldStat);
    #[cfg(target_os = "linux")]
    let (at, change) = (at, Edit::Id(1));
    #[cfg(target_os = "macos")]
    let (at, change) = (at + 1, Edit::Word(0));
    let refusal = good.changed(&returned, Plan::default(), at, change);
    assert_eq!(refusal.calls.len(), at + 1);
    let End::Auxiliary(Aux::RevisitedDirectory {
        phase: ParentHeldStat,
        component,
        expected,
        observed,
    }) = refusal.end
    else {
        panic!()
    };
    assert_eq!(component.range(), 9..11);
    assert_eq!(expected.object(), observed.object());
    assert_ne!(expected.attachment, observed.attachment);
    scoped_controls(&tree);
    #[cfg(target_os = "linux")]
    linux_controls(&tree);
    #[cfg(target_os = "macos")]
    darwin_controls(&tree);
    eprintln!("strict={strict}, completed 3/3");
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

// An independent syscall on the actual fixture decides which assertion is
// reachable. A weak host still exercises both public entry points.
pub(super) fn minimum(base: &File, path: &CStr) -> bool {
    minimum_for(
        base,
        base,
        Declaration::entrypoint(Path::new(LABEL), path.to_str().unwrap()),
    )
}
fn minimum_for(base: &File, root: &File, declaration: Declaration<'_>) -> bool {
    let fd = base.as_raw_fd();
    let name = declaration.spelling();
    let operand = cstr(name);
    let path = operand.as_c_str();
    #[cfg(target_os = "linux")]
    {
        let (phase, expected, gap) = match probe(fd, path, 0, DUAL) {
            Err(libc::ENOSYS) => {
                let selected = witness_stat(fd, Some(path), 0).unwrap();
                (
                    None,
                    NativeSelection::Complete(selected),
                    EvidenceGap::StatxUnavailable {
                        errno: libc::ENOSYS,
                    },
                )
            },
            Ok(raw) => {
                let make = |st: &libc::statx| partial(st, st.stx_mask);
                if raw.stx_mask & 0x101 != 0x101 || mount(&raw).is_none() {
                    (
                        None,
                        NativeSelection::Partial(make(&raw)),
                        EvidenceGap::Partial(make(&raw)),
                    )
                } else {
                    let directory = probe(fd, c"", libc::AT_EMPTY_PATH, DUAL).unwrap();
                    if directory.stx_mask & 0x101 == 0x101 && mount(&directory).is_some() {
                        return true;
                    }
                    (
                        Some(BaseHeldStat),
                        NativeSelection::Complete(witness_stat(fd, Some(path), 0).unwrap()),
                        EvidenceGap::Partial(make(&directory)),
                    )
                }
            },
            Err(e) => panic!("unexpected fixture statx failure {name}: {e}"),
        };
        let found = discover_manifest_path(declaration, base.as_fd()).unwrap();
        let checked = validate_manifest_path(declaration, base.as_fd(), root.as_fd()).unwrap();
        assert_eq!(found.declaration().spelling(), name);
        assert_eq!(checked.declaration.field(), declaration.field());
        assert_eq!(checked.declaration.args(), declaration.args());
        assert_eq!(checked.initial_selection, expected.metadata());
        if let NativeSelection::Partial(p) = expected {
            assert_eq!(checked.initial_partial, Some(p));
        }
        if expected.file_type().is_some_and(|ty| ty != libc::S_IFREG) {
            assert!(
                matches!(found.outcome,Outcome::Nonregular{initial_selection} if initial_selection==expected)
            );
            assert!(matches!(checked.outcome, Verdict::Nonregular));
        } else {
            assert!(
                matches!(found.outcome,Outcome::Insufficient{initial_selection,phase:p,component:None,operation:NativeOperation::Statx,gap:g,..} if initial_selection==expected && phase==p && gap==g)
            );
            let Verdict::Insufficient(d) = checked.outcome else {
                panic!("{checked}")
            };
            assert_eq!(
                (d.stage, d.side, d.operation, d.native),
                (
                    Initial,
                    Original,
                    phase.map_or(Op::WholeStat, Into::into),
                    Some(NativeOperation::Statx)
                )
            );
            assert_eq!((d.reason, d.errno), (Stop::Evidence(gap), None));
            assert_eq!(
                d.statx_errno,
                matches!(gap, EvidenceGap::StatxUnavailable { .. }).then_some(libc::ENOSYS)
            );
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut buf = MaybeUninit::<libc::statfs>::zeroed();
        if unsafe { libc::fstatfs(fd, buf.as_mut_ptr()) } == 0 {
            return true;
        }
        let raw = errno();
        let selected = witness_stat(fd, Some(path), 0).unwrap();
        if selected.file_type != libc::S_IFREG {
            return true;
        }
        let found = discover_manifest_path(declaration, base.as_fd()).unwrap();
        let checked = validate_manifest_path(declaration, base.as_fd(), root.as_fd()).unwrap();
        assert_eq!(checked.initial_selection, Some(selected));
        assert!(
            matches!(found.outcome,Outcome::AuxiliaryError{initial_selection,error:Aux::Io{phase:BaseHeldStat,operation:NativeOperation::Fstatfs,errno,observed:Some(m),component:None}} if initial_selection==selected && errno==raw && m.object()==held(fd).object())
        );
        let Verdict::Insufficient(d) = checked.outcome else {
            panic!("{checked}")
        };
        assert_eq!(
            (d.stage, d.side, d.operation, d.native, d.errno),
            (
                Initial,
                Original,
                Op::BaseHeldStat,
                Some(NativeOperation::Fstatfs),
                Some(raw)
            )
        );
        assert_eq!(d.observed.unwrap().object(), held(fd).object());
    }
    eprintln!("{name} verified measured insufficient native evidence");
    false
}
