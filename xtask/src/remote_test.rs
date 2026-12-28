//! The remote-pane tests: a real sshd, in a container, over a cuttable link.
//!
//! Everything under `yinz-process/src/pty_host/remote/` that needs another
//! machine is verified here and nowhere else. The unit tests stop at a
//! `UnixStream::pair()`; this is where an actual `ssh` runs, an actual broker
//! daemonises on the far side, and an actual pty is allocated over there.
//!
//! Three phases, mirroring `ci e2e`:
//!
//!   * `--build` — Debian GNU binary, generated keypair and ssh config, containers up
//!     (`--build --native` uses a native debug binary on Linux)
//!   * `--test`  — the `#[ignore]`d tests in `yinz-server/tests/`
//!   * `--clean` — containers down, generated credentials removed
//!
//! The tests are `#[ignore]`d, so `cargo x test` and `cargo x integration-test`
//! never touch them and never need docker.

use crate::flags;
use anyhow::Context;
use std::ffi::OsString;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use xshell::{cmd, Shell};
use yinz_test_support::remote_fixture::{Lease, LEASE_HELD_ENV, SSH_PORT};

/// Kept in step with `remote_pane_ssh.rs`, which reads the same paths. The test
/// binary cannot be handed arguments, so the two sides agree on a location
/// instead.
const COMPOSE_FILE: &str = "docker-compose.remote-panes.yml";
/// A project name of our own, rather than the directory basename compose would
/// otherwise pick.
///
/// Both compose files here are invoked from the repository root, so without this
/// they land in one project named `yinz` — and each file's containers are
/// orphans of the other. `clean` runs `down --remove-orphans`, which would then
/// take the e2e suite's sshd down with ours. The header of the compose file
/// promises the opposite; this is what makes that true.
const COMPOSE_PROJECT: &str = "yinz-remote-panes";
/// How long to wait for sshd to start accepting connections.
const SSHD_READY_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const PREVIOUS_BROKER: &str = "session_update_ssh::previous_release_remote_broker_keeps_pid_through_release_resume_and_return";

/// Find an explicit inventory filter among the arguments forwarded to libtest.
pub(super) fn inventory_filter(args: &[OsString]) -> Option<&str> {
    let mut args = args.iter();
    let mut options = true;
    while let Some(arg) = args.next() {
        let Some(arg) = arg.to_str() else { continue };
        if options {
            match arg {
                "--" => {
                    options = false;
                    continue;
                },
                "--skip" | "--logfile" | "--test-threads" | "--color" | "--format"
                | "--shuffle-seed" | "-Z" => {
                    args.next();
                    continue;
                },
                _ => {},
            }
        }
        if arg.starts_with("tests::native_terminal_remote_ssh::inventory_ssh::") {
            return Some(arg);
        }
    }
    None
}

pub fn main(sh: &Shell, flags: flags::RemoteTest) -> anyhow::Result<()> {
    let err_context = "failed to run the remote-pane tests";
    if flags.update_fixtures && (!flags.build || !cfg!(target_os = "linux")) {
        anyhow::bail!("--update-fixtures requires --build on Linux");
    }

    if flags.native {
        if !flags.build || flags.test || flags.clean {
            anyhow::bail!(
                "'--native' is only valid with '--build': run \
                 'cargo x remote-test --build --native', then 'cargo x remote-test --test'"
            );
        }
        if !cfg!(target_os = "linux") {
            anyhow::bail!(
                "'--native' requires a Linux host; use 'cargo x remote-test --build' \
                 for the Docker-based Debian build"
            );
        }
    }

    if flags.test
        && let Some(name) = inventory_filter(&flags.args)
    {
        anyhow::bail!(
            "Inventory SSH tests acquire their own fixture lease. After 'cargo x remote-test --build', run:\n\
             cargo x test -- -p yinz --bin yinz --run-ignored only -j 1 -E 'test(={name})' --no-tests fail"
        );
    }

    use yinz_test_support::remote_fixture::{clean_head, Identity};
    let lease = Lease::acquire()?;
    match (flags.build, flags.test, flags.clean) {
        (false, false, false) => Err(anyhow::anyhow!(
            "one of '--build', '--test' or '--clean' must be provided!"
        )),
        (_, _, true) if flags.build || flags.test => Err(anyhow::anyhow!(
            "'--clean' cannot be combined with '--build' or '--test'!"
        )),
        (true, true, _) => Err(anyhow::anyhow!(
            "flags '--build' and '--test' are mutually exclusive!"
        )),
        (_, _, true) => clean(sh),
        (true, _, _) => {
            let root = crate::project_root();
            Identity::invalidate(&root, &lease)?;
            let head = clean_head(&root)?;
            build(sh, flags.native)?;
            if flags.update_fixtures {
                build_update_fixture(sh, flags.native)?;
            }
            Identity::publish(&root, head, &lease)
        },
        (_, true, _) => test(sh, &lease, flags.args),
    }
    .context(err_context)
}

/// The directory both sides agree on, under `target/` for the same reason the
/// integration tests' fixtures are: it is already ignored, already per-checkout,
/// and already what the containers bind-mount.
pub fn remote_test_dir() -> PathBuf {
    crate::target_dir().join("remote-test")
}

/// Real compilations with Cargo's version stamping and matching wire contracts.
/// The host and Debian guest each need a candidate linked against their own
/// libraries. Each source checkout owns its target directory; only source bytes
/// are copied, never build artifacts or metadata.
fn build_update_fixture(sh: &Shell, native: bool) -> anyhow::Result<()> {
    let root = crate::project_root();
    let host_checkout = remote_test_dir().join("update-release-host");
    let guest_checkout = remote_test_dir().join("update-release");
    let current = yinz_runtime::consts::VERSION;
    let next = update_fixture_version(current)?;
    let mut checkouts = vec![host_checkout.as_path()];
    if !native {
        checkouts.push(&guest_checkout);
    }
    copy_update_fixture_sources(&root, &checkouts, current, &next)?;

    let target = crate::ci::linux_target(std::env::consts::ARCH)?;
    let cargo = crate::cargo()?;
    {
        let _pd = sh.push_dir(&host_checkout);
        cmd!(sh, "{cargo} build --locked --bin yinz --target {target}")
            .run()
            .context("build newer update fixture for the host")?;
    }
    let local_binary = host_checkout.join("target").join(target).join("debug/yinz");
    let reported = cmd!(sh, "{local_binary} --version")
        .read()
        .context("verify stamped host fixture")?;
    anyhow::ensure!(
        reported.trim() == format!("yinz {next}"),
        "host fixture reported an unexpected version: {reported}"
    );

    // --native explicitly opts into using the host libraries in the guest.
    let checkout = if native {
        &host_checkout
    } else {
        &guest_checkout
    };
    let _pd = sh.push_dir(checkout);
    let project_mount = format!("{}:{}", root.display(), root.display());
    let user = format!("{}:{}", unsafe { libc::getuid() }, unsafe {
        libc::getgid()
    });
    let home = format!("HOME={}", root.join("target/linux-build/home").display());
    let cargo_home = format!(
        "CARGO_HOME={}",
        root.join("target/linux-build/cargo").display()
    );
    if !native {
        cmd!(sh, "docker run --rm --user {user} -v {project_mount} -w {checkout} -e {home} -e {cargo_home} yinz-test-builder:trixie-slim cargo build --locked --bin yinz --target {target}")
            .env("PODMAN_USERNS", "keep-id")
            .run()
            .context("build newer update fixture for the Debian guest")?;
    }
    let command = if native {
        cmd!(sh, "{cargo}")
    } else {
        cmd!(sh, "docker run --rm --user {user} -v {project_mount} -w {checkout} -e {home} -e {cargo_home} yinz-test-builder:trixie-slim cargo")
            .env("PODMAN_USERNS", "keep-id")
    };
    let output = command
        .args([
            "test",
            "--locked",
            "--bin",
            "yinz",
            "--no-run",
            "--target",
            target,
            "--message-format=json",
        ])
        .read()
        .context("build remote preparation worker")?;
    let remote_worker = output
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find_map(|value| {
            value
                .get("executable")
                .and_then(|path| path.as_str())
                .map(PathBuf::from)
        })
        .context("locate remote preparation worker")?;
    let remote_binary = checkout.join("target").join(target).join("debug/yinz");
    let mounted = |path: &Path| -> anyhow::Result<PathBuf> {
        Ok(Path::new("/usr/src/yinz").join(
            path.strip_prefix(crate::target_dir())
                .context("remote fixture must be under target/")?,
        ))
    };
    // Validate on the real guest, including native mode's runtime libraries.
    let _pd = sh.push_dir(&root);
    let reported = compose(sh, &["exec", "-T", "--user", "test", "remote"])
        .arg(mounted(&remote_binary)?)
        .arg("--version")
        .read()
        .context(
            "verify stamped guest fixture; native builds need Debian-compatible runtime libraries",
        )?;
    anyhow::ensure!(
        reported.trim() == format!("yinz {next}"),
        "guest fixture reported an unexpected version: {reported}"
    );
    compose(sh, &["exec", "-T", "--user", "test", "remote"])
        .arg(mounted(&remote_worker)?)
        .arg("--list")
        .args([
            "--exact",
            "live_update::tests::client_update_real::sequential_ssh::prepare_worker",
        ])
        .run()
        .context("verify remote preparation worker runtime libraries")?;
    println!("Sequential update fixtures: {current} -> {next}");
    std::fs::write(
        remote_test_dir().join("update-fixtures.json"),
        serde_json::to_vec(&serde_json::json!({
            "local_binary": local_binary,
            "remote_binary": remote_binary,
            "remote_worker": remote_worker,
        }))
        .context("encode fixture paths")?,
    )
    .context("record update fixture paths")?;
    Ok(())
}

/// A version that sorts right after `current` in the coordinator's real, prerelease-inclusive
/// release decision: an extension of a prerelease, or a prerelease of the next patch.
fn update_fixture_version(current: &str) -> anyhow::Result<String> {
    if current.contains('-') {
        return Ok(format!("{current}.update-fixture"));
    }
    let (minor, patch) = current
        .rsplit_once('.')
        .with_context(|| format!("version {current:?} has no patch number"))?;
    let patch: u64 = patch
        .parse()
        .with_context(|| format!("read the patch number of version {current:?}"))?;
    Ok(format!("{minor}.{}-update-fixture", patch + 1))
}

/// `manifest`, a `Cargo.toml` or `Cargo.lock` of the workspace, with its own packages at `next`
/// instead of `current`. A package of a registry can have the version `current` too, and keeps it.
fn stamp_update_fixture(manifest: &str, current: &str, next: &str) -> String {
    manifest
        .split_inclusive("\n\n")
        .map(|block| {
            let locked = block.starts_with("[[package]]");
            if locked && block.lines().any(|line| line.starts_with("source = ")) {
                return block.to_owned();
            }
            block
                .split_inclusive('\n')
                .map(|line| stamp_line(line, current, next))
                .collect()
        })
        .collect()
}

/// One line of [`stamp_update_fixture`]: the version of a package, or a dependency on a path. The
/// requirement of the latter may name an earlier prerelease of `current`, which `current` meets and
/// a prerelease of the next patch does not.
fn stamp_line(line: &str, current: &str, next: &str) -> String {
    const VERSION: &str = "version = \"";
    let release = current.split('-').next().unwrap_or(current);
    let of_a_path = line.contains("path = ");
    if !of_a_path && !line.starts_with(VERSION) {
        return line.to_owned();
    }
    let stamped = line.split_once(VERSION).and_then(|(before, rest)| {
        let (version, after) = rest.split_once('"')?;
        let earlier = version
            .strip_prefix(release)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'));
        (version == current || of_a_path && earlier)
            .then(|| format!("{before}{VERSION}{next}\"{after}"))
    });
    stamped.unwrap_or_else(|| line.to_owned())
}

fn copy_update_fixture_sources(
    root: &Path,
    checkouts: &[&Path],
    current: &str,
    next: &str,
) -> anyhow::Result<()> {
    let files = std::process::Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(root)
        .output()
        .context("list update fixture sources")?;
    anyhow::ensure!(files.status.success(), "cannot list update fixture sources");
    for name in files
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
    {
        let name = std::str::from_utf8(name).context("decode update fixture source path")?;
        let source = root.join(name);
        if !source.is_file() {
            continue;
        }
        let bytes = if source
            .file_name()
            .is_some_and(|name| name == "Cargo.toml" || name == "Cargo.lock")
        {
            let manifest = std::fs::read_to_string(&source).context("read fixture manifest")?;
            stamp_update_fixture(&manifest, current, next).into_bytes()
        } else {
            std::fs::read(&source).context("read update fixture source")?
        };
        for checkout in checkouts {
            let destination = checkout.join(name);
            std::fs::create_dir_all(destination.parent().context("fixture source parent")?)
                .context("create fixture source directory")?;
            if std::fs::read(&destination).ok().as_deref() != Some(bytes.as_slice()) {
                std::fs::write(&destination, &bytes).context("write update fixture source")?;
                std::fs::set_permissions(
                    &destination,
                    std::fs::metadata(&source)
                        .context("read fixture source permissions")?
                        .permissions(),
                )
                .context("preserve fixture source permissions")?;
            }
        }
    }
    Ok(())
}

fn build(sh: &Shell, native: bool) -> anyhow::Result<()> {
    let _pd = sh.push_dir(crate::project_root());

    let relative_binary = if native {
        crate::status(">> Building the native debug binary for the far machine");
        println!(">> Building the native debug binary for the far machine");
        let cargo = crate::cargo()?;
        cmd!(sh, "{cargo} build --bin yinz")
            .run()
            .context("failed to build the native binary the container runs")?;
        PathBuf::from("debug/yinz")
    } else {
        crate::status(">> Building the Debian GNU binary for the far machine");
        println!(">> Building the Debian GNU binary for the far machine");
        crate::ci::build_linux_release(sh)
            .context("failed to build the binary the container runs")?
    };
    let binary = crate::target_dir().join(&relative_binary);
    if !binary.exists() {
        return Err(anyhow::anyhow!(
            "the build reported success but {} is missing",
            binary.display()
        ));
    }

    yinz_runtime::builtin_generation::install(&remote_test_dir().join("data"))?;
    generate_credentials(sh).context("failed to generate the test's ssh credentials")?;

    // Relative to target/remote-test on both the host and the container's bind mount.
    // Keep the entrypoint independent of the selected target and build profile.
    let link = remote_test_dir().join("yinz");
    match std::fs::remove_file(&link) {
        Ok(()) => {},
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
        Err(e) => return Err(e).with_context(|| format!("failed to remove {}", link.display())),
    }
    let target = Path::new("..").join(relative_binary);
    std::os::unix::fs::symlink(&target, &link)
        .with_context(|| format!("failed to link {} -> {}", link.display(), target.display()))?;

    crate::status(">> Bringing the remote-pane containers up");
    println!(">> Bringing the remote-pane containers up");
    compose(sh, &["up", "-d", "--build"])
        .run()
        .context("failed to start the containers. Is docker running?")?;

    // `up -d` leaves a running container alone when only the content behind a
    // bind mount changed. The entrypoint installs the authorized key and writes
    // the `yinz` wrapper, so `remote` would keep whatever the *last* build
    // generated, and Toxiproxy would keep its old list of proxies. Restart them
    // explicitly rather than debug a "Permission denied (publickey)" later, or
    // publish an identity for a fixture that is not running this checkout's
    // configuration.
    compose(
        sh,
        &[
            "restart",
            "remote",
            "toxiproxy",
            "link-relay",
            "link-relay-2",
        ],
    )
    .run()
    .context("failed to restart the containers")?;

    wait_for_sshd().context("the containers came up but sshd never started answering")?;
    compose(sh, &["exec", "-T", "remote", "/usr/local/bin/yinz", "--version"])
        .run()
        .context("the built binary cannot run in the SSH container; native builds need compatible runtime libraries")?;

    println!(">> Ready. Run the tests with 'cargo x remote-test --test'.");
    Ok(())
}

fn test(sh: &Shell, _lease: &Lease, mut args: Vec<OsString>) -> anyhow::Result<()> {
    let run = crate::test_run::TestRun::new()?;
    let _cache_root = sh.push_env(crate::owned_dir::TEST_CACHE_ROOT_ENV, run.path());
    let dir = remote_test_dir();
    if !dir.join("bin/ssh").exists() {
        return Err(anyhow::anyhow!(
            "no ssh shim at {} — run 'cargo x remote-test --build' first",
            dir.join("bin/ssh").display()
        ));
    }
    // Fail here, with an explanation, rather than inside a test as a timeout.
    wait_for_sshd().context(
        "nothing is answering on the test's ssh port. Are the containers up? \
         ('cargo x remote-test --build')",
    )?;

    let _pd = sh.push_dir(crate::project_root());
    let cargo = crate::cargo()?;

    cmd!(sh, "{cargo} build --bin yinz")
        .run()
        .context("build the local interactive client for the SSH suite")?;

    crate::test_run::private_creation_mask();

    let sequential = is_sequential_ssh(&args);
    if !sequential && sh.var_os("YINZ_PREVIOUS_RELEASE").is_none() {
        // This opt-in case requires a Linux release mounted in the guest.
        args.splice(0..0, ["--skip".into(), PREVIOUS_BROKER.into()]);
    }
    let suite = if sequential {
        "yinz sequential SSH"
    } else {
        "yinz-server remote_pane_ssh"
    };
    crate::ci::run_ignored_suite(
        suite,
        args,
        |args| suite_command(sh, &cargo, args),
        |name| !sequential || name.contains("::sequential_ssh::"),
        &[],
    )
}

fn is_sequential_ssh(args: &[OsString]) -> bool {
    args.iter()
        .any(|arg| arg.to_string_lossy().contains("::sequential_ssh::"))
}

/// `--ignored` (not `--include-ignored`) runs *only* these tests, exactly as
/// the e2e phase does.
///
/// Single-threaded on purpose, twice over: the harness sets process-wide
/// environment (`PATH`, so `ssh` resolves to the shim), and the tests share
/// one far machine whose broker and forwards are process-global state.
/// Full coordinator fixtures need the root binary's private update helpers.
/// Keep the same exact-test interface and SSH container as the server suite.
///
/// The marker tells the suite that [`test`]'s lease is held on its behalf.
pub(super) fn suite_command<'a>(
    sh: &'a Shell,
    cargo: &Path,
    args: Vec<OsString>,
) -> xshell::Cmd<'a> {
    let selection = if is_sequential_ssh(&args) {
        vec!["-p", "yinz", "--bin", "yinz"]
    } else {
        vec!["-p", "yinz-server", "--test", "remote_pane_ssh"]
    };
    cmd!(sh, "{cargo} test")
        .args(selection)
        .args(["--", "--ignored", "--nocapture", "--test-threads", "1"])
        .args(args)
        .env(LEASE_HELD_ENV, "1")
}

fn clean(sh: &Shell) -> anyhow::Result<()> {
    let _pd = sh.push_dir(crate::project_root());
    // `-v` deliberately omitted: the only volumes are bind mounts of the
    // checkout, and removing those would mean removing `target/`.
    let _ = compose(sh, &["down", "--remove-orphans"]).run();
    let dir = remote_test_dir();
    if dir.exists() {
        std::fs::remove_dir_all(&dir)
            .with_context(|| format!("failed to remove {}", dir.display()))?;
    }
    println!(">> Containers down, generated credentials removed.");
    Ok(())
}

fn compose<'a>(sh: &'a Shell, args: &[&str]) -> xshell::Cmd<'a> {
    cmd!(sh, "docker compose -p {COMPOSE_PROJECT} -f {COMPOSE_FILE}").args(args)
}

/// Write the keypair the container mounts, the ssh config that points at it, and
/// the shim that gets that config in front of the code under test.
///
/// The shim needs explaining. The production path runs `ssh <host>` with no
/// `-F`, so its configuration is whatever the user's own is — and a test may not
/// write to that. `$HOME` is no way in either: OpenSSH resolves `~/.ssh/config`
/// through `getpwuid()`, not through the environment, so overriding `HOME` moves
/// nothing.
///
/// What *is* honoured is `PATH`, because `Command::new("ssh")` resolves through
/// it. So the shim is an `ssh` earlier on the path that execs the real one with
/// `-F <test config>` in front of whatever it was given. It supplies exactly
/// what a developer's `~/.ssh/config` would supply and nothing else: every other
/// argument — `BatchMode`, `ControlMaster`, `-T -L` — still comes from the
/// code being tested.
fn generate_credentials(sh: &Shell) -> anyhow::Result<()> {
    let dir = remote_test_dir();
    let keys = dir.join("keys");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&keys)
        .with_context(|| format!("failed to create {}", keys.display()))?;
    std::fs::create_dir_all(&bin).with_context(|| format!("failed to create {}", bin.display()))?;

    let private = dir.join("id_ed25519");
    // Only the public half goes in `keys/`: that directory is mounted into the
    // container, and a private key has no business crossing over.
    let public = keys.join("id_ed25519.pub");
    if !private.exists() || !public.exists() {
        crate::status(">> Generating the test's ssh keypair");
        println!(">> Generating the test's ssh keypair");
        let _ = std::fs::remove_file(&private);
        let _ = std::fs::remove_file(private.with_extension("pub"));
        let private_arg = private.display().to_string();
        cmd!(
            sh,
            "ssh-keygen -q -t ed25519 -N '' -C yinz-remote-pane-test -f {private_arg}"
        )
        .run()
        .context("failed to generate an ssh keypair. Is ssh-keygen installed?")?;
        std::fs::copy(private.with_extension("pub"), &public)
            .with_context(|| format!("failed to publish the public key to {}", public.display()))?;
    }
    set_private_mode(&private)?;

    // `StrictHostKeyChecking no` and a throwaway known_hosts: the container is
    // rebuilt with fresh host keys whenever the image changes, and with
    // `BatchMode=yes` a host-key prompt is not a prompt, it is a failure.
    let config = format!(
        "Host {host}\n    \
             HostName 127.0.0.1\n    \
             Port {port}\n    \
             User test\n    \
             IdentityFile {identity}\n    \
             IdentitiesOnly yes\n    \
             StrictHostKeyChecking no\n    \
             UserKnownHostsFile /dev/null\n    \
             LogLevel ERROR\n",
        host = HOST_ALIAS,
        port = SSH_PORT,
        identity = private.display(),
    );
    let config_path = dir.join("ssh_config");
    std::fs::write(&config_path, config)
        .with_context(|| format!("failed to write {}", config_path.display()))?;
    set_private_mode(&config_path)?;

    // Absolute, and resolved now: the shim is itself named `ssh` and will be
    // first on the PATH, so anything less would find itself.
    let real_ssh = which::which("ssh").context("could not find an ssh binary on the PATH")?;
    let shim = bin.join("ssh");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\n\
             # Generated by `cargo x remote-test --build`. Puts the test's ssh\n\
             # config in front of the code under test, which runs a bare `ssh`.\n\
             exec {real} -F {config} \"$@\"\n",
            real = real_ssh.display(),
            config = config_path.display(),
        ),
    )
    .with_context(|| format!("failed to write {}", shim.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755))
            .with_context(|| format!("failed to chmod {}", shim.display()))?;
    }
    Ok(())
}

/// The ssh destination the tests pass to `--remote-host`. An alias rather than
/// a `user@host`, because resolving one is part of what is being tested.
pub const HOST_ALIAS: &str = "yinz-remote-pane";

fn set_private_mode(path: &Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // ssh refuses to use a private key others can read, and says so in a way
        // that looks like an authentication failure.
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to chmod {}", path.display()))?;
    }
    Ok(())
}

fn wait_for_sshd() -> anyhow::Result<()> {
    let deadline = Instant::now() + SSHD_READY_TIMEOUT;
    loop {
        let last_error = match TcpStream::connect(("127.0.0.1", SSH_PORT)) {
            Ok(_) => return Ok(()),
            Err(e) => e,
        };
        if Instant::now() >= deadline {
            return Err(anyhow::anyhow!(
                "nothing accepted a connection on 127.0.0.1:{SSH_PORT} within \
                 {SSHD_READY_TIMEOUT:?}: {last_error}"
            ));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
#[path = "unit/remote_test.rs"]
mod tests;
