mod startup;
pub(super) const PRIVATE: &[&str] = &[
    "worker::client::tests::worker_send_deadline_kills_a_child_with_a_full_input_pipe",
    "worker::client::tests::worker_send_cancellation_releases_a_full_input_pipe",
    "worker::client::tests::worker_transports_large_requests_and_host_replies_after_forced_backpressure",
    "worker::client::tests::worker_control_eof_exits_during_pending_host_reply",
    "worker::client::tests::worker_early_setup_unwind_reaps_owned_child",
    "worker::client::tests::worker_rescues_blocked_native_wait",
    "worker::client::tests::worker_native_guard_rejects_unverified_or_terminal_child",
    "worker::client::tests::worker_startup_pending",
    "worker::client::tests::worker_startup_revoked",
    "worker::client::tests::worker_startup_exec_revoked",
    "worker::client::tests::worker_startup_promotion_queued",
    "worker::client::tests::worker_startup_exec_queued",
    "worker::client::tests::worker_startup_refused",
    "worker::client::tests::worker_startup_short_publication",
    "worker::client::tests::worker_startup_short_ack",
    "worker::client::tests::worker_startup_short_promotion_grant",
    "worker::client::tests::worker_startup_short_exec_grant",
    "worker::client::tests::worker_startup_exec_enoent",
    "worker::client::tests::worker_startup_witness_closed",
    "worker::client::tests::worker_startup_before_ready",
    "worker::client::tests::worker_startup_unpublished",
    "worker::client::tests::worker_startup_report_stop",
    "worker::client::tests::worker_startup_report_unwind",
    "worker::client::tests::worker_startup_late_child",
];
pub(super) const ORDINARY: &[&str] = &[
    "worker::client::tests::worker_confined_large_invoke_and_host_reply_round_trip",
    "worker::client::tests::worker_call_cap_rejection_is_unsent_and_preserves_pid",
    "worker::client::tests::worker_host_reply_cap_rejection_sends_only_small_fallback",
    "worker::client::tests::worker_host_reply_fallback_reserve_failure_retires_owned_child",
    "worker::tests::oversized_finished_render_falls_back_and_preserves_worker",
    "worker::server::tests::finished_fallback_failures_exit_worker_loop",
    "binary_tests::large_git_reply_inbound_aggregate_boundary",
    "worker::tests::history_worker_releases_transcripts_between_refreshes",
    "worker::tests::large_image_frames_fit_transport_and_keep_the_worker_healthy",
];

use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{
    env,
    ffi::OsString,
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};
use toml::Value as Toml;

const VERSION: &str = "0.9.148";
const GROUP: &str = "steel-native";
const TIMED: &str = "YINZ_STEEL_TIMED_CASE";

fn keys(value: &Toml, allowed: &[&str]) -> bool {
    value
        .as_table()
        .is_some_and(|table| table.keys().all(|k| allowed.contains(&k.as_str())))
}

// Nextest resolves fields independently, first match wins. Require complete,
// unqualified leading rules so later platform/default overlaps cannot supply
// a field. Refuse additions affecting global limits or execution semantics.
pub(super) fn roster(source: &str) -> Result<()> {
    let config: Toml = toml::from_str(source).context("parse Nextest unit policy")?;
    ensure!(
        keys(&config, &["profile", "test-groups"]),
        "unsupported global keys"
    );
    let group = config
        .get("test-groups")
        .and_then(|g| g.get(GROUP))
        .context("missing Steel group")?;
    ensure!(
        keys(group, &["max-threads"])
            && group.get("max-threads").and_then(Toml::as_integer) == Some(1),
        "Steel group capacity"
    );
    let profiles = config.get("profile").context("missing profiles")?;
    for profile in ["unit", "default"] {
        let table = profiles.get(profile).context("missing profile")?;
        ensure!(
            keys(table, &["fail-fast", "slow-timeout", "overrides"])
                && table.get("fail-fast").and_then(Toml::as_bool) == Some(false),
            "unsupported profile {profile}"
        );
        let rules = table
            .get("overrides")
            .and_then(Toml::as_array)
            .context("missing overrides")?;
        if profile == "unit" {
            ensure!(rules.len() >= 2, "missing Steel overrides");
            for (i, names) in [PRIVATE, ORDINARY].iter().enumerate() {
                let rule = &rules[i];
                let cases = names
                    .iter()
                    .map(|n| format!("test(={n})"))
                    .collect::<Vec<_>>()
                    .join(" |\n    ");
                let expected = format!(
                    "package(=yinz-steel) & kind(lib) & binary(=yinz_steel) & (\n    {cases}\n)"
                );
                let filter = rule
                    .get("filter")
                    .and_then(Toml::as_str)
                    .context("missing Steel filter")?;
                ensure!(filter.trim() == expected, "Steel override {} filter", i + 1);
                let timeout = rule.get("slow-timeout").context("missing timeout")?;
                ensure!(
                    keys(
                        rule,
                        &[
                            "filter",
                            "threads-required",
                            "priority",
                            "slow-timeout",
                            "test-group"
                        ]
                    ) && rule.get("threads-required").and_then(Toml::as_str)
                        == Some("num-test-threads")
                        && rule.get("priority").and_then(Toml::as_integer) == Some(100)
                        && rule.get("test-group").and_then(Toml::as_str)
                            == (i == 0).then_some(GROUP)
                        && keys(timeout, &["period", "terminate-after"])
                        && timeout.get("period").and_then(Toml::as_str) == Some("15s")
                        && timeout.get("terminate-after").and_then(Toml::as_integer) == Some(4),
                    "Steel override {} settings",
                    i + 1
                );
            }
        }
        for rule in rules.iter().skip(if profile == "unit" { 2 } else { 0 }) {
            ensure!(
                keys(
                    rule,
                    &[
                        "filter",
                        "platform",
                        "slow-timeout",
                        "threads-required",
                        "priority",
                        "test-group"
                    ]
                ),
                "unsupported override"
            );
            if let Some(g) = rule.get("test-group") {
                let filter = rule
                    .get("filter")
                    .and_then(Toml::as_str)
                    .context("group filter")?;
                let disjoint = match g.as_str() {
                    Some("protocol-large") => profile == "unit"
                        && filter == "package(=yinz-plugin-protocol) & test(/^(legacy_wire_tests|encode_tests|event_tests|reply_tests)::large_/)",
                    Some(name) if name != GROUP => matches!(filter,
                            "binary(yinz) & test(/^live_update::tests::client_update_real::native::/)" |
                            "binary(yinz) & test(/^live_update::tests::client_update_real::(native_restart|restart_desktop)::/)" |
                            "binary(yinz) & test(/^live_update::tests::client_update_real::/)"),
                    _ => false,
                };
                ensure!(disjoint, "ambiguous group");
            }
        }
    }
    Ok(())
}

fn check_args(args: &[OsString]) -> Result<()> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let text = arg.to_str().context("Retry with UTF-8 unit arguments")?;
        if !text.starts_with('-') {
            continue;
        }
        if text
            .strip_prefix("-j")
            .is_some_and(|jobs| jobs.parse::<usize>().is_ok_and(|j| j > 0))
        {
            continue;
        }
        let (key, value) = text
            .split_once('=')
            .map_or((text, None), |(k, v)| (k, Some(v)));
        if super::BOOLEAN_FLAGS.contains(&key)
            && !matches!(key, "--release" | "--no-run")
            && value.is_none()
        {
            continue;
        }
        if matches!(
            key,
            "-p" | "--package"
                | "--exclude"
                | "--bin"
                | "--test"
                | "--features"
                | "-F"
                | "-E"
                | "--filterset"
                | "--filter-expr"
                | "-j"
                | "--test-threads"
                | "--jobs"
                | "--build-jobs"
                | "--run-ignored"
                | "--retries"
                | "--no-tests"
                | "--user-config-file"
                | "--status-level"
                | "--final-status-level"
                | "--color"
                | "--show-progress"
                | "--success-output"
                | "--failure-output"
        ) {
            let v = value
                .or_else(|| args.next()?.to_str())
                .filter(|v| !v.is_empty() && !v.starts_with('-'))
                .with_context(|| format!("Supply a value for {key}"))?;
            ensure!(
                key != "--user-config-file" || v == "none",
                "Retry with --user-config-file none"
            );
            ensure!(key != "--retries" || v == "0", "Retry with --retries 0");
        } else {
            anyhow::bail!("Remove the unsupported unit option {key:?} and retry");
        }
    }
    Ok(())
}

fn safe_env(key: &str) -> bool {
    (!key.starts_with("NEXTEST")
        || matches!(
            key,
            "NEXTEST_TEST_THREADS"
                | "NEXTEST_SHOW_PROGRESS"
                | "NEXTEST_STATUS_LEVEL"
                | "NEXTEST_SUCCESS_OUTPUT"
                | "NEXTEST_FAILURE_OUTPUT"
        ))
        && !matches!(
            key,
            "CARGO_BUILD_TARGET"
                | "CARGO_TARGET_DIR"
                | "CARGO_BUILD_TARGET_DIR"
                | "CARGO_BUILD_BUILD_DIR"
                | "CARGO_ALIAS_NEXTEST"
                | "RUSTC_WRAPPER"
                | "RUSTC_WORKSPACE_WRAPPER"
        )
        && !(key.starts_with("CARGO_TARGET_") && key.ends_with("_RUNNER"))
}

pub(super) fn check_env(keys: impl Iterator<Item = OsString>) -> Result<()> {
    for key in keys {
        let key = key.to_string_lossy();
        ensure!(
            safe_env(&key),
            "Run `unset {key}` and retry, even if its value matches the command line"
        );
    }
    Ok(())
}

pub(super) fn native_config(root: &Path) -> Result<()> {
    let mut dirs = root
        .ancestors()
        .map(|p| p.join(".cargo"))
        .collect::<Vec<_>>();
    if let Some(home) = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|p| p.join(".cargo")))
    {
        dirs.push(home);
    }
    for dir in dirs {
        for path in [dir.join("config"), dir.join("config.toml")] {
            if path.try_exists().is_ok_and(|v| !v) {
                continue;
            }
            let text = fs::read_to_string(&path)
                .with_context(|| format!("Check read access to Cargo config {path:?}"))?;
            let config = toml::from_str::<Toml>(&text)
                .map_err(|_| anyhow::anyhow!("Fix invalid TOML in Cargo config {path:?}"))?;
            for key in [
                "include",
                "env",
                "alias.nextest",
                "build.target",
                "build.build-dir",
                "build.target-dir",
            ] {
                if let Some(value) = key.split('.').try_fold(&config, |t, k| t.get(k))
                    && !(key == "build.target-dir" && value.as_str() == Some("target"))
                {
                    anyhow::bail!("Retry without the {key} override in Cargo config {path:?}");
                }
            }
            if let Some((target, _)) = config
                .get("target")
                .and_then(Toml::as_table)
                .and_then(|t| t.iter().find(|(_, v)| v.get("runner").is_some()))
            {
                anyhow::bail!("Retry without target.{target:?}.runner in Cargo config {path:?}");
            }
        }
    }
    Ok(())
}

// Leave ordinary invocations alone when user configuration is in play.
// Exact verification explicitly selects "none" and never reads that file.
fn check_user_config(args: &[OsString]) -> Result<()> {
    if args
        .windows(2)
        .any(|pair| pair == ["--user-config-file", "none"])
        || args.iter().any(|arg| arg == "--user-config-file=none")
    {
        return Ok(());
    }
    let home =
        env::home_dir().context("Cannot locate user config. Retry with --user-config-file none")?;
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    for file in [
        config.join("nextest/config.toml"),
        home.join("Library/Application Support/nextest/config.toml"),
    ] {
        ensure!(
            file.try_exists().is_ok_and(|present| !present),
            "Nextest user config {file:?} is present or inaccessible. Retry with --user-config-file none"
        );
    }
    Ok(())
}

fn snapshot(root: &Path, run: &Path, version: &str, args: &[OsString]) -> Result<PathBuf> {
    ensure!(
        version
            .split_whitespace()
            .take(2)
            .eq(["cargo-nextest", VERSION]),
        "The version probe reported {:?}. Retry with cargo-nextest {VERSION}",
        version.lines().next().unwrap_or("no version")
    );
    check_args(args)?;
    ensure!(
        root == Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
            && root.canonicalize().context("resolve checkout")? == root
            && root
                .join("target")
                .symlink_metadata()
                .is_ok_and(|m| m.is_dir()),
        "Retry from the canonical workspace root with a real worktree-local target directory (checked {root:?})"
    );
    native_config(root)?;
    let source = root.join(".config/nextest.toml");
    ensure!(
        source.symlink_metadata().is_ok_and(|m| m.is_file()),
        "Restore the regular workspace Nextest policy file {source:?}"
    );
    let text =
        fs::read_to_string(&source).with_context(|| format!("Check read access to {source:?}"))?;
    roster(&text).with_context(|| format!("Check the Steel rules in {source:?}"))?;
    let path = run.join("unit.toml");
    let mut file = fs::File::create_new(&path).context("create unit policy")?;
    std::io::Write::write_all(&mut file, text.as_bytes()).context("save unit policy")?;
    let mut permissions = file
        .metadata()
        .context("read policy permissions")?
        .permissions();
    permissions.set_readonly(true);
    file.set_permissions(permissions)
        .context("freeze unit policy")?;
    Ok(path)
}

pub(super) fn configure(
    mut cmd: xshell::Cmd<'_>,
    root: &Path,
    run: &Path,
    version: Option<&str>,
    args: &[OsString],
    environment: Result<()>,
) -> (Command, Result<PathBuf>) {
    let snapshot = version
        .with_context(|| {
            format!("Cargo fallback cannot qualify Steel tests. Install cargo-nextest {VERSION} and retry")
        })
        .and_then(|v| {
            environment?;
            snapshot(root, run, v, args)
        });
    cmd = cmd
        .env_remove("YINZ_STEEL_CONFIG")
        .env_remove("YINZ_STEEL_REFUSAL");
    cmd = match &snapshot {
        Ok(path) => cmd
            .arg("--config-file")
            .arg(path)
            .env("YINZ_STEEL_CONFIG", path)
            .env("YINZ_STEEL_UNIT", "qualified"),
        Err(error) => {
            // Only the affected tests need this diagnostic. Forwarding an ordinary
            // invocation must still work even with a very large error message.
            let reason: String = format!("{error:#}").chars().take(1024).collect();
            cmd.env("YINZ_STEEL_REFUSAL", reason).env(
                "YINZ_STEEL_UNIT",
                if version.is_some() {
                    "unqualified"
                } else {
                    "fallback"
                },
            )
        },
    };
    (cmd.args(args).into(), snapshot)
}

pub(super) fn timed_args(case: &str) -> Vec<OsString> {
    let filter = format!("package(=yinz-steel) & binary(=yinz_steel) & test(={case})");
    [
        "--locked",
        "--offline",
        "-p",
        "yinz-steel",
        "--lib",
        "-E",
        &filter,
        "--user-config-file",
        "none",
        "--run-ignored",
        "default",
        "-j",
        "1",
        "--no-tests",
        "fail",
        "--retries",
        "0",
        "--success-output",
        "immediate",
        "--status-level",
        "pass",
        "--final-status-level",
        "none",
        "--color",
        "never",
        "--show-progress",
        "none",
    ]
    .map(OsString::from)
    .into()
}

pub(super) fn execute(
    cmd: xshell::Cmd<'_>,
    run: &Path,
    version: Option<&str>,
    args: &[OsString],
) -> Result<()> {
    let environment =
        check_env(env::vars_os().map(|(key, _)| key)).and_then(|()| check_user_config(args));
    let (mut command, snapshot) =
        configure(cmd, &crate::project_root(), run, version, args, environment);
    let timed = env::var_os(TIMED);
    let trace = || {
        eprintln!(
            "$ {} {}",
            command.get_program().to_string_lossy(),
            command
                .get_args()
                .map(|a| a.to_string_lossy())
                .collect::<Vec<_>>()
                .join(" ")
        )
    };
    let Some(case) = timed else {
        trace();
        ensure!(
            command.status().context("run unit tests")?.success(),
            "unit tests failed"
        );
        return Ok(());
    };
    let path = snapshot.context("timed Steel run refused before launch")?;
    let case = case.to_str().context("use a UTF-8 YINZ_STEEL_TIMED_CASE")?;
    ensure!(
        PRIVATE.contains(&case) || case == ORDINARY[0],
        "set {TIMED} to a supported full test name from docs/PLUGIN_RUNNERS.md"
    );
    let expected = timed_args(case);
    if args != expected {
        let i = args
            .iter()
            .zip(&expected)
            .take_while(|(a, b)| a == b)
            .count();
        let argument = |args: &[OsString]| match args.get(i) {
            Some(arg) => format!("{arg:?}"),
            None => "end of arguments".to_owned(),
        };
        anyhow::bail!(
            "timed Steel argument {} expected {}, got {}. Retry with the exact recipe in docs/PLUGIN_RUNNERS.md",
            i + 1, argument(&expected), argument(args)
        );
    }
    let log = run.join("steel.log");
    let output = fs::File::create_new(&log).context("create timed output")?;
    trace();
    let status = command
        .stderr(output.try_clone().context("duplicate timed output")?)
        .stdout(output)
        .status()
        .context("run timed Steel test")?;
    let mut text = String::new();
    const LIMIT: u64 = 4 * 1024 * 1024;
    fs::File::open(log)
        .context("open timed output")?
        .take(LIMIT + 1)
        .read_to_string(&mut text)
        .context("read timed output")?;
    eprint!("{text}");
    ensure!(
        status.success() && text.len() <= LIMIT as usize,
        "timed Steel test {status} or oversized output"
    );
    verdict(&text, case, &path)
}

const SECOND: u64 = 1_000_000_000;
fn phases(row: &Value, case: &str, index: usize, elapsed: u64, path: &Path) -> Result<()> {
    let phase = |key: &str, limit: u64| -> Result<u64> {
        let ns = row["phases"][key]
            .as_u64()
            .with_context(|| format!("missing {key}"))?;
        ensure!(ns <= limit * SECOND && ns <= elapsed, "late {key}");
        Ok(ns)
    };
    let ready = phase("ready", 10)?;
    ensure!(
        row["pid"]
            .as_i64()
            .is_some_and(|p| (2..=i32::MAX as i64).contains(&p)),
        "bad pid"
    );
    let main = case == ORDINARY[0];
    let large = main || case == PRIVATE[2];
    let mut at = ready;
    if !main {
        let guard = case == PRIVATE[6];
        let refused = guard && index < 2;
        let enrollment = phase(if refused { "refused" } else { "enrolled" }, 10)?;
        at = phase("published", 10)?;
        ensure!(ready <= enrollment && enrollment <= at, "enrollment order");
        let wait = if case == PRIVATE[3] || guard && index == 0 {
            "WNOHANG:36"
        } else if guard && index == 1 {
            "WNOHANG:38"
        } else if case == PRIVATE[5] {
            "wait:37"
        } else {
            "wait:SIGKILL"
        };
        ensure!(
            row["owner"] == "Process"
                && row["wait"] == wait
                && row["echild"] == true
                && row["helpers"] == "joined",
            "missing exact owner cleanup"
        );
    }
    if PRIVATE[..3].contains(&case) {
        let pressure = phase("pressure", 35)?;
        ensure!(at <= pressure, "early pressure");
        at = pressure;
    }
    if large {
        for name in ["echo", "callback", "bytes9437184", "reuse"] {
            let next = phase(name, 35)?;
            ensure!(at <= next, "large exchange order");
            at = next;
        }
    }
    if main {
        let generation = path.parent().context("run directory")?.join("worker/yinz");
        ensure!(
            row["generation"]
                .as_str()
                .is_some_and(|s| Path::new(s) == generation)
                && at <= phase("cleanup", 48)?,
            "missing confined worker"
        );
        return Ok(());
    }
    let reaped = phase(
        "reaped",
        if PRIVATE[..2].contains(&case) || case == PRIVATE[4] {
            35
        } else {
            45
        },
    )?;
    ensure!(at <= reaped, "early reap");
    let mut last = reaped;
    if PRIVATE[..2].contains(&case) {
        last = phase("result", 35)?;
    }
    if case == PRIVATE[4] {
        last = phase("unwind", 35)?;
    }
    if case == PRIVATE[5] {
        let retry = phase("retry", 35)?;
        let rescue = phase("rescue", 35)?;
        let ack = phase("ack", 35)?;
        let waiting = phase("waiting", 35)?;
        ensure!(
            at <= waiting
                && waiting <= retry
                && retry <= rescue
                && rescue <= ack
                && rescue <= reaped,
            "rescue order"
        );
        last = ack.max(reaped);
    }
    if case == PRIVATE[3] {
        let opened = phase("opened", 35)?;
        let host = phase("host", 35)?;
        let pending = phase("pending", 35)?;
        let close = phase("close", 35)?;
        let terminal = phase("terminal", 40)?;
        let release = phase("release", 45)?;
        last = phase("exit_error", 48)?;
        ensure!(
            at <= opened
                && opened <= host.min(pending)
                && host.max(pending) <= close
                && close <= terminal
                && terminal <= reaped
                && reaped <= release
                && release <= last,
            "callback EOF order"
        );
    }
    ensure!(
        reaped <= last && last <= phase("joined", 48)?,
        "owner completion order"
    );
    Ok(())
}

pub(super) fn verdict(text: &str, case: &str, path: &Path) -> Result<()> {
    fn one<'a>(text: &'a str, prefix: &str) -> Result<&'a str> {
        let mut lines = text.lines().filter_map(|l| l.trim().strip_prefix(prefix));
        let value = lines.next().with_context(|| format!("missing {prefix}"))?;
        ensure!(lines.next().is_none(), "duplicate {prefix}");
        Ok(value)
    }
    let startup = PRIVATE[7..].contains(&case);
    let prefix = if startup { "STEEL556 " } else { "STEEL531 " };
    ensure!(
        text.matches("STEEL531").count() + text.matches("STEEL556").count() == 1,
        "ambiguous Steel record"
    );
    let raw = one(text, prefix)?;
    let record: Value = serde_json::from_str(raw).context("parse Steel record")?;
    if startup {
        // The producer emits compact Value JSON. Round-tripping also
        // excludes duplicate object members at any depth.
        let canonical = serde_json::to_string(&record).context("serialize Steel startup record")?;
        ensure!(canonical == raw, "noncanonical startup record");
    }
    let run = one(text, "Nextest run ID ")?
        .strip_suffix(" with nextest profile: unit")
        .context("unit profile")?;
    ensure!(
        run.len() == 36
            && run
                .bytes()
                .enumerate()
                .all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) {
                    c == b'-'
                } else {
                    c.is_ascii_hexdigit()
                })
            && record["run"] == run
            && record["case"] == case
            && record["config"] == path.to_str().context("config path")?,
        "Steel run mismatch"
    );
    let private = PRIVATE.contains(&case);
    ensure!(
        (private || case == ORDINARY[0])
            && record["group"] == if private { GROUP } else { "@global" }
            && record["image"].as_array().is_some_and(|a| a.len() == 3
                && a.iter().all(Value::is_u64)
                && a.iter().any(|n| n != 0)),
        "Steel launch evidence"
    );
    let elapsed = record["ns"].as_u64().context("native time")?;
    ensure!(elapsed > 0 && elapsed <= 54 * SECOND, "native envelope");
    if startup {
        startup::validate(&record, case)?;
    } else {
        let rows = record["rows"].as_array().context("fixture results")?;
        ensure!(
            rows.len() == if case == PRIVATE[6] { 3 } else { 1 },
            "wrong fixture count"
        );
        let mut previous = 0;
        for (i, row) in rows.iter().enumerate() {
            phases(row, case, i, elapsed, path)?;
            if case == PRIVATE[6] {
                let joined = row["phases"]["joined"]
                    .as_u64()
                    .context("missing guard completion")?;
                ensure!(
                    previous <= row["phases"]["ready"].as_u64().context("guard Ready")?
                        && joined <= 10 * SECOND,
                    "guard subcase order"
                );
                previous = joined;
            }
        }
    }
    let start = one(text, "Starting ")?;
    let summary = one(text, "Summary ")?;
    if !startup {
        ensure!(
            start.starts_with("1 test across 1 binary")
                && summary.split_once(']').is_some_and(
                    |(_, s)| s.trim().split(',').next() == Some("1 test run: 1 passed")
                ),
            "expected one pass"
        );
    }
    ensure!(
        !text.lines().any(|l| {
            let l = l.trim_start();
            l.starts_with("RETRY ") || l.starts_with("TRY ") || l.starts_with("FLAKY ")
        }),
        "multiple attempts"
    );
    let mut slow = false;
    if startup {
        let (seconds, counts) = summary
            .strip_prefix('[')
            .context("startup summary time")?
            .split_once("s] 1 test run: 1 passed")
            .context("startup summary")?;
        // Every startup case can cross the first slow period during cleanup.
        let annotated = counts.strip_prefix(" (1 slow)");
        slow = annotated.is_some();
        let counts = annotated.unwrap_or(counts);
        let skipped = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let extra = start
            .strip_prefix("1 test across 1 binary")
            .context("single binary")?;
        ensure!(
            (extra.is_empty() && counts.is_empty())
                || extra
                    .strip_prefix(" (")
                    .and_then(|x| x.strip_suffix(" tests skipped)"))
                    .is_some_and(|n| skipped(n) && counts == format!(", {n} skipped")),
            "ambiguous startup counts"
        );
        ensure!(
            seconds
                .trim()
                .split_once('.')
                .is_some_and(|(a, b)| skipped(a) && skipped(b) && b.len() == 3),
            "summary time"
        );
        let mut lines = text.lines().map(str::trim);
        for key in [
            "Nextest run ID ",
            "Starting ",
            "PASS [",
            "STEEL556 ",
            "Summary [",
        ] {
            ensure!(
                lines.any(|l| l.starts_with(key)),
                "startup output order {key}"
            );
        }
    }
    let pass = one(text, "PASS [")?
        .strip_suffix(&format!("s] yinz-steel {case}"))
        .context("matching Nextest PASS")?
        .trim();
    let (secs, millis) = pass.split_once('.').context("Nextest elapsed")?;
    ensure!(
        secs.len() <= 2
            && millis.len() == 3
            && secs
                .bytes()
                .chain(millis.bytes())
                .all(|b| b.is_ascii_digit()),
        "elapsed precision"
    );
    let runner = secs.parse::<u64>().context("PASS seconds")? * SECOND
        + millis.parse::<u64>().context("PASS milliseconds")? * 1_000_000;
    ensure!(!slow || runner >= 15 * SECOND, "premature slow annotation");
    // Charge the full printed millisecond against both ceilings.
    let upper = runner + 1_000_000;
    ensure!(
        upper >= elapsed && upper < 60 * SECOND && upper - elapsed <= 6 * SECOND,
        "runner={runner} native={elapsed} ns outside budget"
    );
    println!("Steel PASS {case} rule={} group={} weight=num-test-threads priority=100 timeout=15s x 4 fail, runner {runner} - native {elapsed} = {} ns (upper overhead {} ns)",if private{1}else{2},record["group"],runner as i64-elapsed as i64,upper-elapsed);
    Ok(())
}
