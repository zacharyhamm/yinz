//! Public comparisons and fault delivery are kept out of qualifying capture.
use super::super::{
    discover_manifest_path,
    paths::validation::opaque::{self as proof, Report},
    validate_manifest_path, ManifestAbsenceUncertainty as Uncertainty,
    ManifestPathAbsence as Absence, ManifestPathOrigin,
};
use super::*;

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
#[derive(Default)]
struct Script {
    bills: RefCell<Vec<Bill>>,
    calls: RefCell<Vec<(Site, RequestRecord)>>,
    change: Cell<Option<usize>>,
    fault: Cell<Option<i32>>,
    partial: Cell<bool>,
    incomparable: Cell<bool>,
    adoption: Cell<bool>,
    read: Cell<bool>,
}
impl Observations for Script {
    fn payment(&self, s: &Site, cost: usize, paid: bool) {
        self.bills
            .borrow_mut()
            .push((s.stage, s.side, s.operation, s.position, cost, paid));
    }
    fn dispatch(&self, s: &Site, r: Request<'_>) -> NativeResult {
        let mut calls = self.calls.borrow_mut();
        calls.push((s.clone(), r.into()));
        let mut result = native_dispatch(r);
        if self.change.get() == Some(calls.len() - 1) {
            if let Some(errno) = self.fault.get() {
                return Err(errno);
            }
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
    fn adoption_error(&self, _: &Site, _: RawFd) -> Option<i32> {
        self.adoption.get().then_some(libc::EMFILE)
    }
    fn raw_read_error(&self, _: i32) -> Option<i32> {
        self.read.get().then_some(libc::EIO)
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
        proof::run(decl(path), base.as_fd(), root.as_fd(), budget, script)
            .unwrap()
            .unwrap()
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
    symlink("detour/../provider", path.join("via")).unwrap();
    let operand = format!(".//via/{}/loop/../file", team.as_raw_fd());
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
    success(&run(&operand, &team, LIMIT, &Script::default()));
    let calls = script.calls.borrow();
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
        if !mutate || (s.stage == Initial && s.operation != Op::Liveness) {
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
    let bills = script.bills.borrow();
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
        let got = cut.bills.borrow();
        assert_eq!(&got[..i], &bills[..i]);
        assert_eq!(got[i], (stage, side, operation, position, cost, false));
        assert_eq!(got.len(), i + 1);
        census.restored(&before, &[]);
    }
    let exact = run(&operand, &base, total, &Script::default());
    success(&exact);
    assert_eq!(exact.remaining, 0);
    for op in [
        Op::Adopt,
        Op::Read,
        Op::ReadableOpen,
        Op::QualificationOpen,
        Op::ParentSearchOpen,
    ] {
        let fail = Script::default();
        fail.adoption.set(op == Op::Adopt);
        fail.read.set(op == Op::Read);
        fail.change
            .set(calls.iter().position(|(s, _)| s.operation == op));
        fail.fault.set(Some(libc::EACCES));
        let stop = run(&operand, &base, LIMIT, &fail).stop.unwrap();
        assert_eq!(stop.operation, op);
        assert!(stop.errno.is_some());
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
