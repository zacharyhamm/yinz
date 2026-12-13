//! Public comparisons and fault delivery are kept out of qualifying capture.
use super::super::{
    discover_manifest_path,
    paths::validation::opaque::{self as proof, Report},
    validate_manifest_path, ManifestAbsenceUncertainty as Uncertainty,
    ManifestPathAbsence as Absence, ManifestPathOrigin,
};
use super::*;
use proof::Role;

fn decl(path: &str) -> Declaration<'_> {
    Declaration::entrypoint(Path::new(LABEL), path)
}

pub(super) fn public() {
    assert_eq!(
        std::env::var("YINZ_REQUIRE_MANIFEST_PATH_FIXTURES").as_deref(),
        Ok("1")
    );
    let (dir, base) = fixture();
    let target = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("target");
    assert!(dir
        .path()
        .canonicalize()
        .unwrap()
        .starts_with(target.join("issue-731-fixtures")));
    let root = path_stat(&target);
    let local = held(base.as_raw_fd());
    assert!(matches!(local.attachment, NativeAttachment::Mount { .. }));
    assert_eq!(
        (local.device, local.attachment),
        (root.device, root.attachment)
    );
    let n = base.as_raw_fd();
    symlink("/proc/thread-self/fd", dir.path().join("via")).unwrap();
    File::create(dir.path().join("file")).unwrap();
    fs::create_dir(dir.path().join("folder")).unwrap();
    let path = format!("./via/{n}/file");
    let found = discover_manifest_path(decl(&path), base.as_fd()).unwrap();
    assert!(
        matches!(found.outcome,Outcome::LinkHandoff{role:ManifestPathLinkRole::Intermediate,ref name,..} if name.as_bytes()==b"via")
    );
    let check = |d| validate_manifest_path(d, base.as_fd(), base.as_fd()).unwrap();
    let positive = check(decl(&path));
    assert_eq!(
        positive.initial_selection,
        Some(path_stat(dir.path().join("file")))
    );
    let qualification = |s: &Site| {
        assert_eq!(
            (s.stage, s.side, s.operation, s.errno),
            (Initial, Original, Op::QualificationOpen, Some(libc::ELOOP))
        );
    };
    let Verdict::Insufficient(s) = positive.outcome else {
        panic!("{positive}")
    };
    qualification(&s);
    let folder = format!("./via/{n}/folder");
    assert!(matches!(check(decl(&folder)).outcome, Verdict::Nonregular));
    let missing = format!("./via/{n}/missing");
    let manifest = outputs::manifest(&missing);
    for d in [
        decl(&missing),
        Declaration::pre_build_launch(Path::new(LABEL), &manifest),
    ] {
        let result = check(d);
        let Verdict::OriginalError(ref s) = result.outcome else {
            panic!("{result}")
        };
        assert_eq!((s.operation, s.errno), (Op::WholeStat, Some(libc::ENOENT)));
        let Some(Absence::Uncertain(Uncertainty::Stopped(ref stop))) = result.absence else {
            panic!("{result}")
        };
        qualification(stop);
    }
}

type Bill = (ValidationStage, ValidationSide, Op, usize, usize, bool);
// Owner::drop has no observations argument. Scope its close hook to one
// scripted run, independently of the qualifying roster capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    Bill,
    Dispatch(usize, NativeOperation),
    Acquire(RawFd),
    Adopt(RawFd),
    Transfer(RawFd),
    Read,
    Close(RawFd, bool, bool),
}

thread_local! {
    static TRACE: RefCell<Option<Vec<Event>>> = const { RefCell::new(None) };
}

fn event(e: Event) -> usize {
    TRACE.with_borrow_mut(|trace| {
        let events = trace.as_mut().unwrap();
        events.push(e);
        events.len() - 1
    })
}

pub(super) fn closing(fd: RawFd, stream: bool, before: bool) {
    TRACE.with_borrow_mut(|trace| {
        if let Some(trace) = trace {
            assert_eq!(unsafe { libc::fcntl(fd, libc::F_GETFD) } >= 0, before);
            if !before {
                assert_eq!(errno(), libc::EBADF);
            }
            trace.push(Event::Close(fd, stream, before));
        }
    });
}

#[derive(Default)]
struct Script {
    trace: RefCell<Vec<Event>>,
    bills: RefCell<Vec<Bill>>,
    calls: RefCell<Vec<(Site, RequestRecord)>>,
    change: Cell<Option<usize>>,
    fault: Cell<Option<i32>>,
    partial: Cell<bool>,
    incomparable: Cell<bool>,
    stream_fault: Cell<Option<usize>>,
}
impl Observations for Script {
    fn payment(&self, s: &Site, cost: usize, paid: bool) {
        event(Event::Bill);
        self.bills
            .borrow_mut()
            .push((s.stage, s.side, s.operation, s.position, cost, paid));
    }
    fn dispatch(&self, s: &Site, r: Request<'_>) -> NativeResult {
        let mut calls = self.calls.borrow_mut();
        calls.push((s.clone(), r.into()));
        let index = calls.len() - 1;
        event(Event::Dispatch(index, r.call.operation()));
        let change = self.change.get() == Some(index);
        if change && let Some(errno) = self.fault.get() {
            return Err(errno);
        }
        let mut result = native_dispatch(r);
        if let Ok(Reply::Directory(fd) | Reply::Qualified(fd)) = &result {
            event(Event::Acquire(fd.as_raw_fd()));
        }
        if change {
            if self.partial.get() {
                return Ok(Reply::Partial(super::super::PartialStatx {
                    mask: 0x101,
                    file_type: Some(libc::S_IFREG),
                    device: 3,
                    inode: Some(1),
                    mount: None,
                }));
            }
            if self.incomparable.get() {
                let Ok(Reply::Metadata(m)) = &mut result else {
                    panic!()
                };
                let NativeAttachment::Mount { kind, id } = m.attachment else {
                    panic!()
                };
                m.attachment = NativeAttachment::Mount {
                    kind: if kind == MountIdKind::Unique {
                        MountIdKind::Ordinary
                    } else {
                        MountIdKind::Unique
                    },
                    id,
                };
                return result;
            }
            match &mut result {
                Ok(Reply::Metadata(m)) => m.inode ^= 1,
                Ok(Reply::Link(t)) => std::sync::Arc::make_mut(&mut t.0)[0] ^= 1,
                Ok(Reply::Liveness(_, n)) => *n = 0,
                Err(libc::ENOENT) => return Ok(Reply::Metadata(held(r.fd))),
                _ => panic!("unexpected edit"),
            }
        }
        result
    }
    fn release(&self, fd: RawFd, stream: bool, before: bool) {
        closing(fd, stream, before);
    }
    fn adopted(&self, fd: RawFd, stream: RawFd) {
        assert_eq!(fd, stream);
        event(Event::Transfer(fd));
    }
    fn adoption_error(&self, _: &Site, fd: RawFd) -> Option<i32> {
        (Some(event(Event::Adopt(fd))) == self.stream_fault.get()).then_some(libc::EMFILE)
    }
    fn raw_read_error(&self, _: i32) -> Option<i32> {
        (Some(event(Event::Read)) == self.stream_fault.get()).then_some(libc::EIO)
    }
}

impl Script {
    // Each acquisition index identifies a new generation, even on immediate
    // slot reuse. Only the surviving generations unwind, newest first.
    fn stopped(&self, baseline: &Script, end: usize) {
        let trace = baseline.trace.borrow();
        let prefix = &trace[..end];
        let mut live = Vec::new();
        let mut dispatched = 0;
        for (generation, e) in prefix.iter().enumerate() {
            match *e {
                Event::Dispatch(i, _) => {
                    assert_eq!(i, dispatched);
                    dispatched += 1;
                },
                Event::Acquire(fd) => {
                    assert!(!live.iter().any(|&(_, f, _)| f == fd));
                    live.push((generation, fd, false));
                    assert!(live.len() <= 3);
                },
                Event::Transfer(fd) => {
                    let owner = live.last_mut().unwrap();
                    assert_eq!((owner.1, owner.2), (fd, false));
                    owner.2 = true;
                },
                Event::Close(fd, stream, false) => {
                    assert_eq!(prefix[generation - 1], Event::Close(fd, stream, true));
                    let index = live.iter().position(|&(_, f, _)| f == fd).unwrap();
                    assert_eq!(live.remove(index).2, stream);
                },
                _ => {},
            }
        }
        assert_eq!(*self.calls.borrow(), baseline.calls.borrow()[..dispatched]);
        let actual = self.trace.borrow();
        assert_eq!(&actual[..end], prefix);
        let cleanup: Vec<_> = live
            .into_iter()
            .rev()
            .flat_map(|(_, fd, stream)| {
                [
                    Event::Close(fd, stream, true),
                    Event::Close(fd, stream, false),
                ]
            })
            .collect();
        assert_eq!(&actual[end..], cleanup);
    }
}

pub(super) fn controls() {
    let case = format!("{CASE_PREFIX}linux_opaque_controls");
    if let Some(output) = isolated_child(&case) {
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let (dir, base) = fixture();
    let census = Census::capped();
    let run = |path: &str, root: &File, budget, script: &Script| {
        assert!(TRACE.replace(Some(Vec::new())).is_none());
        let report = proof::run(decl(path), base.as_fd(), root.as_fd(), budget, script)
            .unwrap()
            .unwrap();
        script.trace.replace(TRACE.take().unwrap());
        report
    };
    let script = Script::default();
    assert!(proof::run(decl("/abs"), base.as_fd(), base.as_fd(), LIMIT, &script).is_err());
    let m = parse_manifest(Path::new(LABEL), "runner \"exec\"\ncommand \"lookup\"\n").unwrap();
    let ManifestLaunch::Exec(cmd) = &m.launch else {
        panic!()
    };
    assert!(proof::run(
        Declaration::command(Path::new(LABEL), cmd),
        base.as_fd(),
        base.as_fd(),
        LIMIT,
        &script
    )
    .unwrap()
    .is_none());
    assert!(script.calls.borrow().is_empty());
    let denied = Script::default();
    denied.change.set(Some(0));
    denied.fault.set(Some(libc::EACCES));
    let refusal = run("./x", &base, LIMIT, &denied);
    assert_eq!(refusal.stop.unwrap().errno, Some(libc::EACCES));
    assert_eq!(denied.calls.borrow().len(), 1);
    let incomplete = Script::default();
    incomplete.change.set(Some(0));
    incomplete.partial.set(true);
    let refusal = run("./x", &base, LIMIT, &incomplete);
    assert!(matches!(
        refusal.initial.whole,
        Some(Ok(NativeSelection::Partial(_)))
    ));
    assert!(matches!(
        refusal.stop.unwrap().reason,
        Stop::Evidence(EvidenceGap::Partial(_))
    ));
    fs::create_dir(dir.path().join("detour")).unwrap();
    let fallback = Script::default();
    fallback.change.set(Some(0));
    fallback.fault.set(Some(libc::ENOSYS));
    let refusal = run("./detour", &base, LIMIT, &fallback);
    assert_eq!(refusal.stop.unwrap().statx_errno, Some(libc::ENOSYS));
    assert_eq!(fallback.calls.borrow().len(), 2);
    let path = dir.path();
    fs::create_dir_all(path.join("team/loop")).unwrap();
    File::create(path.join("team/file")).unwrap();
    let team = File::open(path.join("team")).unwrap();
    symlink("/proc/thread-self/fd", path.join("provider")).unwrap();
    symlink("/proc/thread-self/fd", path.join("67890")).unwrap();
    symlink("detour/../provider", path.join("via")).unwrap();
    let operand = format!(".//via/{}/loop/../file", team.as_raw_fd());
    for wrapper in ["wrapper", "12345"] {
        symlink(
            format!("detour/../via/{}", team.as_raw_fd()),
            path.join(wrapper),
        )
        .unwrap();
    }
    let before = census.inventory();
    let first = run(&operand, &base, LIMIT, &script);
    if first.stop.is_some() && !capable(&base, &operand) {
        assert_ne!(
            std::env::var("YINZ_REQUIRE_MANIFEST_PATH_FIXTURES").as_deref(),
            Ok("1")
        );
        return;
    }
    let success = |r: &Report| {
        assert!(r.stop.is_none(), "{:?}", r.stop);
        assert!(r.closing.is_some());
    };
    success(&first);
    // A decimal ordinary link qualifies before the actual fd jump. An
    // ELOOP here on Closing already contradicts that first qualification.
    let decimal = format!("./67890/{}/file", team.as_raw_fd());
    let baseline = Script::default();
    success(&run(&decimal, &base, LIMIT, &baseline));
    let index = baseline
        .calls
        .borrow()
        .iter()
        .position(|(s, _)| s.stage == Closing && s.operation == Op::QualificationOpen)
        .unwrap();
    let changed = Script::default();
    changed.change.set(Some(index));
    changed.fault.set(Some(libc::ELOOP));
    let report = run(&decimal, &base, LIMIT, &changed);
    let stop = report.stop.unwrap();
    assert_eq!(changed.calls.borrow().len(), index + 1);
    assert_eq!(
        (stop.stage, stop.operation),
        (Closing, Op::QualificationOpen)
    );
    assert_eq!(stop.native, Some(NativeOperation::QualificationOpen));
    assert_eq!(
        (stop.reason, stop.errno),
        (Stop::Changed, Some(libc::ELOOP))
    );
    assert_eq!(stop.original.unwrap().component.as_bytes(), b"67890");
    assert_eq!(report.closing.unwrap().role, Role::ManifestParent);
    census.restored(&before, &[]);
    for wrapper in ["wrapper", "12345"] {
        let wrapped = Script::default();
        let report = run(&format!("./{wrapper}/file"), &base, LIMIT, &wrapped);
        assert_eq!(report.initial.whole, first.initial.whole);
        assert!(report.closing.is_none() && report.initial.selected.is_none());
        let stop = report.stop.unwrap();
        assert_eq!(
            (stop.operation, stop.errno),
            (Op::QualificationOpen, Some(libc::ELOOP))
        );
        assert_eq!(
            stop.original.unwrap().component.as_bytes(),
            wrapper.as_bytes()
        );
        assert!(!wrapped
            .calls
            .borrow()
            .iter()
            .any(|(s, _)| s.operation == Op::LinkRead));
        census.restored(&before, &[]);
    }
    success(&run(&operand, &team, LIMIT, &Script::default()));
    let calls = script.calls.borrow();
    let hop = calls
        .iter()
        .position(|(s, _)| s.stage == Initial && s.operation == Op::ParentHeldStat)
        .unwrap();
    let conflict = Script::default();
    conflict.change.set(Some(hop));
    let report = run(&operand, &base, LIMIT, &conflict);
    let stop = report.stop.unwrap();
    assert_eq!(
        (stop.stage, stop.operation, stop.reason),
        (Initial, Op::ParentHeldStat, Stop::Changed)
    );
    assert_eq!(stop.expected, Some(held(base.as_raw_fd())));
    assert_eq!(report.initial.role, Role::Parent);
    assert_eq!(conflict.calls.borrow().len(), hop + 1);
    census.restored(&before, &[]);
    let mut cancelled = false;
    for (i, (s, _)) in calls.iter().enumerate() {
        let mutate = matches!(
            s.operation,
            Op::WholeStat
                | Op::LinkRead
                | Op::ParentHeldStat
                | Op::ForwardNamedStat
                | Op::TerminalNamedStat
                | Op::LinkRecheck
                | Op::Liveness
                | Op::EntryNamedStat
                | Op::RootHeldStat
                | Op::ForwardHeldStat
        );
        // Unrelated siblings (including the wrapper controls) can precede
        // team in readdir order. Only overlapping names constrain recovery.
        if !mutate
            || (s.stage == Initial && s.operation != Op::Liveness)
            || (s.operation == Op::EntryNamedStat && s.named.is_none())
        {
            continue;
        }
        if let Some(p) = &s.original
            && p.component.as_bytes() == b"detour"
            && s.stage == Closing
            && s.operation == Op::ForwardNamedStat
        {
            assert_eq!(p.component.range(), 0..6);
            assert_eq!(p.component.declaration_range(), 3..6);
            assert!(matches!(p.component.origin(), ManifestPathOrigin::Link(_)));
            cancelled = true;
        }
        let edit = Script::default();
        edit.change.set(Some(i));
        let r = run(&operand, &base, LIMIT, &edit);
        let stop = r.stop.expect("changed observation");
        assert_eq!(stop.stage, s.stage, "{i} {s:?}");
        assert_eq!(edit.calls.borrow().len(), i + 1, "{i} {s:?} {stop:?}");
    }
    assert!(cancelled);
    let initial_change = Script::default();
    initial_change.change.set(Some(0));
    let stop = run(&operand, &base, LIMIT, &initial_change).stop.unwrap();
    assert_eq!(
        (stop.operation, stop.reason),
        (Op::TerminalNamedStat, Stop::Changed)
    );
    for (op, errno) in [
        (Op::LinkRecheck, libc::ENOENT),
        (Op::QualificationOpen, libc::ENOSYS),
        (Op::WholeStat, libc::ENOENT),
    ] {
        let edit = Script::default();
        let index = calls
            .iter()
            .position(|(s, _)| s.stage == Closing && s.operation == op)
            .unwrap();
        edit.change.set(Some(index));
        edit.fault.set(Some(errno));
        let report = run(&operand, &base, LIMIT, &edit);
        assert_eq!(report.stop.unwrap().operation, op);
        assert_eq!(edit.calls.borrow().len(), index + 1);
    }
    let kind = Script::default();
    kind.change.set(Some(1));
    kind.incomparable.set(true);
    let stop = run(&operand, &base, LIMIT, &kind).stop.unwrap();
    assert_eq!(stop.reason, Stop::Evidence(EvidenceGap::Incomparable));
    let retry = Script::default();
    retry.change.set(
        calls
            .iter()
            .position(|(s, _)| s.operation == Op::ForwardSearchOpen && s.side == Rooted),
    );
    retry.fault.set(Some(libc::EOPNOTSUPP));
    let retried = run(&operand, &base, LIMIT, &retry);
    success(&retried);
    assert_eq!(retried.scoped[0].errno, Some(libc::EOPNOTSUPP));
    let departure = run(
        &operand.replace("loop/..", "../team"),
        &team,
        LIMIT,
        &Script::default(),
    );
    assert_eq!(departure.outside.unwrap().child, held(team.as_raw_fd()));
    assert!(departure.closing.is_none());
    // Force a second rooted name after the first temporary parent has
    // closed. Exercise the slash restart on this same path in both passes.
    {
        let nested = File::open(path.join("team/loop")).unwrap();
        let deep = format!("./via/{}/missing", nested.as_raw_fd());
        let baseline = Script::default();
        success(&run(&deep, &base, LIMIT, &baseline));
        for stage in [Initial, Closing] {
            for (op, side, role) in [
                (Op::RestartOpen, Original, Role::Cursor),
                (Op::RestartHeldStat, Original, Role::Restart),
                (Op::ForwardNamedStat, Rooted, Role::Cursor),
            ] {
                let index = baseline
                    .calls
                    .borrow()
                    .iter()
                    .position(|(s, _)| {
                        s.stage == stage
                            && s.operation == op
                            && s.side == side
                            && (side != Rooted || (s.recovered_prefix && s.position == 0))
                    })
                    .unwrap();
                let fault = Script::default();
                fault.change.set(Some(index));
                fault.fault.set(Some(libc::EACCES));
                let r = run(&deep, &base, LIMIT, &fault);
                assert_eq!(r.closing.as_ref().unwrap_or(&r.initial).role, role);
                let stop = r.stop.unwrap();
                assert_eq!(
                    (stop.stage, stop.operation, stop.errno),
                    (stage, op, Some(libc::EACCES))
                );
                let end = baseline
                    .trace
                    .borrow()
                    .iter()
                    .position(|e| matches!(e, Event::Dispatch(i,_) if *i == index))
                    .unwrap()
                    + 1;
                fault.stopped(&baseline, end);
                let cost: usize = fault.bills.borrow().iter().map(|b| b.4).sum();
                let cut = Script::default();
                let r = run(&deep, &base, cost - 1, &cut);
                assert_eq!(r.closing.as_ref().unwrap_or(&r.initial).role, role);
                let stop = r.stop.unwrap();
                assert_eq!(
                    (stop.stage, stop.operation, stop.reason),
                    (stage, op, Stop::Exhausted)
                );
                cut.stopped(&baseline, end - 1);
            }
        }
    }
    census.restored(&before, &[]);
    let bills = script.bills.borrow();
    let trace = script.trace.borrow();
    // Require actual slot reuse in the successful trace.
    let mut slots = std::collections::BTreeSet::new();
    assert!(trace
        .iter()
        .filter_map(|e| match e {
            Event::Acquire(fd) => Some(*fd),
            _ => None,
        })
        .any(|fd| !slots.insert(fd)));
    let mut boundaries = trace
        .iter()
        .enumerate()
        .filter_map(|(i, e)| (*e == Event::Bill).then_some(i + 1));
    let mut total = 0;
    for (i, &(stage, side, operation, position, cost, _)) in bills.iter().enumerate() {
        total += cost;
        let cut = Script::default();
        let r = run(&operand, &base, total - 1, &cut);
        let error = r.stop.unwrap();
        assert_eq!(error.reason, Stop::Exhausted);
        assert_eq!(
            (error.stage, error.side, error.operation, error.position),
            (stage, side, operation, position)
        );
        cut.stopped(&script, boundaries.next().unwrap());
        let got = cut.bills.borrow();
        assert_eq!(&got[..i], &bills[..i]);
        assert_eq!(got[i], (stage, side, operation, position, cost, false));
        assert_eq!(got.len(), i + 1);
        census.restored(&before, &[]);
    }
    assert!(boundaries.next().is_none());
    let full = Script::default();
    let exact = run(&operand, &base, total, &full);
    full.stopped(&script, trace.len());
    success(&exact);
    assert_eq!(exact.remaining, 0);
    for (index, event) in trace.iter().enumerate() {
        let fail = Script::default();
        let (op, errno) = match *event {
            Event::Adopt(_) => {
                fail.stream_fault.set(Some(index));
                (Op::Adopt, libc::EMFILE)
            },
            Event::Read => {
                fail.stream_fault.set(Some(index));
                (Op::Read, libc::EIO)
            },
            Event::Dispatch(i, _) => {
                fail.change.set(Some(i));
                fail.fault.set(Some(libc::EACCES));
                (calls[i].0.operation, libc::EACCES)
            },
            _ => continue,
        };
        let r = run(&operand, &base, LIMIT, &fail);
        let stop = r.stop.unwrap();
        assert_eq!((stop.operation, stop.errno), (op, Some(errno)));
        let reached = fail.bills.borrow();
        assert_eq!(*reached, bills[..reached.len()]);
        let &(stage, side, _, position, _, _) = reached.last().unwrap();
        assert_eq!(
            (stop.stage, stop.side, stop.position),
            (stage, side, position)
        );
        if let Event::Dispatch(_, native) = event {
            assert_eq!(stop.native, Some(*native));
        }
        fail.stopped(&script, index + 1);
        census.restored(&before, &[]);
    }
    let miss = operand.replace("file", "missing");
    let missing = Script::default();
    success(&run(&miss, &base, LIMIT, &missing));
    for (i, (s, _)) in missing.calls.borrow().iter().enumerate() {
        if s.operation == Op::TerminalNamedStat {
            let edit = Script::default();
            edit.change.set(Some(i));
            assert_eq!(
                run(&miss, &base, LIMIT, &edit).stop.unwrap().reason,
                Stop::Changed
            );
            assert_eq!(edit.calls.borrow().len(), i + 1);
        }
    }
    assert!(run(
        &operand,
        &File::open(path.join("detour")).unwrap(),
        LIMIT,
        &Script::default()
    )
    .outside
    .is_some());
}

fn capable(base: &File, path: &str) -> bool {
    matches!(
        held(base.as_raw_fd()).attachment,
        NativeAttachment::Mount { .. }
    ) && witness_stat(base.as_raw_fd(), Some(&cstr(path)), 0).is_ok()
        && audit::scoped_probe(base.as_raw_fd(), c"team").is_ok()
}
