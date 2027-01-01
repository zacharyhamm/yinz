use super::{
    file::read_with,
    paths::binding::{Relation, Role},
    tests::documentation_example,
    *,
};
use std::{
    error::Error,
    ffi::CString,
    fs::{self, File, Metadata, Permissions},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{symlink, MetadataExt, PermissionsExt},
        },
    },
    process::Command,
};
use tempfile::tempdir;

const LOOKUP: &str =
    "runner \"exec\"\ncommand \"demo\" \"\" \"two words\"\nbuild \"make\" \"\" \"a b\"\n";
const FILES: &str =
    "runner \"exec\"\ncommand \"./app\"\nbuild \"./make\"\nagent-provider \"provider\"\n";

fn reader_fixture() -> Option<tempfile::TempDir> {
    let t = tempdir().unwrap();
    let base = File::open(t.path()).unwrap();
    let Some(gap) = path_tests::audit::held_attachment_gap(&base) else {
        return Some(t);
    };
    // Binding must fail before even attempting the absent leaf.
    let path = t.path().join("plugin.kdl");
    for pin in [None, Some(t.path())] {
        let message = refused(&path, pin, "initial binding failed");
        assert!(
            message.contains(&format!("manifest parent held {gap}")),
            "{message}"
        );
        if pin.is_some() {
            assert!(
                message.contains(&format!("pinned root held {gap}")),
                "{message}"
            );
        }
    }
    eprintln!("reader fixture lacks directory attachment evidence: {gap}");
    assert_ne!(
        std::env::var("YINZ_REQUIRE_MANIFEST_PATH_FIXTURES").as_deref(),
        Ok("1")
    );
    None
}

fn success(path: &Path, pin: Option<&Path>, text: &str) -> ManifestFile {
    let result = read_manifest(path, pin).unwrap();
    assert_eq!(result.selected.as_os_str(), path.as_os_str());
    assert_eq!(
        result.pinned_root.as_deref().map(Path::as_os_str),
        pin.map(Path::as_os_str)
    );
    let parent = path.parent().unwrap();
    assert_eq!(
        result.manifest_dir.as_os_str(),
        parent.canonicalize().unwrap()
    );
    assert_eq!(
        result.containment_root.as_os_str(),
        pin.unwrap_or(parent).canonicalize().unwrap()
    );
    assert_eq!(result.manifest, parse_manifest(path, text).unwrap());
    result
}

fn diagnostic_body(path: &Path, pin: Option<&Path>, err: &ManifestFileError) -> String {
    assert_eq!(err.selected.as_os_str(), path.as_os_str());
    assert_eq!(
        err.pinned_root.as_deref().map(Path::as_os_str),
        pin.map(Path::as_os_str)
    );
    err.to_string()
        .strip_prefix(&format!("{}: ", Excerpt::path(path)))
        .unwrap_or_else(|| panic!("unexpected source label: {err}"))
        .to_owned()
}

fn refused(path: &Path, pin: Option<&Path>, rule: &str) -> String {
    let err = read_manifest(path, pin).unwrap_err();
    let body = diagnostic_body(path, pin, &err);
    assert!(body.contains(rule), "expected {rule} in {err}");
    body
}

#[test]
fn documented_public_reader_paths() {
    let temp = tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    eprintln!("{} fixture {}", std::env::consts::OS, root.display());
    // Only the explicit compatibility audit needs system volume tools.
    // The three reader checks below always run.
    if std::env::var("YINZ_REQUIRE_MANIFEST_PATH_FIXTURES").as_deref() == Ok("1") {
        #[cfg(target_os = "linux")]
        let volume = Command::new("findmnt")
            .args(["-no", "TARGET,SOURCE,FSTYPE", "-T"])
            .arg(&root)
            .output()
            .unwrap();
        #[cfg(target_os = "macos")]
        let volume = {
            let df = Command::new("df").arg("-P").arg(&root).output().unwrap();
            assert!(df.status.success());
            let listing = String::from_utf8(df.stdout).unwrap();
            let device = listing
                .lines()
                .nth(1)
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap();
            Command::new("diskutil")
                .args(["info", device])
                .output()
                .unwrap()
        };
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            assert!(
                volume.status.success() && !volume.stdout.is_empty(),
                "{volume:?}"
            );
            eprintln!("{}", String::from_utf8_lossy(&volume.stdout));
        }
    }

    let path = root.join("plugin.kdl");
    let text = documentation_example("Exec with build example");
    fs::write(&path, text).unwrap();
    let executable = root.join("./target/release/my-plugin");
    fs::create_dir_all(executable.parent().unwrap()).unwrap();
    fs::copy("/usr/bin/true", &executable).unwrap();
    assert!(executable.is_file());
    assert_ne!(
        executable.metadata().unwrap().permissions().mode() & 0o111,
        0
    );
    let local = success(&path, None, text);
    local.validate_launch().unwrap();
    assert_eq!(
        local.manifest.launch,
        ManifestLaunch::Exec(ManifestCommand {
            program: ManifestProgram::RelativePath("./target/release/my-plugin".into()),
            args: vec!["--mode".into(), "stdio".into()],
        })
    );
    eprintln!("validated existing local ./target/release/my-plugin");

    let repo = root.join("repo");
    let tools = repo.join("tools");
    fs::create_dir_all(&tools).unwrap();
    fs::create_dir(repo.join("shared")).unwrap();
    let path = tools.join("plugin.kdl");
    for (entry, intended) in [
        ("../shared/plugin.py", "shared/plugin.py"),
        ("plugin.py", "tools/plugin.py"),
    ] {
        let file = repo.join(intended);
        fs::write(&file, entry).unwrap();
        let text = format!("runner \"python\"\nentrypoint \"{entry}\"\n");
        fs::write(&path, &text).unwrap();
        let pinned = success(&path, Some(&repo), &text);
        pinned.validate_launch().unwrap();
        assert_eq!(
            pinned.manifest.launch,
            ManifestLaunch::Configured {
                runner: "python".into(),
                entrypoint: entry.into()
            }
        );
        let selected = pinned.manifest_dir.join(entry);
        assert_eq!(selected.canonicalize().unwrap(), file);
        assert_eq!(fs::read_to_string(selected).unwrap(), entry);
        eprintln!("validated pinned repo/tools/plugin.kdl -> {entry}");
    }
}

#[test]
fn complete_examples_and_exact_context() {
    let Some(t) = reader_fixture() else { return };
    let root = t.path();
    let pin = root.join("./");
    let path = root.join("plugin.kdl");
    let configured = documentation_example("Configured runner example");
    fs::write(&path, configured).unwrap();
    fs::write(root.join("provider.json"), "{}").unwrap();
    fs::write(root.join("plugin.py"), "").unwrap();
    success(&path, None, configured);
    success(&path, Some(&pin), configured);

    let tools = root.join("tools");
    fs::create_dir(&tools).unwrap();
    symlink("tools", root.join("alias")).unwrap();
    let path = root.join("alias//./plugin.kdl");
    let exec = documentation_example("Exec with build example");
    fs::write(&path, exec).unwrap();
    success(&path, Some(&pin), exec);
    fs::create_dir_all(tools.join("target/release")).unwrap();
    fs::write(tools.join("target/release/my-plugin"), "").unwrap();
    success(&path, Some(&pin), exec);
    success(&path, None, exec);
    let chosen = tools.join("explicit.kdl");
    fs::write(&chosen, LOOKUP).unwrap();
    success(&chosen, None, LOOKUP);
}

#[test]
fn selection_and_descriptor_rules() {
    let Some(t) = reader_fixture() else { return };
    let root = t.path();
    let path = root.join("plugin.kdl");
    refused(&path, None, "cannot open manifest");
    let native_error = std::io::Error::from_raw_os_error(libc::ENOENT);
    refused(
        &root.join("missing/plugin.kdl"),
        None,
        &native_error.to_string(),
    );
    refused(&root.join("missing/plugin.kdl"), None, "manifest parent");
    refused(&path, Some(&root.join("missing")), "pinned root named");
    let other = tempdir().unwrap();
    refused(&path, Some(other.path()), "fresh parent outside");
    for bad in ["", "a\0b"] {
        refused(&path, Some(Path::new(bad)), "pinned root must");
    }
    refused(Path::new(""), None, "filename");
    refused(Path::new("x\0y"), None, "NUL");
    fs::write(&path, LOOKUP).unwrap();
    for suffix in ["plugin.kdl/", "plugin.kdl/.", "plugin.kdl/.."] {
        refused(&root.join(suffix), None, "trailing slash");
    }
    let link = root.join("link");
    symlink("plugin.kdl", &link).unwrap();
    for pin in [None, Some(root)] {
        refused(&link, pin, "without following symlinks");
    }
    refused(root, None, "regular file");
    let fifo = root.join("fifo");
    let name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: live NUL-terminated name in the owned fixture.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    refused(&fifo, None, "regular file");
}

#[test]
fn byte_limit_and_original_parser_diagnostics() {
    let Some(t) = reader_fixture() else { return };
    let path = t.path().join("plugin.kdl");
    let mut text = format!("{LOOKUP}{}", " ".repeat(65536 - LOOKUP.len()));
    fs::write(&path, &text).unwrap();
    success(&path, None, &text);
    text.push(' ');
    fs::write(&path, text).unwrap();
    refused(&path, None, "65536 bytes");
    fs::write(&path, [0xff]).unwrap();
    refused(&path, None, "UTF-8");
    for source in ["runner \"exec\" /-", "runner \"exec\"\ncommand 123"] {
        fs::write(&path, source).unwrap();
        let expected = parse_manifest(&path, source).unwrap_err();
        let err = read_manifest(&path, None).unwrap_err();
        assert_eq!(err.selected.as_os_str(), path.as_os_str());
        assert!(err.pinned_root.is_none());
        assert_eq!(err.to_string(), expected.to_string());
        assert!(err.source().is_none());
        assert_eq!(err.text_error(), Some(&expected));
    }
}

#[test]
fn all_declarations_precede_completion() {
    let Some(t) = reader_fixture() else { return };
    let root = t.path();
    let path = root.join("plugin.kdl");
    fs::write(&path, FILES).unwrap();
    let mut calls = 0;
    for (declaration, file) in [
        ("build ./make", "make"),
        ("agent-provider provider", "provider"),
    ] {
        let err = read_with(&path, None, || calls += 1).unwrap_err();
        assert_eq!(err.is_build_program(), file == "make");
        let message = diagnostic_body(&path, None, &err);
        assert_eq!(
            message,
            format!("{declaration}: expected an existing regular file")
        );
        assert_eq!(calls, 0);
        fs::write(root.join(file), "").unwrap();
    }
    fs::write(root.join("app"), "").unwrap();
    read_with(&path, None, || calls += 1).unwrap();
    assert_eq!(calls, 1);
    fs::remove_file(root.join("provider")).unwrap();
    fs::create_dir(root.join("provider")).unwrap();
    refused(&path, None, "not a regular file");
}

fn build_source(program: &str) -> String {
    format!("runner \"exec\"\ncommand \"{program}\" \"\" \"a b\"\nbuild \"make\"")
}

fn check_refusal(path: &Path, pin: Option<&Path>, program: &str, rule: &str) {
    fs::write(path, build_source(program)).unwrap();
    let body = refused(path, pin, rule);
    assert!(
        body.starts_with(&format!("command {program}: ")) && !body.contains("a b"),
        "{body}"
    );
}

#[test]
fn missing_launch_and_non_link_paths() {
    let Some(t) = reader_fixture() else { return };
    let root = t.path();
    // The label deliberately contains the argument that check_refusal
    // must reject in the diagnostic body.
    let tools = root.join("command a b");
    fs::create_dir_all(tools.join("nested")).unwrap();
    let path = tools.join("plugin.kdl");
    let pin = Some(root);
    for launch in [
        "runner \"exec\"\ncommand \"./absent\"",
        "runner \"python\"\nentrypoint \"absent\"",
    ] {
        fs::write(&path, launch).unwrap();
        refused(&path, pin, "existing regular file");
        let generated = format!("{launch}\nbuild \"make\"");
        fs::write(&path, &generated).unwrap();
        success(&path, pin, &generated);
        let (_, inspection) = inspect_manifest(&path, pin, None, true, |_, _| {}).unwrap();
        assert!(inspection.pending);
    }
    fs::write(root.join("shared"), "").unwrap();
    fs::write(tools.join("target"), "").unwrap();
    let shared = build_source("../shared");
    fs::write(&path, &shared).unwrap();
    success(&path, pin, &shared);
    refused(&path, None, "outside the containment root");
    check_refusal(&path, pin, "./nested", "not a regular file");
    check_refusal(
        &path,
        pin,
        "missing/../output",
        "cannot use .. through a missing directory",
    );
    check_refusal(&path, pin, "target/output", "Not a directory");
}

#[test]
fn manifest_symlinks_and_missing_build_outputs() {
    let Some(t) = reader_fixture() else { return };
    let root = t.path();
    let tools = root.join("tools");
    fs::create_dir_all(tools.join("nested/subdir")).unwrap();
    let path = tools.join("plugin.kdl");
    let pin = Some(root);
    fs::write(root.join("shared"), "").unwrap();
    fs::write(tools.join("target"), "").unwrap();
    symlink("nested/subdir", tools.join("link")).unwrap();
    symlink("missing", tools.join("dangling")).unwrap();
    symlink("../shared", tools.join("ordinary")).unwrap();
    let outside = tempdir().unwrap();
    fs::write(outside.path().join("external"), "").unwrap();
    symlink(outside.path(), tools.join("out")).unwrap();
    symlink(root.join("shared"), outside.path().join("back")).unwrap();
    for program in ["./ordinary", "out/back", "link/../target/output"] {
        let text = build_source(program);
        fs::write(&path, &text).unwrap();
        success(&path, pin, &text);
    }
    for program in ["./dangling", "dangling/output"] {
        check_refusal(&path, pin, program, "dangling symlink");
    }
    check_refusal(
        &path,
        pin,
        "out/missing/app",
        "outside the containment root",
    );
    check_refusal(
        &path,
        None,
        "../missing/app",
        "outside the containment root",
    );
    check_refusal(&path, pin, "out/external", "outside the containment root");
}

#[test]
fn declaration_refusals_name_only_the_field_path_and_reason() {
    let Some(t) = reader_fixture() else { return };
    let tools = t.path().join("tools");
    fs::create_dir_all(tools.join("dir")).unwrap();
    fs::write(t.path().join("shared"), "").unwrap();
    let path = tools.join("plugin.kdl");
    let reason = std::io::Error::from_raw_os_error(libc::ENOTDIR).to_string();
    for (program, reason) in [
        ("./dir", "not a regular file"),
        ("../shared", "outside the containment root"),
        ("./plugin.kdl/app", reason.as_str()),
    ] {
        fs::write(&path, build_source(program)).unwrap();
        assert_eq!(
            refused(&path, None, reason),
            format!("command {program}: {reason}")
        );
    }
}

#[test]
fn declaration_byte_limit_is_independent_of_selector() {
    let Some(t) = reader_fixture() else { return };
    let root = t.path();
    let path = root.join("plugin.kdl");
    let padded = root.join("./".repeat(64)).join("plugin.kdl");
    fs::create_dir(root.join("dir")).unwrap();
    fs::write(root.join("dir/meta"), "data").unwrap();
    let prefix = "./".repeat((libc::PATH_MAX as usize - 12) / 2);
    let provider = format!("{prefix}dir/meta");
    let source = format!(
        "{}\nagent-provider \"{provider}\"",
        build_source(&format!("{prefix}dir/app"))
    );
    fs::write(&path, source).unwrap();
    for selected in [&path, &padded] {
        let (file, inspection) = inspect_manifest(selected, None, None, true, |_, _| {}).unwrap();
        assert!(inspection.pending);
        assert_eq!(
            inspection.provider.unwrap(),
            (provider.clone(), b"data".to_vec())
        );
        assert!(file.validate_launch().is_err());
    }
    fs::write(root.join("dir/app"), "").unwrap();
    read_manifest(&padded, None)
        .unwrap()
        .validate_launch()
        .unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn declaration_symlink_limit_is_independent_of_selector() {
    let Some(t) = reader_fixture() else { return };
    let root = t.path();
    let demo = root.join("demo");
    fs::create_dir(&demo).unwrap();
    symlink("demo", root.join("current")).unwrap();
    fs::create_dir(demo.join("dir")).unwrap();
    fs::write(demo.join("dir/app"), "").unwrap();
    symlink("dir", demo.join("p1")).unwrap();
    for i in 2..=41 {
        symlink(format!("p{}", i - 1), demo.join(format!("p{i}"))).unwrap();
    }
    let path = demo.join("plugin.kdl");
    let alias = root.join("current/plugin.kdl");
    for selected in [&path, &alias] {
        fs::write(&path, build_source("p40/app")).unwrap();
        read_manifest(selected, None)
            .unwrap()
            .validate_launch()
            .unwrap();
        fs::write(&path, build_source("p40/missing/app")).unwrap();
        assert!(
            inspect_manifest(selected, None, None, true, |_, _| {})
                .unwrap()
                .1
                .pending
        );
        check_refusal(
            selected,
            None,
            "p41/app",
            &std::io::Error::from_raw_os_error(libc::ELOOP).to_string(),
        );
    }
    fs::remove_file(demo.join("p1")).unwrap();
    symlink("..", demo.join("p1")).unwrap();
    fs::write(root.join("plugin.kdl"), "").unwrap();
    for program in ["p40/plugin.kdl", "p40/missing/app"] {
        check_refusal(&alias, None, program, "outside the containment root");
    }
}

#[test]
fn native_byte_limits() {
    let Some(t) = reader_fixture() else { return };
    let path = t.path().join("plugin.kdl");
    let parent = File::open(t.path()).unwrap();
    // SAFETY: the directory stays open throughout the query.
    let limit = unsafe { libc::fpathconf(parent.as_raw_fd(), libc::_PC_NAME_MAX) };
    assert!(limit > 0);
    let limit = limit as usize;
    let exact = "é".repeat(limit / 2) + &"x".repeat(limit % 2);
    let source =
        |suffix: &str| format!("runner \"exec\"\ncommand \"missing/{suffix}\"\nbuild \"make\"");
    let text = source(&exact);
    fs::write(&path, &text).unwrap();
    success(&path, None, &text);
    fs::write(&path, source(&(exact + "x"))).unwrap();
    refused(&path, None, &format!("bytes, limit {limit}"));
    fs::write(&path, source(&("x/".repeat(libc::PATH_MAX as usize) + "z"))).unwrap();
    refused(
        &path,
        None,
        &std::io::Error::from_raw_os_error(libc::ENAMETOOLONG).to_string(),
    );
}

type Identity = (libc::dev_t, u64);

fn identity(m: Metadata) -> Identity {
    (m.dev() as libc::dev_t, m.ino())
}

struct Witness {
    file: File,
    id: Identity,
    path: PathBuf,
}

impl Witness {
    fn new(path: &Path) -> Self {
        let file = File::open(path).unwrap();
        Self {
            id: identity(file.metadata().unwrap()),
            path: path.canonicalize().unwrap(),
            file,
        }
    }

    fn check(&self, role: &Role, held_path: &Path, fresh: &Self) {
        let observed = |s: NativeSelection| {
            let m = s.metadata().unwrap();
            (m.device, m.inode)
        };
        assert_eq!(identity(self.file.metadata().unwrap()), self.id);
        assert_eq!(observed(role.named.unwrap()), fresh.id);
        for (dir, id, path) in [
            (&role.held, self.id, held_path),
            (&role.fresh, fresh.id, fresh.path.as_path()),
        ] {
            let dir = dir.as_ref().unwrap();
            assert_eq!(observed(dir.identity.unwrap()), id);
            assert_eq!(dir.spelling.as_ref().unwrap().as_os_str(), path.as_os_str());
        }
    }
}

fn write_files(dir: &Path) {
    fs::write(dir.join("plugin.kdl"), FILES).unwrap();
    for name in ["app", "make", "provider"] {
        fs::write(dir.join(name), "").unwrap();
    }
}

#[test]
fn completion_distinguishes_identity_spelling_and_containment() {
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Change {
        ReplaceParent,
        ReplacePin,
        RenameParent,
        LeavePin,
        MoveRepo,
    }
    use Change::*;
    for change in [ReplaceParent, ReplacePin, RenameParent, LeavePin, MoveRepo] {
        let Some(t) = reader_fixture() else { return };
        let root = t.path().join("repo");
        let tools = root.join("tools");
        fs::create_dir_all(&tools).unwrap();
        write_files(&tools);
        let path = tools.join("plugin.kdl");
        let parent = Witness::new(&tools);
        let pin = Witness::new(&root);
        let moved = if matches!(change, ReplaceParent | RenameParent) {
            root.join("moved")
        } else {
            t.path().join("moved")
        };
        success(&path, Some(&root), FILES);
        let error = read_with(&path, Some(&root), || match change {
            ReplaceParent => {
                fs::rename(&tools, &moved).unwrap();
                fs::create_dir(&tools).unwrap();
                write_files(&tools);
            },
            ReplacePin => {
                fs::rename(&root, &moved).unwrap();
                fs::create_dir(&root).unwrap();
                fs::rename(moved.join("tools"), &tools).unwrap();
            },
            RenameParent | LeavePin | MoveRepo => {
                let old = if change == MoveRepo { &root } else { &tools };
                fs::rename(old, &moved).unwrap();
                symlink(&moved, old).unwrap();
            },
        })
        .unwrap_err();
        let body = diagnostic_body(&path, Some(&root), &error);
        let message = body
            .strip_prefix(&format!("pinned root {}: ", Excerpt::path(&root)))
            .unwrap_or_else(|| panic!("{body}"));
        assert!(
            message.starts_with("completion binding failed:"),
            "{message}"
        );
        let (first, last) = error.passes();
        let new_pin = Witness::new(&root);
        let new_parent = Witness::new(&tools);
        parent.check(&first.parent, &parent.path, &parent);
        pin.check(first.pin.as_ref().unwrap(), &pin.path, &pin);
        let moved = moved.canonicalize().unwrap();
        let held_parent = if change == ReplaceParent {
            &moved
        } else {
            &new_parent.path
        };
        let held_pin = if change == ReplacePin {
            &moved
        } else {
            &new_pin.path
        };
        parent.check(&last.parent, held_parent, &new_parent);
        pin.check(last.pin.as_ref().unwrap(), held_pin, &new_pin);
        assert_eq!(new_parent.id != parent.id, change == ReplaceParent);
        assert_eq!(new_pin.id != pin.id, change == ReplacePin);
        assert_eq!(
            new_parent.path != parent.path,
            matches!(change, RenameParent | LeavePin | MoveRepo)
        );
        assert_eq!(new_pin.path != pin.path, change == MoveRepo);
        assert_eq!(first.held_relation, Some(Relation::Descendant));
        assert_eq!(first.fresh_relation, first.held_relation);
        assert_eq!(
            last.fresh_relation,
            Some(if change == LeavePin {
                Relation::Outside
            } else {
                Relation::Descendant
            })
        );
        assert_eq!(
            last.held_relation,
            Some(if matches!(change, LeavePin | ReplacePin) {
                Relation::Outside
            } else {
                Relation::Descendant
            })
        );
        for (diagnostic, expected) in [
            (
                "manifest parent fresh identity changed",
                change == ReplaceParent,
            ),
            ("pinned root fresh identity changed", change == ReplacePin),
            (
                "manifest parent fresh physical spelling changed",
                new_parent.path != parent.path,
            ),
            (
                "pinned root fresh physical spelling changed",
                change == MoveRepo,
            ),
            ("fresh parent outside", change == LeavePin),
        ] {
            assert_eq!(
                message.contains(diagnostic),
                expected,
                "{change:?}: {message}"
            );
        }
    }
}

struct Restore {
    ancestor: File,
    mode: Permissions,
}

impl Restore {
    fn new(path: &Path) -> Self {
        let ancestor = File::open(path).unwrap();
        let meta = ancestor.metadata().unwrap();
        assert_eq!(meta.uid(), unsafe { libc::geteuid() });
        Self {
            ancestor,
            mode: meta.permissions(),
        }
    }

    fn key(&self) -> String {
        format!("{:?}", identity(self.ancestor.metadata().unwrap()))
    }
}

impl Drop for Restore {
    fn drop(&mut self) {
        self.ancestor.set_permissions(self.mode.clone()).unwrap();
    }
}

#[test]
fn restricted_relative_selection() {
    const TEST: &str = "plugin_manifest::file_tests::restricted_relative_selection";
    const OWNER: &str = "YINZ_MANIFEST_FILE_ANCESTOR";
    if let Ok(owner) = std::env::var(OWNER) {
        let guard = Restore::new(Path::new("../.."));
        assert_eq!(guard.key(), owner);
        let repo = Witness::new(Path::new("."));
        let tools = Witness::new(Path::new("tools"));
        guard
            .ancestor
            .set_permissions(Permissions::from_mode(0o600))
            .unwrap();
        if fs::metadata(&repo.path).is_ok() {
            assert_ne!(
                std::env::var("YINZ_REQUIRE_MANIFEST_PATH_FIXTURES").as_deref(),
                Ok("1"),
                "effective search denial required"
            );
            println!("unavailable: effective search denial");
            return;
        }
        for (relative, base, relation) in [
            ("plugin.kdl", &repo, Relation::Equal),
            ("tools//./plugin.kdl", &tools, Relation::Descendant),
        ] {
            let path = Path::new(relative);
            let bare = relation == Relation::Equal;
            let (old, new) = if bare {
                ("../repo", "../moved")
            } else {
                ("tools", "renamed")
            };
            let moved = base
                .path
                .with_file_name(if bare { "moved" } else { "renamed" });
            for pin in [None, Some(Path::new("."))] {
                assert_eq!(
                    fs::metadata(&base.path).unwrap_err().raw_os_error(),
                    Some(libc::EACCES)
                );
                assert_eq!(fs::read_to_string(path).unwrap(), FILES);
                let result = read_manifest(path, pin).unwrap();
                assert_eq!(result.selected.as_os_str(), path.as_os_str());
                assert_eq!(result.pinned_root.as_deref(), pin);
                assert_eq!(result.manifest_dir, base.path);
                assert_eq!(
                    result.containment_root,
                    if pin.is_some() { &repo } else { base }.path
                );
                let err = read_with(path, pin, || {
                    // Both rename operands resolve through the accessible parent below the restriction.
                    fs::rename(old, new).unwrap();
                    if !bare {
                        symlink(new, old).unwrap();
                    }
                    assert_eq!(
                        fs::metadata(&moved).unwrap_err().raw_os_error(),
                        Some(libc::EACCES)
                    );
                    assert_eq!(fs::read_to_string(path).unwrap(), FILES);
                })
                .unwrap_err();
                assert!(
                    err.to_string()
                        .contains("manifest parent fresh physical spelling changed"),
                    "{err}"
                );
                let (initial, closing) = err.passes();
                base.check(&initial.parent, &base.path, base);
                let fresh = Witness {
                    file: File::open(if bare { "." } else { old }).unwrap(),
                    id: base.id,
                    path: moved.clone(),
                };
                fresh.check(&closing.parent, &moved, &fresh);
                assert_eq!(closing.fresh_relation, pin.map(|_| relation));
                if pin.is_some() {
                    let root = if bare { &fresh } else { &repo };
                    repo.check(closing.pin.as_ref().unwrap(), &root.path, root);
                }
                if !bare {
                    fs::remove_file(old).unwrap();
                }
                fs::rename(new, old).unwrap();
            }
        }
        let path = Path::new("tools/plugin.kdl");
        symlink("../app", "tools/link").unwrap();
        for program in ["./link", "../build/bin/app"] {
            fs::write(path, build_source(program)).unwrap();
            read_manifest(path, Some(Path::new("."))).unwrap();
            refused(path, None, "outside the containment root");
        }
        drop(guard);
        println!("completed restricted reader matrix");
        return;
    }

    let Some(t) = reader_fixture() else { return };
    let repo = t.path().join("accessible/repo");
    fs::create_dir_all(repo.join("tools")).unwrap();
    write_files(&repo);
    write_files(&repo.join("tools"));
    // Restore independently even if the child aborts.
    let guard = Restore::new(t.path());
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .env(OWNER, guard.key())
        .current_dir(repo)
        .output()
        .unwrap();
    drop(guard);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success()
            && (stdout.contains("completed restricted reader matrix")
                || stdout.contains("unavailable: effective search denial")),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    t.close().unwrap();
}

fn contextual_read_error(path: &Path, pin: Option<&Path>) -> anyhow::Error {
    use yinz_runtime::errors::prelude::Context;
    let error = read_manifest(path, pin)
        .context("loading test plugin")
        .unwrap_err();
    let file = error.downcast_ref::<ManifestFileError>().unwrap();
    assert_eq!(file.selected.as_os_str(), path.as_os_str());
    assert_eq!(
        file.pinned_root.as_deref().map(Path::as_os_str),
        pin.map(Path::as_os_str)
    );
    error
}

#[test]
fn byte_limit_and_original_parser_diagnostics_with_context() {
    let Some(t) = reader_fixture() else { return };
    let root = t.path().join("./");
    let path = root.join("plugin.kdl");
    for input in text_tests::CONTEXT_CASES {
        fs::write(&path, input).unwrap();
        let expected = parse_manifest(&path, input).unwrap_err();
        for pin in [None, Some(root.as_path())] {
            let error = contextual_read_error(&path, pin);
            let file = error.downcast_ref::<ManifestFileError>().unwrap();
            assert_eq!(file.to_string(), expected.to_string());
            assert!(file.source().is_none());
            assert_eq!(file.text_error(), Some(&expected));
            assert_eq!(
                file.text_error()
                    .unwrap()
                    .diagnostic()
                    .source_path
                    .as_os_str(),
                path.as_os_str()
            );
            text_tests::assert_context(
                &error,
                &file.to_string(),
                &path,
                &expected.diagnostic().detail,
            );
        }
    }
}

#[test]
fn byte_limit_and_original_parser_diagnostics_native_causes() {
    let Some(t) = reader_fixture() else { return };
    // Exercise an abbreviated source label even with a short temporary
    // directory. Dot components keep each name short and the parent unchanged.
    let root = t.path().join("./".repeat(128));
    fs::write(root.join("invalid"), [0xff]).unwrap();
    fs::write(root.join("large"), vec![0; 65537]).unwrap();
    fs::create_dir(root.join("dir")).unwrap();
    for (name, operation) in [
        ("missing", "cannot open manifest without following symlinks"),
        ("invalid", "manifest must be UTF-8"),
        ("large", "manifest exceeds 65536 bytes"),
        ("dir", "manifest must be a regular file"),
    ] {
        let path = root.join(name);
        for pin in [None, Some(root.as_path())] {
            let error = contextual_read_error(&path, pin);
            let file = error.downcast_ref::<ManifestFileError>().unwrap();
            assert!(file.text_error().is_none());
            let direct = file.to_string();
            assert!(
                direct.starts_with(&format!("{}: {operation}", Excerpt::path(&path))),
                "{direct}"
            );
            text_tests::assert_context(&error, &direct, &path, operation);
            match name {
                "missing" => {
                    let io = file
                        .source()
                        .unwrap()
                        .downcast_ref::<std::io::Error>()
                        .unwrap();
                    assert_eq!(io.kind(), std::io::ErrorKind::NotFound);
                    assert_eq!(io.raw_os_error(), Some(libc::ENOENT));
                    assert!(direct.contains(&io.to_string()));
                    assert!(error.chain().any(|cause| cause.is::<std::io::Error>()));
                },
                "invalid" => {
                    let utf = file
                        .source()
                        .unwrap()
                        .downcast_ref::<std::str::Utf8Error>()
                        .unwrap();
                    assert_eq!(utf.valid_up_to(), 0);
                    assert!(direct.contains(&utf.to_string()));
                    assert!(error.chain().any(|cause| cause.is::<std::str::Utf8Error>()));
                },
                _ => assert!(file.source().is_none()),
            }
        }
    }
}

#[test]
fn manifest_runner_rechecks_only_the_prepared_launch() {
    let Some(dir) = reader_fixture() else { return };
    let path = dir.path().join("plugin.kdl");
    fs::write(
        &path,
        "runner \"exec\"\ncommand \"./output\"\nbuild \"make\"\n",
    )
    .unwrap();
    let file = read_manifest(&path, None).unwrap();
    fs::write(&path, LOOKUP).unwrap();
    assert!(file
        .validate_launch()
        .unwrap_err()
        .to_string()
        .contains("existing regular file"));
    fs::write(dir.path().join("output"), "").unwrap();
    file.validate_launch().unwrap();
    fs::remove_file(dir.path().join("output")).unwrap();
    assert!(file.validate_launch().is_err());
    read_manifest(&path, None)
        .unwrap()
        .validate_launch()
        .unwrap();
}

#[test]
fn provider_read_bounds_nested_links_and_rechecks_identity() {
    use std::os::fd::AsFd;
    let Some(t) = reader_fixture() else { return };
    let root = t.path();
    let manifest = root.join("plugin.kdl");
    let name = "./metadata/link";
    fs::write(&manifest, format!("{LOOKUP}agent-provider \"{name}\"\n")).unwrap();
    fs::create_dir(root.join("metadata")).unwrap();
    let target = root.join("metadata/data");
    symlink("data", root.join("metadata/link")).unwrap();
    let bytes = vec![b'x'; leaf::MAX_SOURCE_BYTES];
    fs::write(&target, &bytes).unwrap();
    assert_eq!(
        read_agent_provider(&manifest, None).unwrap(),
        (name.into(), bytes)
    );
    fs::write(&target, vec![0; leaf::MAX_SOURCE_BYTES + 1]).unwrap();
    read_manifest(&manifest, None).unwrap();
    let error = read_agent_provider(&manifest, None).unwrap_err();
    assert!(!error.is_build_program());
    let error = error.to_string();
    assert!(error.contains(name) && error.contains("65536"), "{error}");

    let parent = File::open(root).unwrap();
    let original = File::open(&target).unwrap();
    let expected = paths::native::held_file(original.as_fd()).unwrap();
    fs::rename(&target, root.join("old")).unwrap();
    fs::write(&target, "{}").unwrap();
    let error = reader::read_provider(parent.as_fd(), name, expected).unwrap_err();
    assert!(error.to_string().contains("identity changed"), "{error}");
}

#[test]
fn provider_read_requires_existing_regular_file_inside_selected_boundary() {
    let Some(t) = reader_fixture() else { return };
    let root = t.path();
    let plugin = root.join("plugin");
    fs::create_dir(&plugin).unwrap();
    let manifest = plugin.join("plugin.kdl");
    fs::write(
        &manifest,
        format!("{LOOKUP}agent-provider \"provider.json\"\n"),
    )
    .unwrap();
    let target = root.join("data");
    symlink("../data", plugin.join("provider.json")).unwrap();
    let refused = |pin, reason| {
        let error = read_agent_provider(&manifest, pin).unwrap_err();
        assert_eq!(
            diagnostic_body(&manifest, pin, &error),
            format!("agent-provider provider.json: {reason}")
        );
    };
    refused(Some(root), "expected an existing regular file");
    fs::create_dir(&target).unwrap();
    refused(Some(root), "not a regular file");
    fs::remove_dir(&target).unwrap();
    fs::write(&target, "{}").unwrap();
    refused(None, "outside the containment root");
    assert_eq!(read_agent_provider(&manifest, Some(root)).unwrap().1, b"{}");
}
