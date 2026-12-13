//! Stationary native witnesses and delivered-result controls for pre-build launch paths.
use super::super::{
    validate_manifest_path, ManifestAbsenceUncertainty as Uncertainty,
    ManifestBuildRefusal as Refusal, ManifestNameLimit as Limit, ManifestPathAbsence as Absence,
    ManifestPathOrigin as Origin, ManifestPathValidation as Validation, PluginManifest,
};
use super::*;

pub(super) fn manifest(path: &str) -> PluginManifest {
    let mut m = parse_manifest(
        Path::new(LABEL),
        "runner \"exec\"\ncommand \"./inert\" \"kept\"\nbuild \"inert\"\n",
    )
    .unwrap();
    let ManifestLaunch::Exec(command) = &mut m.launch else {
        panic!()
    };
    command.program = ManifestProgram::RelativePath(path.into());
    m
}

fn validate<'a>(base: &'a File, root: &'a File, m: &'a PluginManifest) -> Validation<'a, 'a> {
    let decl = Declaration::pre_build_launch(Path::new(LABEL), m);
    let census = Census::capped();
    let before = census.inventory();
    let result = validate_manifest_path(decl, base.as_fd(), root.as_fd()).unwrap();
    census.restored(&before, &[]);
    check_declaration(&result, decl);
    result
}

fn check_declaration(result: &Validation<'_, '_>, decl: Declaration<'_>) {
    let actual = result.declaration;
    assert_eq!(actual.field(), Command);
    assert!(std::ptr::eq(actual.source_path(), decl.source_path()));
    assert!(std::ptr::eq(actual.spelling(), decl.spelling()));
    assert!(std::ptr::eq(actual.args().unwrap(), decl.args().unwrap()));
    for view in [
        result.to_string(),
        format!("{result:?}"),
        format!("{result:#?}"),
    ] {
        assert!(
            view.len() <= 5120 && !view.contains("kept") && !view.contains('\n'),
            "{view}"
        );
    }
}

fn primary(result: &Validation<'_, '_>, errno: i32) {
    let d = match &result.outcome {
        Verdict::OriginalError(d) => d,
        Verdict::BuildOutput { original_error, .. } => original_error,
        _ => panic!("{result}"),
    };
    assert_eq!(
        (d.stage, d.side, d.operation, d.reason, d.errno),
        (Initial, Original, Op::WholeStat, Stop::Native, Some(errno))
    );
    assert_eq!(
        d.native,
        Some(if cfg!(target_os = "linux") {
            NativeOperation::Statx
        } else {
            NativeOperation::Fstatat
        })
    );
    assert!(
        d.statx_errno.is_none()
            && result.initial_selection.is_none()
            && result.initial_partial.is_none()
    );
}

pub(super) fn stopped<'a>(result: &'a Validation<'_, '_>) -> &'a Site {
    primary(result, libc::ENOENT);
    assert!(matches!(result.outcome, Verdict::OriginalError(_)));
    let Some(Absence::Uncertain(Uncertainty::Stopped(d))) = &result.absence else {
        panic!("{result}")
    };
    d
}

pub(super) fn output(base: &File, root: &File, path: &str, parent: &File, gap: &str) {
    let m = manifest(path);
    let raw = cstr(path);
    assert_eq!(
        witness_stat(base.as_raw_fd(), Some(&raw), 0),
        Err(libc::ENOENT)
    );
    let fd = parent.as_raw_fd();
    assert_eq!(
        witness_stat(fd, Some(&cstr(gap)), NOFOLLOW),
        Err(libc::ENOENT)
    );
    let limit = unsafe { libc::fpathconf(fd, libc::_PC_NAME_MAX) };
    assert!(limit > 0);
    let result = validate(base, root, &m);
    check_output(&result, base, root, path, fd, gap, limit as usize);
}

pub(super) fn check_output(
    result: &Validation<'_, '_>,
    base: &File,
    root: &File,
    path: &str,
    fd: RawFd,
    gap: &str,
    limit: usize,
) {
    primary(result, libc::ENOENT);
    let Verdict::BuildOutput { proof, .. } = &result.outcome else {
        panic!("{result}")
    };
    assert!(result.build_refusal.is_none());
    let Some(Absence::Missing(absent)) = &result.absence else {
        panic!("{result}")
    };
    assert_eq!(proof.root, held(root.as_raw_fd()));
    assert_eq!(proof.name_max, limit);
    assert_eq!(absent.repeated_whole.errno, libc::ENOENT);
    for (stage, route, rooted) in [
        (Initial, &absent.initial, &proof.initial),
        (Closing, &absent.closing, &proof.closing),
    ] {
        assert_eq!(route.parent, held(fd));
        assert_eq!(route.base, held(base.as_raw_fd()));
        assert_eq!(route.limit, Some(Limit::Bytes(proof.name_max)));
        assert_eq!(route.limit, Some(rooted.limit));
        assert_eq!(route.candidate, rooted.candidate);
        assert_eq!(route.recheck, rooted.recheck);
        assert_eq!(route.candidate.errno, libc::ENOENT);
        assert_eq!(route.candidate, route.recheck);
        let name = &route.position.component;
        assert_eq!(name.origin(), Origin::Declaration);
        assert_eq!(name.as_bytes(), gap.as_bytes());
        assert_eq!(&path.as_bytes()[name.range()], gap.as_bytes());
        assert_eq!(
            route.role,
            if name.range().end == path.len() {
                ManifestPathLinkRole::Terminal
            } else {
                ManifestPathLinkRole::Intermediate
            }
        );
        assert!(proof
            .joins
            .iter()
            .any(|j| j.stage == stage && j.kind == Join::TerminalParent && j.observed == held(fd)));
        if cfg!(target_os = "linux") && route.steps.iter().any(|s| matches!(s, Step::Link { .. })) {
            let q = route.qualification.unwrap();
            assert_eq!(
                (q.native, q.errno),
                (NativeOperation::QualificationOpen, libc::ENOENT)
            );
        }
    }
    assert_eq!(absent.initial, absent.closing);
}

fn native_error(base: &File, path: &str, raw: i32) {
    assert_eq!(
        witness_stat(base.as_raw_fd(), Some(&cstr(path)), 0),
        Err(raw)
    );
    let m = manifest(path);
    let v = validate(base, base, &m);
    primary(&v, raw);
    assert!(
        matches!(v.outcome, Verdict::OriginalError(_))
            && v.absence.is_none()
            && v.build_refusal.is_none()
    );
}

pub(super) fn layouts(_: &Census) {
    let t = Layout::new();
    let base = &t.tools;
    output(base, base, "./target/release/my-plugin", base, "target");
    output(base, &t.repo, "./target/release/my-plugin", base, "target");
    output(&t.nested, &t.repo, "./gap", &t.nested, "gap");
    let team = File::open(t.dir.path().join("repo/team")).unwrap();
    output(&t.nested, &t.repo, "../missing/output", &team, "missing");
    let target = t.dir.path().join("repo/tools/target");
    fs::create_dir(&target).unwrap();
    output(
        base,
        base,
        "./target//./release/my-plugin",
        &File::open(&target).unwrap(),
        "release",
    );
    fs::create_dir(target.join("release")).unwrap();
    output(
        base,
        &t.repo,
        "./target/release/my-plugin",
        &File::open(target.join("release")).unwrap(),
        "my-plugin",
    );
    assert!(matches!(
        validate(base, base, &manifest("./plugin.py")).outcome,
        Verdict::Confirmed(_)
    ));
    assert!(matches!(
        validate(base, base, &manifest("./target")).outcome,
        Verdict::Nonregular
    ));
    native_error(base, "./plugin.py/end", libc::ENOTDIR);
}

fn outside(base: &File, root: &File, path: &str, departure: bool) {
    let m = manifest(path);
    let v = validate(base, root, &m);
    primary(&v, libc::ENOENT);
    assert!(
        matches!(v.outcome, Verdict::OriginalError(_))
            && matches!(v.absence, Some(Absence::Missing(_)))
    );
    let Some(Refusal::Outside {
        root: bound,
        witness,
    }) = v.build_refusal
    else {
        panic!("{v}")
    };
    assert_eq!(bound, held(root.as_raw_fd()));
    assert_eq!(matches!(witness, Outside::Departure { .. }), departure);
}

fn check_detached(
    result: &Validation<'_, '_>,
    stage: ValidationStage,
    side: ValidationSide,
    position: usize,
    directory: Metadata,
) {
    let d = stopped(result);
    assert_eq!((d.stage, d.side, d.position), (stage, side, position));
    assert_eq!(
        (d.operation, d.native, d.reason),
        (Op::Liveness, Some(NativeOperation::Fstat), Stop::Detached)
    );
    assert_eq!(directory.file_type, libc::S_IFDIR);
    assert_eq!(d.expected, Some(directory));
    assert_eq!(d.observed.unwrap().object(), directory.object());
    assert_eq!((d.errno, d.statx_errno), (None, None));
    let Verdict::OriginalError(primary) = &result.outcome else {
        unreachable!()
    };
    assert_eq!(
        d.repeated_whole
            .map(|m| (Some(m.native), m.errno, m.statx_errno)),
        (stage == Closing).then_some((primary.native, libc::ENOENT, None))
    );
    assert!(matches!(result.build_refusal, Some(Refusal::Insufficient)));
}

pub(super) fn parents(_: &Census) {
    let t = Layout::new();
    let shared = File::open(t.dir.path().join("repo/shared")).unwrap();
    output(&t.tools, &t.repo, "../shared/output", &shared, "output");
    output(
        &t.tools,
        &t.tools,
        "../tools/detour/../output",
        &t.tools,
        "output",
    );
    output(&t.tools, &t.repo, "../../repo/shared/gap", &shared, "gap");
    outside(&t.tools, &t.tools, "../shared/output", true);
    outside(&t.tools, &t.tools, "../gap", true);
    outside(&t.tools, &t.unrelated, "./gap", false);
    outside(
        &t.tools,
        &t.tools,
        &format!("../gap/{}", "z".repeat(300)),
        true,
    );
    let m = manifest("./gap//./../output");
    let v = validate(&t.tools, &t.tools, &m);
    primary(&v, libc::ENOENT);
    assert!(matches!(v.build_refusal,Some(Refusal::UnresolvedParent(ref p)) if p.range()==(9..11)));
    let detached = t.dir.path().join("spare");
    let base = File::open(&detached).unwrap();
    fs::remove_dir(detached).unwrap();
    assert_eq!(base.metadata().unwrap().nlink(), 0);
    let m = manifest("./gap");
    let result = validate(&base, &base, &m);
    check_detached(&result, Initial, Original, 0, held(base.as_raw_fd()));
}

pub(super) fn linked(_: &Census) {
    let t = Layout::new();
    let dir = t.dir.path().join("repo/tools");
    let shared = File::open(dir.join("../shared")).unwrap();
    symlink("../shared", dir.join("relative")).unwrap();
    symlink("relative/.", dir.join("outer")).unwrap();
    symlink(
        dir.join("../shared").canonicalize().unwrap(),
        dir.join("absolute"),
    )
    .unwrap();
    symlink("outer/absent", dir.join("dangling")).unwrap();
    symlink("dangling", dir.join("nested")).unwrap();
    symlink("loop", dir.join("loop")).unwrap();
    output(&t.tools, &t.tools, "./plain", &t.tools, "plain");
    for link in ["relative", "outer", "absolute"] {
        let path = format!("./{link}//./missing/end");
        output(&t.tools, &t.repo, &path, &shared, "missing");
        outside(&t.tools, &t.tools, &path, link != "absolute");
    }
    for path in ["./dangling", "./nested/gap"] {
        let m = manifest(path);
        let v = validate(&t.tools, &t.repo, &m);
        primary(&v, libc::ENOENT);
        let Some(Absence::Dangling { proof, .. }) = v.absence else {
            panic!("{v}")
        };
        assert_eq!(proof.initial.position.component.as_bytes(), b"absent");
        assert_eq!(proof.initial, proof.closing);
        assert!(matches!(v.outcome, Verdict::OriginalError(_)));
    }
    native_error(&t.tools, "./loop/gap", libc::ELOOP);
    #[cfg(target_os = "linux")]
    {
        let raw = OsStr::from_bytes(b"raw-\xff");
        fs::create_dir(dir.join(raw)).unwrap();
        symlink(raw, dir.join("raw")).unwrap();
        let leaf = File::open(dir.join(raw)).unwrap();
        output(&t.tools, &t.repo, "./raw/gap", &leaf, "gap");
        let m = manifest("./gap");
        let v = validate(&leaf, &t.repo, &m);
        let Verdict::BuildOutput { proof, .. } = v.outcome else {
            panic!("{v}")
        };
        assert_eq!(
            proof.recovered.last().unwrap().name.as_bytes(),
            raw.as_bytes()
        );
    }
    eprintln!("plain, linked, dangling and outside build outputs restored");
}

pub(super) fn permissions(_: &Census) {
    for (kind, name, mode) in [
        (Kind::Denied, "denied", 0o600),
        (Kind::Search, "search-only", 0o100),
        (Kind::Ancestor, "repo/team", 0o100),
    ] {
        let dir = permission_scratch(kind);
        let base = File::open(dir.path()).unwrap();
        let path = dir.path().join(name);
        let nested = (kind == Kind::Ancestor).then(|| File::open(path.join("nested")).unwrap());
        let mut restricted = dir.restrict(File::open(&path).unwrap(), mode);
        let operand = format!("./{name}/gap");
        if unsafe { libc::geteuid() } == 0 {
            assert_ne!(
                std::env::var("YINZ_REQUIRE_MANIFEST_PATH_FIXTURES").as_deref(),
                Ok("1")
            );
        } else if let Some(nested) = nested {
            assert!(read_denied(
                File::open(&path)
                    .map(Into::into)
                    .map_err(|e| e.raw_os_error().unwrap())
            ));
            let m = manifest("./gap");
            let v = validate(&nested, &base, &m);
            let d = stopped(&v);
            assert_eq!(
                (d.operation, d.errno),
                (Op::ReadableOpen, Some(libc::EACCES))
            );
        } else if kind == Kind::Denied {
            native_error(&base, &operand, libc::EACCES);
        } else {
            output(&base, &base, &operand, &restricted.file, "gap");
        }
        restricted.restore().unwrap();
        output(&base, &base, &operand, &restricted.file, "gap");
        drop((base, restricted));
        dir.close().unwrap();
    }
    let dir = permission_scratch(Kind::Deep);
    let leaf = dir.leaf();
    let mut absolute = dir.path().canonicalize().unwrap();
    for _ in 0..DEPTH {
        absolute.push(OsStr::from_bytes(COMPONENT.to_bytes()));
    }
    absolute.push("gap");
    let bytes = absolute.as_os_str().as_bytes();
    assert_eq!(
        witness_stat(libc::AT_FDCWD, Some(&cstr(bytes)), 0),
        Err(libc::ENAMETOOLONG)
    );
    output(
        &leaf,
        &File::open(dir.path()).unwrap(),
        "./gap",
        &leaf,
        "gap",
    );
    eprintln!(
        "{} absolute bytes refused, relative gap confirmed twice",
        bytes.len()
    );
    drop(leaf);
    dir.close().unwrap();
}

pub(super) fn limits(_: &Census) {
    let (_dir, base) = fixture();
    let n =
        usize::try_from(unsafe { libc::fpathconf(base.as_raw_fd(), libc::_PC_NAME_MAX) }).unwrap();
    assert!(n > 2);
    for unit in ["x", "é"] {
        let name = |len: usize| unit.repeat(len / unit.len()) + &"z".repeat(len % unit.len());
        let exact = name(n);
        let over = name(n + 1);
        output(&base, &base, &format!("./{exact}/end"), &base, &exact);
        native_error(&base, &format!("./{over}/end"), libc::ENAMETOOLONG);
        for tail in ["", "/end"] {
            output(&base, &base, &format!("./gap/{exact}{tail}"), &base, "gap");
            for prefix in ["./gap/", "./gap//./../"] {
                let path = format!("{prefix}{over}{tail}");
                let m = manifest(&path);
                let v = validate(&base, &base, &m);
                primary(&v, libc::ENOENT);
                assert!(matches!(v.outcome, Verdict::OriginalError(_)));
                let Some(Refusal::TooLong {
                    component,
                    bytes,
                    limit,
                }) = v.build_refusal
                else {
                    panic!("{v}")
                };
                assert_eq!((bytes, limit), (n + 1, n));
                assert_eq!(component.as_bytes(), over.as_bytes());
                assert_eq!(component.range(), prefix.len()..prefix.len() + n + 1);
            }
        }
    }
    let max = libc::PATH_MAX as usize;
    let path = |len| format!(".{}gap", "/".repeat(len - 4));
    output(&base, &base, &path(max - 1), &base, "gap");
    native_error(&base, &path(max), libc::ENAMETOOLONG);
    eprintln!("NAME_MAX {n} bytes, PATH_MAX {max}");
}

pub(super) fn diagnostics(_: &Census) {
    let (_dir, base) = fixture();
    let max = super::super::MAX_MANIFEST_DECLARATION_BYTES;
    native_error(
        &base,
        &format!("./{}", "x".repeat(max - 2)),
        libc::ENAMETOOLONG,
    );
    let m = manifest(&format!("./{}", "x".repeat(max - 1)));
    let d = Declaration::pre_build_launch(Path::new(LABEL), &m);
    assert!(matches!(
        validate_manifest_path(d, base.as_fd(), base.as_fd())
            .unwrap_err()
            .reason(),
        Reason::TooLong { .. }
    ));
    let m = manifest(&format!("./gap/{}", "\n".repeat(300)));
    let raw = vec![0xff; 1024];
    let decl = Declaration::pre_build_launch(Path::new(OsStr::from_bytes(&raw)), &m);
    let result = validate_manifest_path(decl, base.as_fd(), base.as_fd()).unwrap();
    check_declaration(&result, decl);
    primary(&result, libc::ENOENT);
    assert!(matches!(
        result.build_refusal,
        Some(Refusal::TooLong { .. })
    ));
}

pub(super) const GAP: &str = "../missing/output";

pub(super) struct Trace<'a> {
    pub(super) result: Validation<'a, 'a>,
    pub(super) events: Vec<Event>,
    peak: usize,
}

pub(super) fn trace<'a>(
    census: &Census,
    t: &'a Layout,
    m: &'a PluginManifest,
    budget: usize,
    script: Script,
) -> Trace<'a> {
    let decl = Declaration::pre_build_launch(Path::new(LABEL), m);
    let flags = || {
        [&t.nested, &t.repo].map(|f| unsafe {
            (
                libc::fcntl(f.as_raw_fd(), libc::F_GETFD),
                libc::fcntl(f.as_raw_fd(), libc::F_GETFL),
            )
        })
    };
    let before = flags();
    let monitor = Monitor::new(census, script);
    let result = validate_with(decl, t.nested.as_fd(), t.repo.as_fd(), budget, &monitor).unwrap();
    monitor.finish();
    assert_eq!(before, flags());
    check_declaration(&result, decl);
    primary(&result, libc::ENOENT);
    assert_eq!(
        monitor.changes.get(),
        usize::from(
            script
                .change
                .is_some_and(|(index, _)| index < monitor.events.borrow().len())
        )
    );
    let events = monitor.events.into_inner();
    assert_eq!(events[0].attempt().request.fd, t.nested.as_raw_fd());
    for e in &events {
        if e.site.operation == Op::RootHeldStat {
            assert_eq!(e.attempt().request.fd, t.repo.as_raw_fd());
        }
    }
    Trace {
        result,
        events,
        peak: monitor.peak.get(),
    }
}

pub(super) fn control(trace: &Trace<'_>) {
    let Verdict::BuildOutput { proof, .. } = &trace.result.outcome else {
        panic!("{}", trace.result)
    };
    assert_eq!(names(&proof.recovered), [c"team", c"nested"]);
    assert_eq!(names(&proof.endpoint), [c"team"]);
    assert_eq!(trace.peak, 3);
    for stage in [Initial, Closing] {
        for side in [Original, Rooted] {
            let hits = trace
                .events
                .iter()
                .filter(|e| {
                    e.matches(stage, side, Op::ForwardNamedStat)
                        && e.site.name.as_deref() == Some(c"missing")
                })
                .collect::<Vec<_>>();
            assert_eq!(hits.len(), 2);
            for e in hits {
                e.attempt().genuine(Observation::Error(libc::ENOENT));
            }
        }
    }
}

fn listed(census: &Census) {
    let t = Layout::new();
    let m = manifest(GAP);
    let script = |first| Script {
        reads: Reads::Listed(first),
        ..Script::default()
    };
    let stationary = trace(census, &t, &m, LIMIT, Script::default());
    control(&stationary);
    let team = t.stat("repo/team");
    let nested = t.stat("repo/team/nested");
    let delivered = object_stat(t.stat("repo/team/plugin.py"));
    let listing = script(c"missing");
    let miss = trace(census, &t, &m, LIMIT, listing);
    let i = miss
        .events
        .iter()
        .position(|e| e.site.operation == Op::EntryNamedStat)
        .unwrap();
    assert_eq!(miss.events[i - 4].site.operation, Op::Read);
    assert_eq!(miss.events[i - 3].site.operation, Op::ScanEntry);
    assert_eq!(miss.events[i - 2].site.operation, Op::CopyEntry);
    assert_eq!(miss.events[i - 1].site.operation, Op::MatchEntry);
    let prefix: usize = miss.events[..i].iter().map(Event::units).sum();
    for positive in [false, true] {
        let script = Script {
            change: positive.then_some((i, Change::Present(delivered))),
            ..listing
        };
        for allowance in [prefix + 1, prefix + 2, LIMIT] {
            let sample = trace(census, &t, &m, allowance, script);
            check_prefix(&sample.events[..i], &miss.events);
            let d = stopped(&sample.result);
            assert_eq!(
                (d.stage, d.side, d.operation, d.entry),
                (Initial, Recovery, Op::EntryNamedStat, Some(0))
            );
            assert_eq!(d.from, Some(team));
            assert_eq!(
                d.recovering,
                Some(ManifestParentRelation {
                    child: nested,
                    parent: team
                })
            );
            assert!(d.named.is_none() && d.expected.is_none() && d.original_held.is_none());
            assert_eq!(d.listed_gap, Some(ManifestPathLinkRole::Intermediate));
            let p = d.original.as_ref().unwrap();
            assert_eq!(
                (p.index, p.component.origin(), p.component.range()),
                (1, Origin::Declaration, 3..10)
            );
            assert_eq!(p.component.as_bytes(), b"missing");
            assert_eq!(d.name.as_deref(), Some(c"missing"));
            assert_eq!(
                d.native,
                Some(if cfg!(target_os = "linux") {
                    NativeOperation::Statx
                } else {
                    NativeOperation::Fstatat
                })
            );
            if allowance == prefix + 1 {
                assert_eq!((d.reason, d.errno), (Stop::Exhausted, None));
                assert_eq!(sample.events.len(), i);
                continue;
            }
            assert_eq!(sample.events.len(), i + 2);
            let attempt = sample.events[i].attempt();
            assert_eq!(attempt.native, Some(Observation::Error(libc::ENOENT)));
            assert_eq!(
                attempt.request.call,
                CallRecord::StatAt(c"missing".to_owned(), NOFOLLOW)
            );
            assert!(sample.events[i + 1].comparison);
            assert!(matches!(
                sample.result.build_refusal,
                Some(Refusal::Contradiction)
            ));
            if positive {
                assert_eq!(attempt.returned, Some(Observation::Metadata(delivered)));
                assert_eq!(
                    (d.reason, d.observed, d.errno),
                    (Stop::Changed, Some(delivered), None)
                );
            } else {
                assert_eq!(attempt.returned, attempt.native);
                assert_eq!(
                    (d.reason, d.errno),
                    (Stop::ListedThenMissing, Some(libc::ENOENT))
                );
                for view in [
                    sample.result.to_string(),
                    format!("{:?}", sample.result),
                    format!("{:#?}", sample.result),
                ] {
                    for marker in [
                        "ListedThenMissing",
                        "EntryNamedStat",
                        "Recovery",
                        "WholeStat",
                    ] {
                        assert!(view.contains(marker), "{view}");
                    }
                }
            }
        }
    }
    let unrelated = script(c"vanished");
    let sample = trace(census, &t, &m, prefix + 1, unrelated);
    assert_eq!(sample.events.len(), i + 1);
    sample.events[i]
        .attempt()
        .genuine(Observation::Error(libc::ENOENT));
    assert_eq!(stopped(&sample.result).operation, Op::Read);
    control(&trace(census, &t, &m, LIMIT, unrelated));
    control(&trace(census, &t, &m, LIMIT, script(c"bin")));
    eprintln!("listed gap P={prefix}, miss and positive P+2, vanished P+1 restored");
}

pub(super) fn recovery(census: &Census) {
    listed(census);
    let t = Layout::new();
    let m = manifest("../bin/../missing/output");
    let script = Script {
        reads: Reads::Team,
        ..Script::default()
    };
    let good = trace(census, &t, &m, LIMIT, script);
    control(&good);
    let i = good
        .events
        .iter()
        .position(|e| {
            e.site.operation == Op::EntryNamedStat && e.site.name.as_deref() == Some(c"bin")
        })
        .unwrap();
    let lost = trace(
        census,
        &t,
        &m,
        LIMIT,
        Script {
            change: Some((i, Change::Fail(libc::ENOENT))),
            ..script
        },
    );
    assert_eq!(stopped(&lost.result).reason, Stop::LostBinding);
    let j = good
        .events
        .iter()
        .position(|e| {
            e.site.operation == Op::EntryNamedStat && e.site.name.as_deref() == Some(c"tools")
        })
        .unwrap();
    let changed = trace(
        census,
        &t,
        &m,
        LIMIT,
        Script {
            change: Some((j, Change::Replace(object_stat(t.stat("repo/team/nested"))))),
            ..script
        },
    );
    assert_eq!(stopped(&changed.result).comparison, Some(Join::EntryParent));
}

pub(super) fn conflicts(census: &Census) {
    listed(census);
    let t = Layout::new();
    let m = manifest(GAP);
    let setup = Script {
        reads: Reads::Team,
        ..Script::default()
    };
    let good = trace(census, &t, &m, LIMIT, setup);
    control(&good);
    let spare = t.stat("spare");
    let mut edits = 0;
    for (i, e) in good.events.iter().enumerate().skip(1) {
        let Some(attempt) = &e.attempt else { continue };
        let change = match attempt.returned {
            Some(Observation::Error(libc::ENOENT)) => Change::Present(object_stat(spare)),
            Some(Observation::Metadata(_)) if e.site.operation != Op::EntryNamedStat => {
                Change::Replace(object_stat(spare))
            },
            Some(Observation::Liveness(..)) => Change::Links(0),
            _ => continue,
        };
        let bad = trace(
            census,
            &t,
            &m,
            LIMIT,
            Script {
                change: Some((i, change)),
                ..setup
            },
        );
        check_prefix(&bad.events[..i], &good.events);
        let d = stopped(&bad.result);
        // Substituting the top of the independent ascent hides the root
        // until the outside witness is checked again.
        if e.matches(Initial, Recovery, Op::ParentHeldStat)
            && e.site.ancestry_witness
            && e.site.position == 1
        {
            assert_eq!(
                (d.stage, d.side, d.operation, d.position),
                (Closing, Recovery, Op::ParentHeldStat, 1)
            );
            assert_eq!(d.expected, Some(spare));
        } else {
            assert_eq!(
                d.stage, e.site.stage,
                "edit {i} {:?} stopped at {d}",
                e.site
            );
        }
        if e.matches(Initial, Rooted, Op::RootHeldStat) {
            assert_eq!(d.operation, Op::Liveness);
        }
        if matches!(change, Change::Links(0)) {
            check_detached(
                &bad.result,
                e.site.stage,
                e.site.side,
                e.site.position,
                e.site.expected.unwrap(),
            );
        } else if e.matches(Initial, Original, Op::ForwardNamedStat)
            && e.site.absence_check == Some(super::super::AbsenceCheck::Candidate)
        {
            // A directory on the first lookup can be a real intermediate.
            // Its subsequent native no-follow open reveals the lost binding.
            assert_eq!(
                (d.reason, d.operation, d.errno),
                (Stop::LostBinding, Op::ForwardSearchOpen, Some(libc::ENOENT))
            );
        } else {
            assert_eq!(d.reason, Stop::Changed, "{d}");
        }
        edits += 1;
    }
    assert!(edits >= 25);
    eprintln!("{edits} independent identity, presence and liveness edits restored");
    links::build_faults();
}

pub(super) fn capabilities(census: &Census) {
    use super::super::paths::{native::name_limit, validation::errno_slot};
    for (value, error, expected) in [
        (-1, 0, Limit::Indeterminate),
        (-1, libc::EIO, Limit::Failed(libc::EIO)),
        (0, 0, Limit::Unusable(0)),
        (255, 0, Limit::Bytes(255)),
    ] {
        let slot = errno_slot();
        unsafe { *slot = libc::ENOENT };
        let limit = name_limit(|| unsafe {
            assert_eq!(*slot, 0);
            *slot = error;
            value
        });
        assert_eq!(limit, expected);
    }

    let t = Layout::new();
    let m = manifest(GAP);
    let setup = Script {
        reads: Reads::Team,
        force_scoped: true,
        ..Script::default()
    };
    let good = trace(census, &t, &m, LIMIT, setup);
    control(&good);
    let Verdict::BuildOutput { proof, .. } = &good.result.outcome else {
        panic!()
    };
    assert_eq!(proof.scoped.len(), 6);
    assert!(proof.scoped.iter().all(|a| a.errno == Some(libc::ENOSYS)));
    let mut limits = 0;
    for (i, e) in good.events.iter().enumerate() {
        let Some(attempt) = &e.attempt else { continue };
        let edit = |change| {
            trace(
                census,
                &t,
                &m,
                LIMIT,
                Script {
                    change: Some((i, change)),
                    ..setup
                },
            )
        };
        match attempt.returned {
            Some(Observation::NameMax(Limit::Bytes(n))) => {
                limits += 1;
                for limit in [
                    Limit::Indeterminate,
                    Limit::Failed(libc::EIO),
                    Limit::Unusable(0),
                    Limit::Bytes(n + 1),
                ] {
                    let sample = edit(Change::Limit(limit));
                    assert!(matches!(sample.result.outcome, Verdict::OriginalError(_)));
                    match sample.result.build_refusal {
                        Some(Refusal::Limit {
                            stage,
                            side,
                            observed,
                        }) => {
                            assert_eq!((stage, side, observed), (e.site.stage, e.site.side, limit))
                        },
                        Some(Refusal::LimitChanged {
                            expected, observed, ..
                        }) => assert_eq!(expected.abs_diff(observed), 1),
                        _ => panic!("{}", sample.result),
                    }
                }
            },
            Some(Observation::Liveness(_, n)) => {
                control(&edit(Change::Links(n + 1)));
                assert_eq!(
                    stopped(&edit(Change::Fail(libc::EIO)).result).native,
                    Some(NativeOperation::Fstat)
                );
            },
            _ => {},
        }
    }
    assert_eq!(limits, 4);
    links::build_faults();
}

pub(super) fn cutoffs(census: &Census) {
    listed(census);
    let t = Layout::new();
    let m = manifest(GAP);
    for force_scoped in [false, true] {
        let setup = Script {
            reads: Reads::Team,
            force_scoped,
            ..Script::default()
        };
        let good = trace(census, &t, &m, LIMIT, setup);
        control(&good);
        let mut prefix = 0;
        for (i, event) in good.events.iter().enumerate() {
            prefix += event.units();
            if i == 0
                || (event.site.operation == Op::EntryNamedStat
                    && event.site.original.is_some()
                    && !event.comparison)
            {
                continue;
            }
            let short = trace(census, &t, &m, prefix - 1, setup);
            assert_eq!(stopped(&short.result).reason, Stop::Exhausted);
            check_prefix(&short.events, &good.events);
            assert_eq!(stopped(&short.result).operation, event.site.operation);
        }
        control(&trace(census, &t, &m, prefix, setup));
        eprintln!("nested output exact fit {prefix}, forced retry {force_scoped} restored");
    }
    for n in [63usize, 64, 65] {
        let blocks = (n + 1).div_ceil(64);
        let run = |budget| {
            let monitor = Monitor::new(
                census,
                Script {
                    reads: Reads::Sized(n),
                    ..Script::default()
                },
            );
            let value = read_fixture(t.repo.as_fd(), budget, &monitor);
            monitor.finish();
            (value, monitor.copies.into_inner())
        };
        for (allow, op) in [
            (3 + blocks, Op::ScanEntry),
            (3 + 2 * blocks, Op::CopyEntry),
            (4 + 2 * blocks, Op::Read),
        ] {
            let (result, copies) = run(allow);
            assert_eq!(result.unwrap_err().operation, op);
            assert_eq!(copies.len(), usize::from(op == Op::Read));
        }
        assert_eq!(run(5 + 2 * blocks).0.unwrap()[0].as_bytes().len(), n);
    }
}

pub(super) fn resources(census: &Census) {
    listed(census);
    let t = Layout::new();
    let m = manifest(GAP);
    let good = trace(census, &t, &m, LIMIT, Script::default());
    control(&good);
    let i = good
        .events
        .iter()
        .position(|e| e.site.operation == Op::Adopt)
        .unwrap();
    for script in [
        Script {
            change: Some((i, Change::Fail(libc::EMFILE))),
            ..Script::default()
        },
        Script {
            reads: Reads::Error,
            ..Script::default()
        },
        Script {
            reads: Reads::End,
            ..Script::default()
        },
        Script {
            reads: Reads::Siblings,
            ..Script::default()
        },
    ] {
        let sample = trace(census, &t, &m, LIMIT, script);
        let d = stopped(&sample.result);
        match script.reads {
            Reads::Error => assert_eq!((d.operation, d.errno), (Op::Read, Some(libc::EIO))),
            Reads::End => assert_eq!(d.reason, Stop::NoMatchingEntry),
            Reads::Siblings => {
                assert_eq!(d.reason, Stop::Exhausted);
                let used: usize = sample.events.iter().map(Event::units).sum();
                assert!(used <= LIMIT && used + 4 > LIMIT);
                eprintln!("sibling-only recovery exhausted after {used} units, restored");
            },
            _ => assert_eq!((d.operation, d.errno), (Op::Adopt, Some(libc::EMFILE))),
        }
    }
}
