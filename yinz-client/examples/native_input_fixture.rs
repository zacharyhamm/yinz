//! Test-only executable for the native resume-input real-exec tests
//! (`yinz-client/src/unit/native_input_real.rs`). It is never part of the shipped yinz binary.
//!
//! Its argv dispatch mirrors `src/main.rs`: `--resume-client ...` runs the shared
//! `resume::entry` with a fixture callback instead of the production one and reports a failure
//! with the production stderr report (`resume::entry_failure_report`), and
//! `--native-resume-support` prints the shared support report. `fixture-launch <plan.json>`
//! is a launcher: it adopts a record, authorizes an attempt, probes and execs a pinned copy.
//!
//! Progress goes to stdout one line at a time, so a test can wait on the pipe. Pauses read one
//! byte from stdin directly (unbuffered), so a byte meant for the exec'd image is never consumed
//! by the launcher.

#![forbid(unsafe_code)]

use serde::Deserialize;
use std::{
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
};
use yinz_client::update::resume::{
    self, input_error, BoundRecord, Direction, NativeCallbacks, NativeInput, PinnedExecutable,
};
use yinz_runtime::RuntimePaths;
use yinz_types::{
    data::ClientId,
    update_client::{NativeClaim, NATIVE_INPUT_SUPPORT_ARG, RESUME_ARG},
};

/// Names the callback plan in the environment of every launch.
const CALLBACK_PLAN_ENV: &str = "YINZ_TEST_NATIVE_INPUT_FIXTURE";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchPlan {
    record: PathBuf,
    operation: uuid::Uuid,
    source_client: u32,
    direction: Direction,
    grant: NativeClaim,
    executable: PathBuf,
    #[serde(default)]
    pause_before_exec: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CallbackPlan {
    side_effect: PathBuf,
    action: Action,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    /// Consume, then exit 0 without retiring.
    ConsumeExit,
    /// Consume, retire after "activation", report the outcome, exit 0.
    ConsumeRetire,
    /// Consume, then die abruptly (SIGKILL) before activation, without any cleanup.
    ConsumeKill,
    /// Consume and keep the backup claim. After one stdin byte, check authority once and
    /// relinquish if it was revoked, then stay alive until stdin closes.
    HoldUntilRevoked,
    /// Keep the claims, spawn a long-lived helper and wait to be killed.
    SpawnSleepAndWait,
}

fn report(line: &str) {
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
}

/// Wait for one byte on stdin. False at EOF or on error.
fn wait_byte() -> bool {
    let mut byte = [0u8; 1];
    matches!(nix::unistd::read(std::io::stdin(), &mut byte), Ok(1))
}

fn wait_eof() {
    while wait_byte() {}
}

fn refusal(error: &anyhow::Error) -> String {
    input_error(error)
        .map_or("error", |error| error.code())
        .to_owned()
}

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let code = match args.first().and_then(|arg| arg.to_str()) {
        Some(RESUME_ARG) => resume_entry(&args[1..]),
        Some(NATIVE_INPUT_SUPPORT_ARG) => match resume::support_report(true) {
            Ok(report) => {
                println!("{report}");
                0
            },
            Err(error) => {
                eprintln!("Error: {error:#}");
                1
            },
        },
        Some("fixture-launch") if args.len() == 2 => launch(Path::new(&args[1])),
        _ => {
            eprintln!("usage: native_input_fixture --resume-client ... | fixture-launch <plan>");
            64
        },
    };
    std::process::exit(code);
}

fn resume_entry(args: &[OsString]) -> i32 {
    let result = RuntimePaths::from_process().and_then(|paths| {
        resume::entry(
            Arc::new(paths),
            args,
            Some(NativeCallbacks {
                reopen: Box::new(|_, _| anyhow::bail!("the fixture does not reopen windows")),
                admit: Box::new(|_, input| callback(input)),
            }),
        )
    });
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{}", resume::entry_failure_report(&error));
            report(&format!("refused {}", refusal(&error)));
            1
        },
    }
}

fn callback(input: NativeInput) -> anyhow::Result<i32> {
    let plan_path = std::env::var_os(CALLBACK_PLAN_ENV)
        .ok_or_else(|| anyhow::anyhow!("{CALLBACK_PLAN_ENV} is not set"))?;
    let plan: CallbackPlan = serde_json::from_slice(&std::fs::read(plan_path)?)?;
    let state: serde_json::Value = input.decode()?;
    let role = format!("{:?}", input.role()).to_lowercase();
    let (direction, sequence) = (input.attempt().direction.as_str(), input.attempt().sequence);
    // The only side effect, and only after every check passed and the state decoded.
    std::fs::write(
        &plan.side_effect,
        serde_json::to_vec(&serde_json::json!({
            "role": role,
            "direction": direction,
            "sequence": sequence,
            "state": state,
        }))?,
    )?;
    report(&format!("admitted {role} {direction} {sequence}"));
    match plan.action {
        Action::ConsumeExit => {
            let admitted = input.consume()?;
            report(&format!("consumed {role}"));
            drop(admitted);
        },
        Action::ConsumeRetire => {
            let admitted = input.consume()?;
            report(&format!("consumed {role}"));
            let outcome = admitted.retire();
            report(&format!(
                "retired complete={} {outcome:?}",
                outcome.complete()
            ));
        },
        Action::ConsumeKill => {
            let _admitted = input.consume()?;
            report(&format!("consumed {role}"));
            // SIGKILL rather than abort(), so no core dump is produced.
            let _ = Command::new("kill")
                .arg("-KILL")
                .arg(std::process::id().to_string())
                .status();
            anyhow::bail!("the fixture survived its own SIGKILL");
        },
        Action::HoldUntilRevoked => {
            let admitted = input.consume()?;
            report(&format!("holding {role}"));
            if !wait_byte() {
                anyhow::bail!("stdin closed before the authority check");
            }
            let current = admitted.authority_current()?;
            report(&format!("authority {current}"));
            if current {
                drop(admitted);
            } else {
                let relinquished = admitted.relinquish();
                report(&format!("relinquished {:?}", relinquished.role));
            }
            wait_eof();
        },
        Action::SpawnSleepAndWait => {
            let child = Command::new("sleep")
                .arg("600")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            report(&format!("child {}", child.id()));
            wait_eof();
            drop(input);
        },
    }
    Ok(0)
}

fn launch(plan: &Path) -> i32 {
    let plan: LaunchPlan = match std::fs::read(plan)
        .map_err(anyhow::Error::from)
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(anyhow::Error::from))
    {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("Error: {error:#}");
            return 2;
        },
    };
    let prepared = BoundRecord::adopt(
        &plan.record,
        plan.operation,
        ClientId::new(plan.source_client),
    )
    .and_then(|mut record| {
        let ticket = record.authorize(plan.direction, &plan.grant)?;
        Ok((record, ticket))
    });
    let (record, ticket) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            report(&format!("launch-failed {}", refusal(&error)));
            eprintln!("Error: {error:#}");
            return 2;
        },
    };
    report(&format!("authorized {}", ticket.sequence));
    let executable = match PinnedExecutable::open(&plan.executable)
        .and_then(|executable| executable.check_support().map(|()| executable))
    {
        Ok(executable) => executable,
        Err(error) => {
            report(&format!("probe-failed {}", refusal(&error)));
            eprintln!("Error: {error:#}");
            return 2;
        },
    };
    report("probed");
    // A test can change the executable between the probe and exec here.
    if plan.pause_before_exec && !wait_byte() {
        return 3;
    }
    loop {
        let error = record.exec(&executable, &ticket);
        report(&format!("exec-failed {}", refusal(&error)));
        eprintln!("Error: {error:#}");
        // The record stays launcher-owned: retry the same ticket after one byte.
        if !wait_byte() {
            return 3;
        }
    }
}
