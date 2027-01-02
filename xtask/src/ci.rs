//! Tasks related to yinz CI
use crate::{
    build,
    flags::{self, BuildRelease, Check, CiCmd, Cross, E2e},
};
use anyhow::Context;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};
use xshell::{cmd, Shell};

pub fn main(sh: &Shell, flags: flags::Ci) -> anyhow::Result<()> {
    let err_context = "failed to run CI task";

    match flags.subcommand {
        CiCmd::Check(Check {}) => check(sh),
        CiCmd::Packages(_) => crate::metadata::check_packages(sh),
        CiCmd::Regressions(flags) => crate::regressions::verify(sh, flags.run),
        CiCmd::Miri(_) => miri(sh),
        CiCmd::PreviousRelease(flags) => previous_release(sh, flags),
        CiCmd::E2e(E2e {
            build: false,
            test: false,
            ..
        }) => Err(anyhow::anyhow!(
            "either '--build' or '--test' must be provided!"
        )),
        CiCmd::E2e(E2e {
            build: true,
            test: true,
            ..
        }) => Err(anyhow::anyhow!(
            "flags '--build' and '--test' are mutually exclusive!"
        )),
        CiCmd::E2e(E2e {
            build: true,
            test: false,
            ..
        }) => e2e_build(sh),
        CiCmd::E2e(E2e {
            build: false,
            test: true,
            args,
        }) => e2e_test(sh, args),
        CiCmd::Cross(Cross { triple }) => cross_compile(sh, &triple),
        CiCmd::BuildRelease(BuildRelease {}) => build_release(sh),
    }
    .context(err_context)
}

// Cargo test can replace target/release/yinz with a build that enables test
// features. Run every current-version peer from the packaged generation.
fn retain_release<'a>(
    sh: &'a Shell,
    run: &crate::test_run::TestRun,
    target: &Path,
) -> anyhow::Result<xshell::PushEnv<'a>> {
    let binary = target.join("release/yinz");
    let worker = run.retain_worker(&binary, false).with_context(|| {
        format!(
            "retain {} for compatibility tests (run cargo x build --release first)",
            binary.display()
        )
    })?;
    Ok(sh.push_env("YINZ_TEST_WORKER_GENERATION", worker))
}

fn previous_release(sh: &Shell, flags: flags::PreviousRelease) -> anyhow::Result<()> {
    anyhow::ensure!(
        !(flags.remote && flags.release),
        "the SSH fixture selects its own build profile"
    );
    let _pd = sh.push_dir(crate::project_root());
    let directory = tempfile::Builder::new()
        .prefix("previous-release-")
        .tempdir_in(crate::target_dir())
        .context("create a temporary directory for the previous release")?;
    let binary = directory.path().join("yinz");
    let mut download = cmd!(sh, "python3 scripts/release/previous.py {binary}");
    if flags.remote {
        download = download.arg("--remote");
    }
    download
        .run()
        .context("download and verify the previous release with gh")?;
    let _token = sh.push_env("GH_TOKEN", "");
    let _github_token = sh.push_env("GITHUB_TOKEN", "");
    let _binary = sh.push_env("YINZ_PREVIOUS_RELEASE", &binary);
    if flags.remote {
        // The Debian guest can have a different uid from the host. Allow
        // search on this disposable directory containing only a public binary.
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o711))
            .context("grant the SSH fixture access to the previous release")?;
        return crate::remote_test::main(
            sh,
            flags::RemoteTest {
                args: vec!["--exact".into(), crate::remote_test::PREVIOUS_BROKER.into()],
                build: false,
                clean: false,
                native: false,
                test: true,
                update_fixtures: false,
            },
        );
    }
    let run = crate::test_run::TestRun::new()?;
    let _cache_root = sh.push_env(crate::owned_dir::TEST_CACHE_ROOT_ENV, run.path());
    crate::test_run::private_creation_mask();
    let cargo = crate::cargo()?;
    let _generation = flags
        .release
        .then(|| retain_release(sh, &run, &crate::target_dir()))
        .transpose()?;
    let profile = if flags.release { "release" } else { "dev" };
    const SUITE: &str = "session_update_real::previous_release::";
    run_ignored_suite(
        "previous release",
        vec![SUITE.into()],
        |args| cmd!(sh, "{cargo} test --locked -p yinz --test session_recreation --profile {profile} -- --ignored --test-threads 1").args(args),
        |name| name.starts_with(SUITE),
        &[
            "previous_release_interactive_clients_and_servers_interoperate_both_directions",
            "previous_release_bootstraps_enforce_contracts_and_new_bootstrap_accepts_legacy_clients",
            "previous_release_live_session_transfers_to_current_server_with_terminals_intact",
            "previous_release_supervisor_adopts_without_restarting_command_and_refuses_wrong_contract",
        ],
    )
}

fn e2e_build(sh: &Shell) -> anyhow::Result<()> {
    let err_context = "failed to build E2E binary";

    let project_root = crate::project_root();
    let data_dir = crate::target_dir().join("e2e-data");
    sh.remove_path(&data_dir)
        .and_then(|_| sh.create_dir(&data_dir))
        .context(err_context)?;

    yinz_runtime::builtin_generation::install(&data_dir)?;
    let _pd = sh.push_dir(project_root);
    let binary = build_linux_release(sh).context(err_context)?;
    link_e2e_binary(&binary).context(err_context)
}

/// Keep the path used in E2E snapshots stable across architectures.
fn link_e2e_binary(binary: &Path) -> anyhow::Result<()> {
    let link = crate::target_dir().join("yinz");
    match std::fs::remove_file(&link) {
        Ok(()) => {},
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
        Err(e) => return Err(e).with_context(|| format!("failed to remove {}", link.display())),
    }
    std::os::unix::fs::symlink(binary, &link)
        .with_context(|| format!("failed to link {} -> {}", link.display(), binary.display()))
}

pub(super) fn linux_target(arch: &str) -> anyhow::Result<&'static str> {
    match arch {
        "x86_64" => Ok("x86_64-unknown-linux-gnu"),
        "aarch64" => Ok("aarch64-unknown-linux-gnu"),
        _ => anyhow::bail!("the Debian test builder does not support {arch}"),
    }
}

/// Build in the same Debian release as the test guests, including on macOS.
/// Return the artifact path relative to target/ for all three test suites.
pub fn build_linux_release(sh: &Shell) -> anyhow::Result<PathBuf> {
    let target = linux_target(std::env::consts::ARCH)?;
    let platform = if std::env::consts::ARCH == "aarch64" {
        "linux/arm64"
    } else {
        "linux/amd64"
    };
    let project = crate::project_root()
        .canonicalize()
        .context("failed to resolve checkout")?;
    let _pd = sh.push_dir(&project);
    let target_dir = crate::target_dir();
    sh.create_dir(&target_dir)
        .context("failed to create target directory")?;
    let target_dir = target_dir
        .canonicalize()
        .context("failed to resolve target directory")?;
    let cache = target_dir.join("linux-build");
    sh.create_dir(cache.join("home"))
        .context("failed to create builder home")?;
    sh.create_dir(cache.join("cargo"))
        .context("failed to create builder Cargo cache")?;
    let project_mount = format!("{}:{}", project.display(), project.display());
    // Mount at its real path as well: target/ may be an absolute or relative symlink.
    let target_mount = format!("{}:{}", target_dir.display(), target_dir.display());
    let home = format!("HOME={}", cache.join("home").display());
    let cargo_home = format!("CARGO_HOME={}", cache.join("cargo").display());
    let user = format!("{}:{}", nix::unistd::getuid(), nix::unistd::getgid());
    let image = "yinz-test-builder:trixie-slim";
    cmd!(
        sh,
        "docker build --platform {platform} -t {image} -f docker/linux-builder.Dockerfile docker"
    )
    .run()
    .context("failed to build the Debian test builder; Docker is required")?;
    let binary = Path::new(target).join("release/yinz");
    let executable = target_dir.join(&binary);
    // Whole-program LTO exhausts an 8 GiB Docker VM; test binaries need no link-time optimization.
    // Podman also exposes a `docker` CLI; keep its rootless mapping aligned with --user.
    cmd!(sh, "docker run --rm --platform {platform} --user {user} -v {project_mount} -v {target_mount} -w {project} -e {home} -e {cargo_home} {image} cargo build --locked --release --config profile.release.lto=false --config profile.release.codegen-units=16 --target {target} --bin yinz")
        .env("PODMAN_USERNS", "keep-id")
        .run().context("failed to build the GNU/Linux test binary in Debian")?;
    cmd!(sh, "docker run --rm --platform {platform} --user {user} -v {target_mount} {image} {executable} --version")
        .env("PODMAN_USERNS", "keep-id")
        .run().context("the built binary cannot start in Debian trixie-slim")?;
    Ok(binary)
}

#[cfg(test)]
#[path = "unit/ci.rs"]
mod tests;

/// Native release build: verifies protobufs and runs
/// `cargo build --release` without cross-compilation.
fn build_release(sh: &Shell) -> anyhow::Result<()> {
    let err_context = "failed to perform native release build";

    build::check_protos()?;

    // Build the main binary natively
    let _pd = sh.push_dir(crate::project_root());
    crate::cargo()
        .and_then(|cargo| {
            cmd!(sh, "{cargo} build --verbose --release")
                .run()
                .map_err(anyhow::Error::new)
        })
        .context(err_context)
}

fn e2e_test(sh: &Shell, args: Vec<OsString>) -> anyhow::Result<()> {
    let run = crate::test_run::TestRun::new()?;
    let _cache_root = sh.push_env(crate::owned_dir::TEST_CACHE_ROOT_ENV, run.path());
    let err_context = "failed to run E2E tests";

    e2e_build(sh).context(err_context)?;
    crate::test_run::private_creation_mask();

    let _pd = sh.push_dir(crate::project_root());

    let cargo = crate::cargo()?;
    let filters = if args.is_empty() {
        vec![OsString::from("tests::e2e::")]
    } else {
        args
    };
    run_ignored_suite(
        "yinz E2E",
        filters,
        |args| {
            cmd!(
                sh,
                "{cargo} test --bin yinz --features e2e -- --ignored --nocapture --test-threads 1"
            )
            .args(args)
        },
        |name| name.starts_with("tests::e2e::"),
        &[],
    )
    .context(err_context)
}

/// Libtest succeeds for zero tests. Ask the same binary with the same selection before
/// running an opt-in suite. Filters are additive in libtest, so also check the actual names
/// before allowing a filter to run unrelated ignored helpers in the main binary.
pub(super) fn run_ignored_suite<'a>(
    suite: &str,
    args: Vec<OsString>,
    command: impl Fn(Vec<OsString>) -> xshell::Cmd<'a>,
    belongs: impl Fn(&str) -> bool,
    required: &[&str],
) -> anyhow::Result<()> {
    let mut list = args.clone();
    list.insert(0, "--list".into());
    let output = command(list)
        .read()
        .with_context(|| format!("list {suite} tests"))?;
    check_listing(&output, belongs, required)
        .with_context(|| format!("{suite} selection {args:?}"))?;
    command(args)
        .run()
        .with_context(|| format!("run {suite} tests"))
}

fn check_listing(
    output: &str,
    belongs: impl Fn(&str) -> bool,
    required: &[&str],
) -> anyhow::Result<()> {
    let names: Vec<_> = output
        .lines()
        .filter_map(|line| line.strip_suffix(": test"))
        .collect();
    anyhow::ensure!(!names.is_empty(), "no ignored tests matched");
    for name in &names {
        anyhow::ensure!(belongs(name), "test outside the suite: {name}");
    }
    for expected in required {
        anyhow::ensure!(
            names
                .iter()
                .any(|name| name.rsplit("::").next() == Some(*expected)),
            "missing required test {expected}"
        );
    }
    Ok(())
}

fn cross_compile(sh: &Shell, target: &OsString) -> anyhow::Result<()> {
    let err_context = || format!("failed to cross-compile for {target:?}");

    crate::cargo()
        .and_then(|cargo| {
            cmd!(sh, "{cargo} install cross")
                .run()
                .map_err(anyhow::Error::new)
        })
        .with_context(err_context)?;

    build::check_protos()?;

    cross()
        .and_then(|cross| {
            cmd!(sh, "{cross} build --verbose --release --target {target}")
                .run()
                .map_err(anyhow::Error::new)
        })
        .with_context(err_context)
}

fn cross() -> anyhow::Result<PathBuf> {
    match which::which("cross") {
        Ok(path) => Ok(path),
        Err(e) => {
            eprintln!("!! 'cross' wasn't found but is needed for this build step.");
            eprintln!("!! Please install it with: `cargo install cross`");
            Err(e).context("couldn't find 'cross' executable")
        },
    }
}

fn require_tool(sh: &Shell, tool: &str, minimum: (u32, u32)) -> anyhow::Result<()> {
    let hint = || format!("Install {tool} {}.{} on PATH", minimum.0, minimum.1);
    let output = cmd!(sh, "{tool} --version").read().with_context(hint)?;
    let version = output.split_whitespace().nth(1).and_then(|value| {
        let mut parts = value.split('.');
        Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
    });
    anyhow::ensure!(
        version.is_some_and(|v| v >= minimum),
        "{} (found {output})",
        hint()
    );
    Ok(())
}

fn python_tests(sh: &Shell) -> anyhow::Result<()> {
    require_tool(sh, "python3", (3, 12))?;
    cmd!(sh, "python3 -B -m scripts.check_tool_tests python")
        .run()
        .context("run Python tool tests")
}

fn deno_tests(sh: &Shell) -> anyhow::Result<()> {
    require_tool(sh, "deno", (2, 9))?;
    let directory = tempfile::tempdir().context("create Deno report directory")?;
    let report = directory.path().join("deno.xml");
    let mut passed = true;
    {
        let _extensions = sh.push_dir("extensions");
        for command in [
            cmd!(sh, "deno task check"),
            cmd!(sh, "deno task lint"),
            cmd!(sh, "deno task fmt"),
            cmd!(sh, "deno task test --junit-path={report}"),
        ] {
            if let Err(error) = command.run() {
                eprintln!("{error}");
                passed = false;
            }
        }
    }
    anyhow::ensure!(passed, "Deno tasks failed");
    require_tool(sh, "python3", (3, 11))?;
    cmd!(sh, "python3 -B -m scripts.check_tool_tests deno {report}")
        .run()
        .context("verify Deno regression inventory")
}

/// The tests that Miri can run and that reach memory through raw pointers, here or in a crate
/// that does it for us. Most of the unsafe code left calls the kernel, OpenGL or fontconfig,
/// which Miri cannot run. docs/UNSAFE.md says what covers that instead.
const MIRI_SUITES: &[(&str, &str)] = &[
    ("yinz-sys", "all()"),
    ("yinz-types", "test(structured_render)"),
];

fn miri(sh: &Shell) -> anyhow::Result<()> {
    let _root = sh.push_dir(crate::project_root());
    // The version of Miri that matches the active nightly, whatever rust-toolchain.toml selects.
    cmd!(sh, "rustup run nightly cargo miri --version")
        .quiet()
        .run()
        .context(
            "Miri needs a nightly toolchain: rustup toolchain install nightly --component miri,rust-src",
        )?;
    let mut failed = Vec::new();
    for (package, filter) in MIRI_SUITES {
        // Miri runs one thread at a time, so separate test processes are what makes it bearable.
        let suite = cmd!(
            sh,
            "rustup run nightly cargo miri nextest run --no-fail-fast -p {package} -E {filter}"
        );
        if let Err(error) = suite.run() {
            eprintln!("{error}");
            failed.push(*package);
        }
    }
    anyhow::ensure!(failed.is_empty(), "Miri failed: {}", failed.join(", "));
    Ok(())
}

/// Run every phase of the local merge gate so one failure cannot hide another.
fn check(sh: &Shell) -> anyhow::Result<()> {
    let mut failed: Vec<&str> = Vec::new();

    let boundaries = crate::metadata::check_dependency_boundaries(sh, &crate::project_root());
    if let Err(error) = &boundaries {
        eprintln!("Dependency boundaries: {error:#}");
    }
    record_phase(&mut failed, "dependency boundaries", boundaries.is_ok());
    let features = crate::integration_test::check_shared_features(sh);
    if let Err(error) = &features {
        eprintln!("Integration-test features: {error:#}");
    }
    record_phase(&mut failed, "integration-test features", features.is_ok());

    let protos = build::check_protos();
    if let Err(error) = &protos {
        eprintln!("Protobuf contracts: {error:#}");
    }
    record_phase(&mut failed, "protobuf contracts", protos.is_ok());

    let format = crate::format::format(sh, flags::Format { check: true });
    record_phase(&mut failed, "format --check", format.is_ok());
    let lint = crate::lint::lint(
        sh,
        flags::Lint {
            fix: false,
            args: vec![],
        },
    );
    if let Err(error) = &lint {
        eprintln!("Lint: {error:#}");
    }
    record_phase(&mut failed, "lint", lint.is_ok());
    let inventory = crate::regressions::verify(sh, false);
    if let Err(error) = &inventory {
        eprintln!("Regression inventory: {error:#}");
    }
    record_phase(&mut failed, "regression inventory", inventory.is_ok());

    {
        let _root = sh.push_dir(crate::project_root());
        let python = python_tests(sh);
        if let Err(error) = &python {
            eprintln!("Python tool tests: {error:#}");
        }
        record_phase(&mut failed, "python", python.is_ok());
        let deno = deno_tests(sh);
        if let Err(error) = &deno {
            eprintln!("Deno tool tests: {error:#}");
        }
        record_phase(&mut failed, "deno", deno.is_ok());
    }

    let test = crate::test::test(
        sh,
        flags::Test { args: vec![] },
        crate::test_run::TestPolicy::Check,
    );
    record_phase(&mut failed, "test", test.is_ok());

    {
        let _threads = sh.push_env("NEXTEST_TEST_THREADS", "16");
        let integration = crate::integration_test::integration_test(
            sh,
            flags::IntegrationTest {
                serial: false,
                args: vec![],
            },
            crate::test_run::TestPolicy::Check,
        );
        record_phase(&mut failed, "integration-test", integration.is_ok());
    }

    if failed.is_empty() {
        crate::status(">> All checks passed");
        println!("\n>> All checks passed");
        return Ok(());
    }
    let msg = format!(">> Failed: {}", failed.join(", "));
    crate::status(&msg);
    println!("\n{msg}");
    Err(anyhow::anyhow!("checks failed: {}", failed.join(", ")))
}

/// The line `ci check` prints when a phase finishes.
///
/// The issue lifecycle parses these lines from the merge-gate log
/// (`scripts/issue_lifecycle/git_ops.py`, `summarize_ci_log`) to record per-phase results, so a
/// phase that never reports is distinguishable from one that passed.
fn phase_marker(name: &str, passed: bool) -> String {
    let status = if passed { "passed" } else { "failed" };
    format!(">> ci phase {name}: {status}")
}

/// Report one finished phase and remember it when it failed.
fn record_phase<'a>(failed: &mut Vec<&'a str>, name: &'a str, passed: bool) {
    println!("{}", phase_marker(name, passed));
    if !passed {
        failed.push(name);
    }
}
