//! Real startup and worker selection at the updater's publication boundaries.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use yinz_plugin_sdk::v1;
use yinz_server::plugin_authoring::worker::supervise;

const SDK_ALIAS: &str = "sdk-generation-fixture";
const SDK_TAG: &str = "test-fixture";
const SDK_URL: &str = "yinz:test-fixture";
const READY: &str = "BUILTIN_GENERATION_TERMINAL_READY";

fn install_scheme(data: &Path, release: &str) {
    let tree = data.join("plugins/builtins");
    fs::create_dir_all(&tree).unwrap();
    fs::write(
        tree.join("generation-value.scm"),
        format!(r#"(provide generation-value) (define generation-value "import-{release}")"#),
    )
    .unwrap();
    fs::write(
        tree.join("generation-probe.scm"),
        format!(
            r#"
(require "./generation-value.scm")
(define (load config)
  (yinz-log (string-append "entry-{release}/generation-probe/" generation-value "/"
                           (number->string (yinz-wall-clock-ms)))))
(define (render rows columns) "")"#
        ),
    )
    .unwrap();
}

fn retained_artifact(variable: &str) -> PathBuf {
    let path = PathBuf::from(std::env::var_os(variable).unwrap_or_else(|| {
        panic!(
            "{variable} is required; run cargo x test with YINZ_TEST_BUILD_BUILTIN_SDK_FIXTURE=1"
        )
    }));
    assert!(path.is_absolute() && path.is_file(), "{path:?}");
    path
}

fn preflight(fixture: &Fixture, b: &Path) {
    let args = [yinz_builtins::BUILTIN_SDK_RUNNER_ARG, SDK_TAG];
    let (status, stdout, stderr) =
        supervise(fixture.isolated_command(b).args(args), &[], TIMEOUT).unwrap();
    assert!(!status.success());
    assert!(stdout.is_empty());
    assert!(String::from_utf8_lossy(&stderr).contains("unknown builtin SDK identity"));

    use yinz_steel::runner_client::{Client, CommandLaunch, Initialization, Payload};
    let mut client = Client::command(
        CommandLaunch {
            program: &fixture.binary,
            args: &args.map(Into::into),
            root: fixture.root.path(),
            label: SDK_ALIAS,
            id: "1".into(),
            overlay: Default::default(),
            inherited: Default::default(),
        },
        Default::default(),
        |_, _, _| panic!("unexpected host callback during SDK handshake"),
        |_| Ok(()),
    )
    .unwrap();
    let ready = client.ready().unwrap();
    assert_eq!(ready.version, 1);
    assert_eq!(ready.capabilities, ["render"]);
    client
        .group()
        .initialize(
            Initialization {
                plugin: v1::Plugin {
                    id: 1,
                    location: yinz_types::input::layout::RunPluginLocation::Yinz(
                        yinz_types::data::PluginTag::new(SDK_TAG),
                    ),
                    generation: 1,
                },
                role: v1::Role::Parent,
                server: v1::ServerMetadata {
                    binary: fixture.binary.to_str().unwrap().into(),
                    session: None,
                    incarnation: None,
                },
            },
            Payload {
                root: fixture.root.path().into(),
                entry: None,
                runner: serde_json::Value::Null,
            },
        )
        .unwrap()
        .result
        .unwrap();
}

fn peer_fixture(installation: &Fixture) -> Fixture {
    Fixture::with_installed(
        real_fixture::RealFixture::new("ybg-"),
        installation.binary.clone(),
        installation.data.clone(),
    )
}

fn control_path(fixture: &Fixture) -> PathBuf {
    fixture.root.path().join("sdk-control")
}

fn configure_sdk(fixture: &Fixture) {
    let mut config = fs::OpenOptions::new()
        .append(true)
        .open(fixture.root.path().join("config.kdl"))
        .unwrap();
    writeln!(
        config,
        "plugins {{ {SDK_ALIAS} location=\"{SDK_URL}\" {{ test-control {:?}; }}; }}",
        control_path(fixture)
    )
    .unwrap();
}

/// The web app is compiled into the executable. Only its static tree is installed, so a
/// release marks one of the files there.
fn install_web(data: &Path, release: &str) {
    let builtins = data.join("plugins/builtins");
    fs::create_dir_all(builtins.join("web/static")).unwrap();
    fs::write(
        builtins.join("web/static/generation.js"),
        format!("/* generation {release} */"),
    )
    .unwrap();
}

fn configure_web(fixture: &Fixture) {
    let mut config = fs::OpenOptions::new()
        .append(true)
        .open(fixture.root.path().join("config.kdl"))
        .unwrap();
    writeln!(config, "web {{ enabled true; port 0; }}").unwrap();
}

fn assert_web(fixture: &Fixture, session: &str, release: &str, previous: Option<u64>) -> u64 {
    use std::{io::Read, net::TcpStream};
    let (generation, address) = wait_for("fresh web publication", || {
        yinz_web::listener_file::inspect(&fixture.data)
            .unwrap()
            .into_iter()
            .find_map(|listener| {
                if !listener.is_current() || listener.record.session != session {
                    return None;
                }
                let app = listener.record.application?;
                let generation = app.generation?;
                (app.ready() && Some(generation) != previous)
                    .then_some((generation, listener.record.address))
            })
    });
    let get = |path: &str| {
        let mut connection = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
        connection.set_read_timeout(Some(TIMEOUT)).unwrap();
        write!(
            connection,
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut reply = String::new();
        connection.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 200"), "{path}: {reply}");
        reply.split_once("\r\n\r\n").unwrap().1.to_owned()
    };
    assert!(get("/").contains(r#"<div id="app"></div>"#));
    assert!(get("/login").contains(r#"id="login-form""#));
    assert_eq!(
        get("/static/generation.js"),
        format!("/* generation {release} */")
    );
    generation
}

fn launch(fixture: &Fixture, session: &str) -> (std::process::ExitStatus, Vec<u8>, Vec<u8>) {
    let script = fixture.root.path().join("generation-terminal");
    yinz_test_support::write_warm_script(
        &script,
        &format!("#!/bin/sh\nprintf '%s\\n' '{READY}'\nexec /bin/sh\n"),
    );
    let layout = format!("layout {{ pane command={script:?}; }}");
    supervise(
        fixture
            .command()
            .env("YINZ_TEST_CACHE_DIR", fixture.root.path().join("cache"))
            .args([
                "--layout-string",
                &layout,
                "attach",
                "--create-background",
                session,
            ]),
        &[],
        TIMEOUT,
    )
    .unwrap()
}

fn socket(fixture: &Fixture, session: &str) -> PathBuf {
    fixture.socket().with_file_name(session)
}

fn start(fixture: &Fixture, session: &str, operation: &str) -> Inventory {
    let (status, stdout, stderr) = launch(fixture, session);
    assert!(status.success(), "{stdout:?} {stderr:?}");
    let mut connection =
        crate::live_update::transport::Connection::connect(&socket(fixture, session)).unwrap();
    serde_json::from_value(
        connection
            .request(operation, SessionCommand::Inventory)
            .unwrap(),
    )
    .unwrap()
}

fn wait_for<T: Send>(what: &str, mut observe: impl FnMut() -> Option<T> + Send) -> T {
    let observed = Watched::new(None);
    std::thread::scope(|scope| {
        let observed = &observed;
        scope.spawn(move || {
            let deadline = Instant::now() + TIMEOUT;
            while Instant::now() < deadline {
                if let Some(value) = observe() {
                    *observed.lock() = Some(value);
                    return;
                }
                // Files, subprocesses and remote IPC do not update the in-process condition.
                std::thread::park_timeout(Duration::from_millis(20));
            }
        });
        observed.wait_until(what, TIMEOUT, |state| state.is_some().then_some(()));
    });
    observed.lock().take().unwrap()
}

fn attach(fixture: &Fixture, session: &str) -> Attached {
    let mut command = fixture.command();
    command.args(["attach", session]);
    let attached = Attached::start_command(command);
    attached.wait_for(READY);
    attached
}

fn assert_refused(fixture: &Fixture) {
    use yinz_runtime::{paths::PathInputs, session_recovery, RuntimePaths};

    let paths = RuntimePaths::resolve(&PathInputs::for_root(fixture.root.path())).unwrap();
    let existing = "split-existing";
    let checkpoint = paths.session_info_folder(&existing.into());
    yinz_runtime::session_checkpoint::write_checkpoint(
        &checkpoint,
        "",
        &("layout { pane; }".into(), BTreeMap::new()),
    )
    .unwrap();
    let run = session_recovery::begin(&checkpoint).unwrap();
    session_recovery::acknowledge(&checkpoint, &run).unwrap();

    let fresh = "split-generation";
    for session in [fresh, existing] {
        let (status, stdout, stderr) = launch(fixture, session);
        let stderr = String::from_utf8_lossy(&stderr);
        assert_eq!(status.code(), Some(1), "{status}: {stdout:?} {stderr}");
        assert!(
            stderr.contains("incoherent installation update tuple (Publishing)")
                && stderr.contains(&format!(
                    "'{}' --data-dir '{}' update --recover",
                    fixture.binary.canonicalize().unwrap().display(),
                    fixture.data.display()
                )),
            "{stderr}"
        );
        let endpoint = socket(fixture, session);
        wait_for("refused server to release its socket and ownership", || {
            use yinz_ipc::session_ownership::SessionOwnership;
            (!endpoint.exists() && SessionOwnership::acquire(&endpoint).unwrap().is_some())
                .then_some(())
        });
    }
    assert!(!paths.session_info_folder(&fresh.into()).exists());
    assert_eq!(
        fs::read_to_string(checkpoint.join("recovery-run")).unwrap(),
        run
    );
    assert_eq!(session_recovery::pending(&checkpoint).unwrap(), None);
}

fn cli(fixture: &Fixture, session: &str, args: &[&str]) {
    let (status, stdout, stderr) = supervise(
        fixture.command().args(["--session", session]).args(args),
        &[],
        TIMEOUT,
    )
    .unwrap();
    assert!(
        status.success(),
        "{session} {args:?}: {} {}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    );
}

fn wait_for_guest(
    fixture: &Fixture,
    session: &str,
    target: &str,
    marker: &str,
    since: Option<u128>,
) {
    wait_for(marker, || {
        let (status, stdout, _) = supervise(
            fixture
                .command()
                .args(["--session", session, "plugins", "log", target, "--json"]),
            &[],
            Duration::from_secs(10),
        )
        .unwrap();
        if !status.success() {
            return None;
        }
        let record: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
        let output = record["output"].as_str().unwrap_or_default();
        let (_, suffix) = output.rsplit_once(marker)?;
        // Reload can leave the previous worker's log visible.
        if let Some(start) = since {
            let stamp = suffix.split(|c: char| !c.is_ascii_digit()).next()?;
            if stamp.parse::<u128>().ok()? < start {
                return None;
            }
        }
        (record["plugins"][0]["state"] == "running").then_some(())
    });
}

fn load_scheme(fixture: &Fixture, session: &str, tag: &str, release: &str) {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let url = format!("file:{}/plugins/builtins/{tag}.scm", fixture.data.display());
    cli(
        fixture,
        session,
        &["action", "start-or-reload-plugin", &url],
    );
    wait_for_guest(
        fixture,
        session,
        &url,
        &format!("entry-{release}/{tag}/import-{release}/"),
        Some(since),
    );
}

fn sdk(fixture: &Fixture, session: &str, reload: bool, token: &str) {
    fs::write(control_path(fixture), token).unwrap();
    if reload {
        cli(
            fixture,
            session,
            &["plugins", "reload", SDK_ALIAS, "--json"],
        );
    } else {
        cli(
            fixture,
            session,
            &["action", "launch-or-focus-plugin", SDK_ALIAS],
        );
    }
    wait_for_guest(
        fixture,
        session,
        SDK_ALIAS,
        &format!("sdk-load {token} {SDK_URL}"),
        None,
    );
}

fn steel_children(parent: u32) -> BTreeMap<Pid, PathBuf> {
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .with_exe(UpdateKind::Always),
    );
    system
        .processes()
        .iter()
        .filter(|(_, process)| {
            process.parent() == Some(Pid::from_u32(parent))
                && process
                    .cmd()
                    .get(1)
                    .is_some_and(|arg| arg == yinz_steel::worker::ARG)
        })
        .map(|(&pid, process)| (pid, process.exe().unwrap_or(Path::new("")).to_owned()))
        .collect()
}

fn stop(fixture: &Fixture, session: &str, inventory: &Inventory) {
    let snapshots = || {
        fs::read_dir(fixture.root.path().join("tmp"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| {
                name.as_encoded_bytes()
                    .starts_with(b"yinz-builtin-generation-")
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(snapshots().len(), 1, "{session}");
    #[cfg(target_os = "macos")]
    let worker_snapshots = fs::read_dir(fixture.root.path().join("tmp"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .as_encoded_bytes()
                .starts_with(b"yinz-worker-generation-")
        })
        .collect::<Vec<_>>();
    #[cfg(target_os = "macos")]
    assert_eq!(worker_snapshots.len(), 1, "{session}");
    let (status, _, stderr) = supervise(
        fixture.command().args(["kill-session", session]),
        &[],
        TIMEOUT,
    )
    .unwrap();
    assert!(
        status.success(),
        "{status}: {}",
        String::from_utf8_lossy(&stderr)
    );
    wait_for("session server process to exit", || {
        yinz_process::liveness::has_exited(inventory.server_pid)
            .unwrap()
            .then_some(())
    });
    assert!(snapshots().is_empty(), "{session}");
    #[cfg(target_os = "macos")]
    assert!(!worker_snapshots[0].exists(), "{session}");
}

fn exchange(rollback: bool) {
    let a_artifact = retained_artifact("YINZ_TEST_BUILTIN_SDK_EXECUTABLE");
    let b_artifact = retained_artifact("YINZ_TEST_WORKER_GENERATION");
    assert_ne!(a_artifact, b_artifact);

    let root = real_fixture::RealFixture::with_storage("ybg-");
    let binary = root.storage().unwrap().join("yinz");
    let data = root.path().join("data");
    let a = Fixture::with_installed(root, binary, data);
    yinz_runtime::builtin_generation::install(&a.data).unwrap();
    let b = peer_fixture(&a);
    let release = a.release();
    fs::create_dir(&release).unwrap();
    fs::copy(&a_artifact, &a.binary).unwrap();
    fs::copy(&b_artifact, release.join("yinz")).unwrap();
    preflight(&a, &release.join("yinz"));
    configure_sdk(&a);
    install_scheme(&a.data, "A");
    install_scheme(&release, "B");
    install_web(&a.data, "A");
    let stale = a.data.join("plugins/builtins/web.scm");
    assert!(!stale.exists());
    fs::write(&stale, "invalid stale source").unwrap();
    install_web(&release, "B");
    configure_web(&a);
    configure_web(&b);
    yinz_web::auth::password::write(&a.data, &"generation test password".to_owned().into())
        .unwrap();
    let custom = a.data.join("plugins/builtins/custom.scm");
    let unrelated = a.data.join("unrelated");
    fs::write(&custom, "; custom").unwrap();
    fs::write(&unrelated, "keep").unwrap();

    let operation = uuid::Uuid::new_v4().to_string();
    let mut transaction = Transaction::prepare(&release, &a.binary, &a.data, &operation).unwrap();
    if rollback {
        transaction.publish_prefix_for_test(0).unwrap();
    }
    let (binary_backup, builtin_backup) = transaction.backup_roots_for_test();
    drop(transaction);

    let a_inventory = start(&a, "generation-a", &operation);
    let attached = attach(&a, "generation-a");
    let a_web = assert_web(&a, "generation-a", "A", None);
    let open = || Transaction::open(&a.binary, &a.data, &operation).unwrap();
    if rollback {
        open().publish_prefix_for_test(1).unwrap();
        assert_refused(&peer_fixture(&a));
        load_scheme(&a, "generation-a", "generation-probe", "A");
        sdk(&a, "generation-a", false, "split");
        open().publish_prefix_for_test(2).unwrap();
    } else {
        open().publish().unwrap();
        load_scheme(&a, "generation-a", "generation-probe", "A");
    }

    let b_inventory = start(&b, "generation-b", &operation);
    assert_ne!(a_inventory.server_pid, b_inventory.server_pid);
    let attached_b = attach(&b, "generation-b");
    load_scheme(&b, "generation-b", "generation-probe", "B");
    let b_web = assert_web(&b, "generation-b", "B", None);
    #[cfg(target_os = "linux")]
    let published_b = fs::metadata(&b.binary).unwrap();
    let mut transaction = open();
    transaction.publish().unwrap();
    drop(transaction);
    if rollback {
        sdk(&a, "generation-a", true, "published");
        open().rollback().unwrap();
    } else {
        open().commit().unwrap();
        sdk(&a, "generation-a", false, "committed");
    }
    assert!(!binary_backup.exists() && !builtin_backup.exists());

    sdk(&a, "generation-a", true, "cleaned");
    attached.wait_for("cleaned:");
    let reload = |fixture: &Fixture, session: &str, server, release: &str| {
        let before: BTreeSet<_> = steel_children(server).into_keys().collect();
        load_scheme(fixture, session, "generation-probe", release);
        wait_for("fresh replacement Steel worker", || {
            let mut fresh = steel_children(server);
            fresh.retain(|pid, _| !before.contains(pid));
            assert!(fresh.len() <= 1, "{fresh:?}");
            fresh.into_iter().next()
        })
    };
    reload(&a, "generation-a", a_inventory.server_pid, "A");
    let (pid, path) = reload(&b, "generation-b", b_inventory.server_pid, "B");
    if rollback {
        assert!(
            !path.as_os_str().is_empty(),
            "missing executable path for {pid:?}"
        );
        #[cfg(target_os = "linux")]
        {
            let image = fs::metadata(format!("/proc/{pid}/exe")).unwrap();
            assert_eq!(
                (image.dev(), image.ino()),
                (published_b.dev(), published_b.ino())
            );
            assert_ne!(image.ino(), fs::metadata(&a.binary).unwrap().ino());
        }
        #[cfg(target_os = "macos")]
        {
            assert!(path.starts_with(b.root.path().join("tmp")));
            assert!(path
                .parent()
                .unwrap()
                .file_name()
                .unwrap()
                .as_encoded_bytes()
                .starts_with(b"yinz-worker-generation-"));
            use crate::live_update::artifacts::digest_file;
            assert_eq!(
                digest_file(&path).unwrap(),
                digest_file(&b_artifact).unwrap()
            );
        }
        let restored = peer_fixture(&a);
        let inventory = start(&restored, "restored-a", &operation);
        let attached_restored = attach(&restored, "restored-a");
        load_scheme(&restored, "restored-a", "generation-probe", "A");
        drop(attached_restored);
        stop(&restored, "restored-a", &inventory);
    }
    for (fixture, session, release, generation) in [
        (&a, "generation-a", "A", a_web),
        (&b, "generation-b", "B", b_web),
    ] {
        cli(
            fixture,
            session,
            &["plugins", "reload", "yinz:web", "--json"],
        );
        assert_web(fixture, session, release, Some(generation));
    }
    assert_eq!(fs::read(&stale).unwrap(), b"invalid stale source");
    assert_eq!(fs::read(&custom).unwrap(), b"; custom");
    assert_eq!(fs::read(&unrelated).unwrap(), b"keep");
    drop(attached_b);
    drop(attached);
    stop(&b, "generation-b", &b_inventory);
    stop(&a, "generation-a", &a_inventory);
}

#[test]
#[ignore = "requires separate default and SDK fixture production executables from cargo x test"]
fn builtin_sdk_generation_live() {
    #[cfg(target_os = "linux")]
    {
        const IN_NAMESPACE: &str = "YINZ_TEST_BUILTIN_IMAGE_NAMESPACE";
        if std::env::var_os(IN_NAMESPACE).is_none() {
            // Steel disables dumpability. Keep CAP_SYS_PTRACE private to the fixture's
            // user namespace so the test can inspect the actual running image.
            let name = module_path!().split_once("::").unwrap().1;
            let (status, stdout, stderr) = supervise(
                Command::new("unshare")
                    .args(["--user", "--map-root-user", "--"])
                    .arg(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        &format!("{name}::builtin_sdk_generation_live"),
                        "--ignored",
                        "--nocapture",
                    ])
                    .env(IN_NAMESPACE, "1"),
                &[],
                Duration::from_secs(270),
            )
            .expect("run the rollback fixture in a private Linux user namespace");
            assert!(
                status.success() && String::from_utf8_lossy(&stdout).contains("1 passed"),
                "{status}
{}
{}",
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr)
            );
            return;
        }
    }
    exchange(true);
}

#[test]
#[ignore = "requires separate default and SDK fixture production executables from cargo x test"]
fn builtin_sdk_generation_commit_live() {
    exchange(false);
}
