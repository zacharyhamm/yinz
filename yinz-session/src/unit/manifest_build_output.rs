//! Cross-crate callers only. Each validation runs on a stationary tree.
use std::{
    ffi::CString,
    fs::{self, File},
    io::{self, Read},
    ops::Range,
    os::{
        fd::{AsFd, AsRawFd},
        unix::{
            fs::{symlink, MetadataExt},
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};
use yinz_config::plugin_manifest::{
    discover_manifest_path, parse_manifest, validate_manifest_path, EvidenceGap,
    ManifestAbsenceUncertainty as Uncertainty, ManifestBuildRefusal, ManifestLaunch,
    ManifestPathAbsence as Absence, ManifestPathDeclaration as Declaration, ManifestPathDiagnostic,
    ManifestPathField as Field, ManifestPathOrigin, ManifestPathOutcome as Discovery,
    ManifestPathValidation as Validation, ManifestProgram, ManifestValidationOutcome as Verdict,
    NativeOperation, NativePathMetadata, NativeSelection, ValidationOperation, ValidationReason,
    ValidationSide, ValidationStage,
};

const EXAMPLE: &str = r#"runner "exec"
command "./target/release/my-plugin" "--mode" "stdio"
build "cargo" "build" "--release" "--bin" "my-plugin"
pane
permissions "ReadApplicationState"
name "My plugin"
version "1.0"
"#;

fn check_borrowed(actual: Declaration<'_>, expected: Declaration<'_>) {
    assert_eq!(actual.field(), expected.field());
    assert!(std::ptr::eq(actual.source_path(), expected.source_path()));
    assert!(std::ptr::eq(actual.spelling(), expected.spelling()));
    match (actual.args(), expected.args()) {
        (Some(a), Some(b)) => assert!(std::ptr::eq(a, b)),
        (None, None) => {},
        _ => panic!("changed argv"),
    }
}

fn validate<'a>(base: &'a File, decl: Declaration<'a>) -> Validation<'a, 'a> {
    let value = validate_manifest_path(decl, base.as_fd(), base.as_fd()).unwrap();
    check_borrowed(value.declaration, decl);
    value
}

fn identity(m: NativePathMetadata, expected: &fs::Metadata) {
    assert_eq!(
        (m.device, m.inode, m.file_type),
        (
            expected.dev() as libc::dev_t,
            expected.ino(),
            expected.mode() as libc::mode_t & libc::S_IFMT
        )
    );
}

fn native_miss(base: &File, name: &str, flags: i32) {
    let mut stat = std::mem::MaybeUninit::uninit();
    let name = CString::new(name).unwrap();
    assert_eq!(
        unsafe { libc::fstatat(base.as_raw_fd(), name.as_ptr(), stat.as_mut_ptr(), flags) },
        -1
    );
    assert_eq!(
        io::Error::last_os_error().raw_os_error(),
        Some(libc::ENOENT)
    );
}

fn missing(base: &File, parent: &File, decl: Declaration<'_>, range: Range<usize>) {
    native_miss(base, decl.spelling(), 0);
    native_miss(
        parent,
        &decl.spelling()[range.clone()],
        libc::AT_SYMLINK_NOFOLLOW,
    );
    let v = validate(base, decl);
    let Verdict::BuildOutput {
        original_error,
        proof,
    } = &v.outcome
    else {
        panic!("{v}")
    };
    assert!(v.initial_selection.is_none() && v.build_refusal.is_none());
    assert_eq!(
        (
            original_error.stage,
            original_error.side,
            original_error.operation,
            original_error.errno
        ),
        (
            ValidationStage::Initial,
            ValidationSide::Original,
            ValidationOperation::WholeStat,
            Some(libc::ENOENT)
        )
    );
    identity(proof.root, &base.metadata().unwrap());
    let Some(Absence::Missing(absent)) = &v.absence else {
        panic!("{v}")
    };
    assert_eq!(absent.initial, absent.closing);
    identity(absent.initial.parent, &parent.metadata().unwrap());
    let component = &absent.initial.position.component;
    assert_eq!(component.origin(), ManifestPathOrigin::Declaration);
    assert_eq!(component.range(), range);
    assert_eq!(component.as_bytes(), &decl.spelling().as_bytes()[range]);
    assert_eq!(proof.initial, proof.closing);
    assert_eq!(proof.initial.candidate, absent.initial.candidate);
    assert_eq!(proof.initial.recheck, absent.initial.recheck);
    let strict = decl.existing_only();
    check_borrowed(strict, decl);
    required(base, strict);
}

fn required(base: &File, decl: Declaration<'_>) {
    let v = validate(base, decl);
    assert!(
        matches!(v.outcome,Verdict::OriginalError(ref d) if d.errno==Some(libc::ENOENT)),
        "{v}"
    );
    assert!(v.build_refusal.is_none() && matches!(v.absence, Some(Absence::Missing(_))));
}

fn present(base: &File, decl: Declaration<'_>, path: &Path) {
    let expected = fs::symlink_metadata(path).unwrap();
    assert!(expected.is_file());
    for d in [decl, decl.existing_only()] {
        check_borrowed(d, decl);
        let v = validate(base, d);
        let Verdict::Confirmed(proof) = &v.outcome else {
            panic!("{v}")
        };
        identity(proof.original.named, &expected);
        identity(v.initial_selection.unwrap(), &expected);
        assert!(v.absence.is_none() && v.build_refusal.is_none());
    }
}

// Measure the prerequisites on the stationary public fixture independently
// of the validator. The standalone Cargo fixture always requires full proof.
#[derive(Debug)]
struct Gap {
    operation: ValidationOperation,
    native: NativeOperation,
    reason: ValidationReason,
    errno: Option<i32>,
}

impl Gap {
    fn check(&self, d: &ManifestPathDiagnostic) {
        assert_ne!(
            std::env::var("YINZ_REQUIRE_MANIFEST_PATH_FIXTURES").as_deref(),
            Ok("1"),
            "required capability unavailable: {self:?}"
        );
        assert_eq!(
            (d.stage, d.side, d.position),
            (ValidationStage::Initial, ValidationSide::Original, 0)
        );
        assert_eq!(
            (d.operation, d.native, d.reason, d.errno),
            (self.operation, Some(self.native), self.reason, self.errno)
        );
        let fallback = match self.reason {
            ValidationReason::Evidence(EvidenceGap::StatxUnavailable { errno }) => Some(errno),
            _ => None,
        };
        assert_eq!(d.statx_errno, fallback);
        eprintln!("measured unavailable capability: {d}");
    }
}

#[cfg(target_os = "linux")]
fn attachment_gap(base: &File, selected: Option<&str>) -> Option<Gap> {
    use yinz_config::plugin_manifest::{MountIdKind, PartialStatx};
    let (operation, flags) = if selected.is_some() {
        (ValidationOperation::WholeStat, 0)
    } else {
        (ValidationOperation::BaseHeldStat, libc::AT_EMPTY_PATH)
    };
    let name = CString::new(selected.unwrap_or_default()).unwrap();
    const UNIQUE: u32 = 0x4000;
    let request = libc::STATX_TYPE | libc::STATX_INO | libc::STATX_MNT_ID | UNIQUE;
    // SAFETY: live descriptor, terminated name and writable statx buffer.
    // The raw syscall avoids libc's fallback on older kernels.
    let mut st: libc::statx = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::syscall(
            libc::SYS_statx,
            base.as_raw_fd(),
            name.as_ptr(),
            flags,
            request,
            &mut st,
        )
    };
    let reason = if rc < 0 {
        let errno = io::Error::last_os_error().raw_os_error().unwrap();
        if selected.is_none() {
            assert!(matches!(
                errno,
                libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP | libc::EPERM | libc::EACCES
            ));
            return Some(Gap {
                operation,
                native: NativeOperation::Statx,
                reason: ValidationReason::Native,
                errno: Some(errno),
            });
        }
        assert_eq!(errno, libc::ENOSYS);
        EvidenceGap::StatxUnavailable { errno }
    } else {
        let mask = st.stx_mask;
        let mount = match mask & (libc::STATX_MNT_ID | UNIQUE) {
            0 => None,
            libc::STATX_MNT_ID => Some((MountIdKind::Ordinary, st.stx_mnt_id)),
            _ => Some((MountIdKind::Unique, st.stx_mnt_id)),
        };
        let file_type =
            (mask & libc::STATX_TYPE != 0).then_some(u32::from(st.stx_mode) & libc::S_IFMT);
        let inode = (mask & libc::STATX_INO != 0).then_some(st.stx_ino);
        if file_type.is_some() && inode.is_some() && mount.is_some() {
            return None;
        }
        EvidenceGap::Partial(PartialStatx {
            mask,
            file_type,
            inode,
            mount,
            device: libc::makedev(st.stx_dev_major, st.stx_dev_minor),
        })
    };
    Some(Gap {
        operation,
        native: NativeOperation::Statx,
        reason: ValidationReason::Evidence(reason),
        errno: None,
    })
}

#[cfg(target_os = "macos")]
fn attachment_gap(base: &File, selected: Option<&str>) -> Option<Gap> {
    if selected.is_some() {
        return None;
    }
    let mut st = std::mem::MaybeUninit::uninit();
    // SAFETY: the held directory and output buffer are live.
    (unsafe { libc::fstatfs(base.as_raw_fd(), st.as_mut_ptr()) } < 0).then(|| Gap {
        operation: ValidationOperation::BaseHeldStat,
        native: NativeOperation::Fstatfs,
        reason: ValidationReason::Native,
        errno: io::Error::last_os_error().raw_os_error(),
    })
}

pub(super) fn held_attachment_gap(base: &File) -> Option<String> {
    let gap = attachment_gap(base, None)?;
    Some(match gap.reason {
        ValidationReason::Evidence(reason) => format!("identity unavailable ({reason:?})"),
        ValidationReason::Native => format!(
            "unavailable ({:?}: {})",
            gap.native,
            io::Error::from_raw_os_error(gap.errno.unwrap())
        ),
        _ => panic!("unexpected attachment gap: {gap:?}"),
    })
}

#[cfg(target_os = "linux")]
fn qualification_gap(base: &File, spelling: &str) -> Option<Gap> {
    use std::os::fd::{FromRawFd, OwnedFd};
    let path = CString::new(spelling).unwrap();
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_PATH | libc::O_CLOEXEC) as u64;
    how.resolve = libc::RESOLVE_NO_MAGICLINKS;
    // SAFETY: the original operand and open_how are live through openat2.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            base.as_raw_fd(),
            path.as_ptr(),
            &how,
            size_of_val(&how),
        )
    };
    if fd >= 0 {
        // SAFETY: the successful call returned a fresh descriptor.
        drop(unsafe { OwnedFd::from_raw_fd(fd as _) });
        return None;
    }
    let errno = io::Error::last_os_error().raw_os_error().unwrap();
    assert!(matches!(
        errno,
        libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP | libc::EPERM | libc::EACCES
    ));
    Some(Gap {
        operation: ValidationOperation::QualificationOpen,
        native: NativeOperation::QualificationOpen,
        reason: ValidationReason::Native,
        errno: Some(errno),
    })
}

fn public_absent(base: &File, decl: Declaration<'_>, eligible: bool) {
    let Some(gap) = attachment_gap(base, None) else {
        if eligible {
            return missing(base, base, decl, 2..9);
        }
        return required(base, decl);
    };
    native_miss(base, decl.spelling(), 0);
    stopped_absence(base, decl, &gap, eligible);
    if eligible {
        let strict = decl.existing_only();
        check_borrowed(strict, decl);
        stopped_absence(base, strict, &gap, false);
    }
}

fn stopped_absence(base: &File, decl: Declaration<'_>, gap: &Gap, eligible: bool) {
    let v = validate(base, decl);
    let Verdict::OriginalError(primary) = &v.outcome else {
        panic!("{v}")
    };
    let Discovery::OriginalError {
        operation,
        errno,
        statx_errno,
    } = discover_manifest_path(decl, base.as_fd()).unwrap().outcome
    else {
        panic!("{v}")
    };
    assert_eq!(errno, libc::ENOENT);
    assert_eq!(primary.reason, ValidationReason::Native);
    assert_eq!(
        (primary.stage, primary.side, primary.operation),
        (
            ValidationStage::Initial,
            ValidationSide::Original,
            ValidationOperation::WholeStat
        )
    );
    assert_eq!(
        (primary.native, primary.errno, primary.statx_errno),
        (Some(operation), Some(errno), statx_errno)
    );
    assert!(v.initial_selection.is_none() && v.initial_partial.is_none());
    let Some(Absence::Uncertain(Uncertainty::Stopped(stop))) = &v.absence else {
        panic!("{v}")
    };
    gap.check(stop);
    if eligible {
        assert!(matches!(
            v.build_refusal,
            Some(ManifestBuildRefusal::Insufficient)
        ));
    } else {
        assert!(v.build_refusal.is_none());
    }
}

fn public_selected(base: &File, decl: Declaration<'_>, leaf: &Path, linked: bool) {
    let named = fs::symlink_metadata(leaf).unwrap();
    assert_eq!(named.is_symlink(), linked);
    let gap = attachment_gap(base, Some(decl.spelling())).or_else(|| attachment_gap(base, None));
    #[cfg(target_os = "linux")]
    let gap = gap.or_else(|| {
        if linked {
            qualification_gap(base, decl.spelling())
        } else {
            None
        }
    });
    if !linked && gap.is_none() {
        return present(base, decl, leaf);
    }
    let expected = fs::metadata(leaf).unwrap();
    assert!(expected.is_file());
    for d in [decl, decl.existing_only()] {
        check_borrowed(d, decl);
        let v = validate(base, d);
        assert!(v.absence.is_none() && v.build_refusal.is_none());
        if let Some(gap) = &gap {
            let Verdict::Insufficient(stop) = &v.outcome else {
                panic!("{v}")
            };
            gap.check(stop);
            if let (
                ValidationOperation::WholeStat,
                ValidationReason::Evidence(EvidenceGap::Partial(p)),
            ) = (gap.operation, gap.reason)
            {
                assert_eq!(v.initial_partial, Some(p));
                assert_eq!(v.initial_selection, NativeSelection::Partial(p).metadata());
            } else {
                assert!(v.initial_partial.is_none());
                identity(v.initial_selection.unwrap(), &expected);
            }
            if gap.operation == ValidationOperation::QualificationOpen {
                identity(stop.named.unwrap(), &named);
                assert_eq!(stop.expected, v.initial_selection);
                assert_eq!(stop.original.as_ref().unwrap().component.range(), 2..9);
            }
        } else {
            assert!(matches!(v.outcome, Verdict::Outside { .. }), "{v}");
        }
    }
}

pub(super) fn public_api() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().join("manifest");
    fs::create_dir(&dir).unwrap();
    let base = File::open(&dir).unwrap();
    let label = dir.join("./plugin.kdl");
    let leaf = dir.join("program");
    for launch in [
        "runner \"exec\"\ncommand \"./program\" \"kept\"\n",
        "runner \"python\"\nentrypoint \"./program\"\n",
    ] {
        let plain = parse_manifest(&label, launch).unwrap();
        public_absent(&base, Declaration::pre_build_launch(&label, &plain), false);
        let text = format!("{launch}build \"./builder\" \"arg\"\nagent-provider \"./provider\"\n");
        let manifest = parse_manifest(&label, &text).unwrap();
        let decl = Declaration::pre_build_launch(&label, &manifest);
        let strict = match &manifest.launch {
            ManifestLaunch::Exec(command) => Declaration::command(&label, command),
            ManifestLaunch::Configured { entrypoint, .. } => {
                Declaration::entrypoint(&label, entrypoint)
            },
        };
        check_borrowed(decl, strict);
        assert_eq!(decl.spelling(), "./program");
        public_absent(&base, strict, false);
        public_absent(
            &base,
            Declaration::build(&label, manifest.build.as_ref().unwrap()),
            false,
        );
        public_absent(
            &base,
            Declaration::agent_provider(&label, manifest.agent_provider.as_ref().unwrap()),
            false,
        );
        let discovery = discover_manifest_path(decl, base.as_fd()).unwrap();
        check_borrowed(discovery.declaration(), decl);
        assert!(matches!(
            discovery.outcome,
            Discovery::OriginalError {
                errno: libc::ENOENT,
                ..
            }
        ));
        public_absent(&base, decl, true);
        File::create(&leaf).unwrap();
        public_selected(&base, decl, &leaf, false);
        fs::remove_file(&leaf).unwrap();
        public_absent(&base, decl, true);
        File::create(scratch.path().join("outside")).unwrap();
        symlink("../outside", &leaf).unwrap();
        public_selected(&base, decl, &leaf, true);
        fs::remove_file(&leaf).unwrap();
    }
    let mut m = parse_manifest(
        &label,
        "runner \"exec\"\ncommand \"demo\"\nbuild \"cargo\"\n",
    )
    .unwrap();
    let lookup = Declaration::pre_build_launch(&label, &m);
    assert!(matches!(validate(&base, lookup).outcome, Verdict::Lookup));
    let ManifestLaunch::Exec(cmd) = &mut m.launch else {
        panic!()
    };
    cmd.program = ManifestProgram::RelativePath("/invalid".into());
    let invalid = Declaration::pre_build_launch(&label, &m);
    let err = validate_manifest_path(invalid, base.as_fd(), base.as_fd()).unwrap_err();
    check_borrowed(err.declaration(), invalid);
    eprintln!(
        "both launch forms, four strict fields, discovery, lookup and fresh resolutions passed"
    );
}

// Keep the unreaped leader as the process-group identity through cleanup.
// No pipes need draining while Cargo waits for its compiler and linker.
struct Group(Option<Child>);

fn poll_until<T>(
    deadline: Instant,
    mut probe: impl FnMut() -> io::Result<Option<T>>,
) -> io::Result<T> {
    while Instant::now() < deadline {
        match probe() {
            Ok(Some(value)) => return Ok(value),
            Ok(None) => std::thread::park_timeout(Duration::from_millis(10)),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "native tool deadline",
    ))
}

impl Group {
    fn start(cmd: &mut Command) -> Self {
        Self(Some(cmd.process_group(0).spawn().unwrap()))
    }

    fn terminate(&self) -> io::Result<()> {
        let pid = self.0.as_ref().unwrap().id() as libc::pid_t;
        // SAFETY: only our unreaped child's freshly created group.
        if unsafe { libc::kill(-pid, libc::SIGKILL) } < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error);
            }
        }
        Ok(())
    }

    fn reap(&mut self, deadline: Instant) -> io::Result<ExitStatus> {
        let child = self.0.as_mut().unwrap();
        let status = poll_until(deadline, || child.try_wait())?;
        self.0.take();
        Ok(status)
    }

    fn poll(&mut self, deadline: Instant) -> io::Result<ExitStatus> {
        let pid = self.0.as_ref().unwrap().id() as libc::id_t;
        let success = poll_until(deadline, || {
            // SAFETY: WNOWAIT leaves the status and group identity reserved.
            // Zero the buffer for kernels that leave it untouched on WNOHANG.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
            if unsafe { libc::waitid(libc::P_PID, pid, &mut info, flags) } < 0 {
                return Err(io::Error::last_os_error());
            }
            if info.si_signo == 0 {
                return Ok(None);
            }
            // SAFETY: waitid reported this child's exit.
            Ok(Some(
                info.si_code == libc::CLD_EXITED && unsafe { info.si_status() } == 0,
            ))
        })?;
        if !success {
            self.terminate()?;
        }
        self.reap(deadline)
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if self.0.is_some() {
            let killed = self.terminate();
            let reaped = self.reap(Instant::now() + Duration::from_secs(5));
            if let Err(e) = killed.and(reaped) {
                eprintln!("could not clean up fixture group: {e}");
                assert!(std::thread::panicking());
            }
        }
    }
}

pub(super) fn cleanup() {
    // Both children block on separate open pipes. Make the member a direct
    // child so we can inspect and reap it independently of the host's init.
    let owned = tempfile::tempdir().unwrap();
    let path = owned.path().to_owned();
    let mut group = Group::start(
        Command::new("/bin/cat")
            .current_dir(&path)
            .stdin(Stdio::piped()),
    );
    let leader = group.0.as_mut().unwrap();
    let pid = leader.id() as libc::pid_t;
    let mut member = Command::new("/bin/cat")
        .current_dir(&path)
        .stdin(Stdio::piped())
        .process_group(pid)
        .spawn()
        .unwrap();
    leader.kill().unwrap();
    assert!(member.try_wait().unwrap().is_none());
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = group.poll(deadline);
    let member_status = poll_until(deadline, || member.try_wait());
    if member_status.is_err() {
        // A regression must still clean up our second child before failing.
        member.kill().unwrap();
        poll_until(Instant::now() + Duration::from_secs(5), || {
            member.try_wait()
        })
        .unwrap();
    }
    assert_eq!(status.unwrap().signal(), Some(libc::SIGKILL));
    assert_eq!(member_status.unwrap().signal(), Some(libc::SIGKILL));
    assert_eq!(unsafe { libc::kill(-pid, 0) }, -1);
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    owned.close().unwrap();
    assert!(!path.try_exists().unwrap());
    eprintln!("failed leader and live group member reaped, owned scratch removed");

    for unwind in [false, true] {
        let mut pid = 0;
        let mut path = None;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let owned = tempfile::tempdir().unwrap();
            path = Some(owned.path().to_owned());
            let mut child = Group::start(
                Command::new("/bin/cat")
                    .current_dir(owned.path())
                    .stdin(Stdio::piped()),
            );
            pid = child.0.as_ref().unwrap().id() as libc::pid_t;
            if unwind {
                panic!("forced fixture unwind");
            }
            assert_eq!(
                child.poll(Instant::now()).unwrap_err().kind(),
                io::ErrorKind::TimedOut
            );
        }));
        assert_eq!(result.is_err(), unwind);
        assert!(pid > 0 && !path.unwrap().try_exists().unwrap());
        assert_eq!(unsafe { libc::kill(-pid, 0) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    }
    eprintln!("deadline and unwind groups reaped, owned scratch removed");
}

pub(super) fn cargo_output() {
    let scratch = tempfile::tempdir_in("/tmp").unwrap();
    let owned = scratch.path().canonicalize().unwrap();
    let project = owned.join("my-plugin");
    fs::create_dir_all(project.join("src")).unwrap();
    assert!(!project.starts_with(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()));
    for dir in project.ancestors() {
        for name in ["Cargo.toml", ".cargo/config", ".cargo/config.toml"] {
            let path = dir.join(name);
            assert!(!path.try_exists().unwrap(), "ambient {path:?}");
        }
    }
    fs::write(
        project.join("Cargo.toml"),
        "[package]\nname = \"my-plugin\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(project.join("src/main.rs"), "fn main() {}\n").unwrap();
    let label = project.join("plugin.kdl");
    fs::write(&label, EXAMPLE).unwrap();
    let manifest = parse_manifest(&label, EXAMPLE).unwrap();
    let decl = Declaration::pre_build_launch(&label, &manifest);
    assert_eq!(decl.field(), Field::Command);
    assert_eq!(decl.spelling(), "./target/release/my-plugin");
    assert_eq!(decl.args().unwrap(), ["--mode", "stdio"]);
    let build = manifest.build.as_ref().unwrap();
    assert_eq!(build.program, ManifestProgram::Lookup("cargo".into()));
    assert_eq!(build.args, ["build", "--release", "--bin", "my-plugin"]);
    let home = owned.join("home");
    fs::create_dir(&home).unwrap();
    let cargo = Path::new(env!("CARGO")).canonicalize().unwrap();
    let bin = cargo.parent().unwrap();
    let rustc = bin.join("rustc");
    assert!(rustc.is_file());
    let deadline = Instant::now() + Duration::from_secs(40);
    let run = || {
        let log = owned.join("cargo.log");
        let out = File::create(&log).unwrap();
        let mut cmd = Command::new(&cargo);
        cmd.current_dir(&project)
            .args(&build.args)
            .env_clear()
            .env("HOME", &home)
            .env("CARGO_HOME", &home)
            .env("CARGO_NET_OFFLINE", "true")
            .env(
                "PATH",
                std::env::join_paths([bin, Path::new("/usr/bin"), Path::new("/bin")]).unwrap(),
            )
            .env("RUSTC", &rustc)
            .env("TMPDIR", &owned)
            .stdin(Stdio::null())
            .stdout(out.try_clone().unwrap())
            .stderr(out);
        let status = Group::start(&mut cmd).poll(deadline);
        let mut diagnostics = String::new();
        File::open(&log)
            .unwrap()
            .take(8192)
            .read_to_string(&mut diagnostics)
            .unwrap();
        assert!(
            status.as_ref().is_ok_and(ExitStatus::success),
            "{status:?} {diagnostics}"
        );
    };
    let base = File::open(&project).unwrap();
    let target = project.join("target");
    let release = target.join("release");
    let leaf = release.join("my-plugin");
    assert!(!target.try_exists().unwrap());
    missing(&base, &base, decl, 2..8);
    run();
    present(&base, decl, &leaf);
    fs::remove_file(&leaf).unwrap();
    missing(&base, &File::open(&release).unwrap(), decl, 17..26);
    run();
    present(&base, decl, &leaf);
    fs::rename(&release, owned.join("prior-release")).unwrap();
    missing(&base, &File::open(&target).unwrap(), decl, 9..16);
    run();
    present(&base, decl, &leaf);
    eprintln!("output placement confirmed after target, my-plugin and release gaps, 3 real offline builds via {cargo:?}");
    drop(base);
    scratch.close().unwrap();
}
