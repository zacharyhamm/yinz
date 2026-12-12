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
            process::CommandExt,
        },
    },
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};
use yinz_config::plugin_manifest::{
    discover_manifest_path, parse_manifest, validate_manifest_path, ManifestLaunch,
    ManifestPathAbsence as Absence, ManifestPathDeclaration as Declaration,
    ManifestPathField as Field, ManifestPathOrigin, ManifestPathOutcome as Discovery,
    ManifestPathValidation as Validation, ManifestProgram, ManifestValidationOutcome as Verdict,
    NativePathMetadata, ValidationOperation, ValidationSide, ValidationStage,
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
        required(&base, Declaration::pre_build_launch(&label, &plain));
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
        required(&base, strict);
        required(
            &base,
            Declaration::build(&label, manifest.build.as_ref().unwrap()),
        );
        required(
            &base,
            Declaration::agent_provider(&label, manifest.agent_provider.as_ref().unwrap()),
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
        missing(&base, &base, decl, 2..9);
        File::create(&leaf).unwrap();
        present(&base, decl, &leaf);
        fs::remove_file(&leaf).unwrap();
        missing(&base, &base, decl, 2..9);
        File::create(scratch.path().join("outside")).unwrap();
        symlink("../outside", &leaf).unwrap();
        for d in [decl, decl.existing_only()] {
            assert!(matches!(
                validate(&base, d).outcome,
                Verdict::Outside { .. }
            ));
        }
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

impl Group {
    fn start(cmd: &mut Command) -> Self {
        Self(Some(cmd.process_group(0).spawn().unwrap()))
    }
    fn poll(&mut self, deadline: Instant) -> io::Result<ExitStatus> {
        while Instant::now() < deadline {
            if let Some(status) = self.0.as_mut().unwrap().try_wait()? {
                self.0.take();
                return Ok(status);
            }
            std::thread::park_timeout(Duration::from_millis(10));
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "native tool deadline",
        ))
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if let Some(child) = &self.0 {
            // SAFETY: only our unreaped child's freshly created group.
            unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
            if let Err(e) = self.poll(Instant::now() + Duration::from_secs(5)) {
                eprintln!("could not reap fixture group: {e}");
                assert!(std::thread::panicking());
            }
        }
    }
}

pub(super) fn cleanup() {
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
