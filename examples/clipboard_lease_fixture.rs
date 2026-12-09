//! Test-only executable for the #333 clipboard replacement tests
//! (`src/unit/native_terminal/clipboard_replacement.rs`). It is never part of the shipped
//! `yinz` binary.
//!
//! `source` plays a native window on a fixture desktop: it copies through a real clipboard
//! publisher (the `yinz` binary), prepares the publisher lease, writes #361's bound record
//! with it, releases the publisher and execs the pinned image for the test's attempt.
//! `--resume-client ...` runs the shared `resume::entry` with a fixture admit callback that
//! claims, consumes and activates the lease as a replacement window would.
//! `--native-clipboard-publisher-support` prints the shared publisher support report.
//!
//! Progress goes to stdout one line at a time. Commands are read from stdin one byte at a time
//! (unbuffered), so a command meant for the exec'd image is never consumed by the source.
use serde::Deserialize;
use std::{ffi::OsString, io::Write, path::PathBuf, sync::Arc, time::Duration};
use yinz_client::update::resume::{
    self, AttemptTicket, BoundRecord, Direction, ExecutableIdentity, Executables, NativeCallbacks,
    NativeInput, PinnedExecutable,
};
use yinz_native_terminal::clipboard_fixture::{
    self as fx, ClipboardTarget, FixtureBinding, FixtureHandle, LeaseWindow, PublisherLease,
};
use yinz_runtime::RuntimePaths;
use yinz_types::update_client::{NATIVE_CLIPBOARD_PUBLISHER_SUPPORT_ARG, RESUME_ARG};

/// Names the plan in the environment of the source and every image it or the test launches.
const PLAN_ENV: &str = "YINZ_TEST_CLIPBOARD_LEASE_PLAN";
const SETTLE: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    root: PathBuf,
    operation: uuid::Uuid,
    source_client: u32,
    /// The `yinz` binary serving `--native-clipboard-publisher`.
    publisher: PathBuf,
    forward: PathBuf,
    rollback: PathBuf,
    grace_ms: u64,
    desktop: Desk,
    /// Where the replacement images' windows are, when not on the source's desktop.
    #[serde(default)]
    claimant_desktop: Option<Desk>,
    #[serde(default)]
    observation: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Desk {
    Wayland { runtime: PathBuf, socket: String },
    X11 { display: String },
}

impl Desk {
    fn binding(&self) -> anyhow::Result<FixtureBinding> {
        match self {
            Self::Wayland { runtime, socket } => FixtureBinding::wayland(runtime, socket),
            Self::X11 { display } => FixtureBinding::x11(display),
        }
    }
}

fn plan() -> anyhow::Result<Plan> {
    let path =
        std::env::var_os(PLAN_ENV).ok_or_else(|| anyhow::anyhow!("{PLAN_ENV} is not set"))?;
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}

fn report(line: &str) {
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
}

/// One command line from stdin, read byte by byte. None at EOF.
fn command() -> Option<String> {
    let mut line = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        match nix::unistd::read(std::io::stdin(), &mut byte) {
            Ok(1) if byte[0] == b'\n' => return Some(String::from_utf8_lossy(&line).into_owned()),
            Ok(1) => line.push(byte[0]),
            Err(nix::errno::Errno::EINTR) => {},
            _ => return None,
        }
    }
}

fn target(name: &str) -> ClipboardTarget {
    match name {
        "primary" => ClipboardTarget::Primary,
        _ => ClipboardTarget::Regular,
    }
}

fn refusal(error: &anyhow::Error) -> String {
    fx::lease_refusal(error)
        .or_else(|| resume::input_error(error).map(|error| error.code().to_owned()))
        .unwrap_or_else(|| format!("error:{error:#}").replace('\n', " "))
}

fn die() -> ! {
    // SIGKILL rather than abort(), so nothing is cleaned up and no core dump is produced.
    let _ = nix::sys::signal::kill(nix::unistd::getpid(), nix::sys::signal::Signal::SIGKILL);
    std::process::exit(137);
}

fn targets(owned: &[ClipboardTarget]) -> String {
    owned
        .iter()
        .map(|target| format!("{target:?}").to_lowercase())
        .collect::<Vec<_>>()
        .join(",")
}

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let code = match args.first().and_then(|arg| arg.to_str()) {
        Some(RESUME_ARG) => resume_entry(&args[1..]),
        Some(NATIVE_CLIPBOARD_PUBLISHER_SUPPORT_ARG) => {
            match resume::publisher_support_report(true) {
                Ok(report) => {
                    println!("{report}");
                    0
                },
                Err(error) => {
                    eprintln!("Error: {error:#}");
                    1
                },
            }
        },
        Some("source") => match source() {
            Ok(code) => code,
            Err(error) => {
                report(&format!("failed {}", refusal(&error)));
                1
            },
        },
        _ => {
            eprintln!("usage: clipboard_lease_fixture source | --resume-client ...");
            64
        },
    };
    std::process::exit(code);
}

/// The source window's clipboard before and after a failed exec.
enum Owner {
    Handle(FixtureHandle),
    Window(LeaseWindow),
    Released,
}

fn source() -> anyhow::Result<i32> {
    let plan = plan()?;
    let binding = plan.desktop.binding()?;
    let mut owner = Owner::Handle(FixtureHandle::new(&plan.publisher, &binding)?);
    let mut lease: Option<PublisherLease> = None;
    let mut record: Option<BoundRecord> = None;
    report("ready");
    while let Some(line) = command() {
        let (verb, rest) = line.split_once(' ').unwrap_or((line.as_str(), ""));
        match (verb, &mut owner) {
            ("copy", Owner::Handle(handle)) => {
                let (name, text) = rest.split_once(' ').unwrap_or((rest, ""));
                handle.copy(target(name), text);
                report(&format!("copied held={}", handle.held()));
            },
            ("copy", Owner::Window(window)) => {
                let (name, text) = rest.split_once(' ').unwrap_or((rest, ""));
                window.copy(target(name), text);
                report(&format!("copied holding={}", window.holding()));
            },
            ("settle", Owner::Handle(handle)) => match handle.settle(SETTLE) {
                Ok(owned) => report(&format!("settled {}", targets(&owned))),
                Err(error) => report(&format!("settle-failed {error}")),
            },
            ("settle", Owner::Window(window)) => match window.settle(SETTLE) {
                Ok(owned) => report(&format!("settled {}", targets(&owned))),
                Err(error) => report(&format!("settle-failed {error}")),
            },
            ("pid", Owner::Handle(handle)) => {
                report(&format!("pid {}", handle.pid().unwrap_or(0)));
            },
            ("prepare", Owner::Handle(handle)) => {
                let prepared = handle.prepare(
                    plan.operation,
                    Duration::from_millis(plan.grace_ms),
                    &plan.root,
                );
                let prepared = match prepared {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        report(&format!("refused {}", refusal(&error)));
                        continue;
                    },
                };
                // Both images must serve the lease before anything is released.
                let probed = [&plan.forward, &plan.rollback]
                    .into_iter()
                    .try_for_each(|path| {
                        PinnedExecutable::open(path)?.check_publisher_lease_support()
                    });
                if let Err(error) = probed {
                    let cancelled = handle.cancel();
                    report(&format!(
                        "unsupported {} cancelled={}",
                        refusal(&error),
                        cancelled.is_ok()
                    ));
                    continue;
                }
                let executables = Executables {
                    forward: ExecutableIdentity::of_path(&plan.forward)?,
                    rollback: ExecutableIdentity::of_path(&plan.rollback)?,
                };
                let written = fx::write_leased_record(
                    &plan.root,
                    plan.operation,
                    plan.source_client,
                    &prepared,
                    &plan.observation,
                    executables,
                )?;
                report(&format!(
                    "prepared {}\t{}",
                    written.path().display(),
                    serde_json::to_string(&prepared)?
                ));
                record = Some(written);
                lease = Some(prepared);
            },
            ("cancel", Owner::Handle(handle)) => match handle.cancel() {
                Ok(()) => report("cancelled"),
                Err(error) => report(&format!("refused {}", refusal(&error))),
            },
            ("release", Owner::Handle(_)) => {
                let Owner::Handle(handle) = std::mem::replace(&mut owner, Owner::Released) else {
                    unreachable!()
                };
                let path = record.as_ref().map(BoundRecord::path).unwrap_or_default();
                match handle.release(&path, plan.source_client) {
                    Ok(()) => report("released"),
                    Err((handle, error)) => {
                        owner = Owner::Handle(handle);
                        report(&format!("refused {}", refusal(&error)));
                    },
                }
            },
            ("status", _) => match lease.as_ref().map(fx::lease_status) {
                Some(Ok(status)) => report(&format!("status {}", serde_json::to_string(&status)?)),
                Some(Err(error)) => report(&format!("status-refused {}", refusal(&error))),
                None => report("status-refused no-lease"),
            },
            ("exec", Owner::Released) => {
                let ticket: AttemptTicket = serde_json::from_str(rest)?;
                let Some(bound) = record.as_ref() else {
                    report("exec-failed no-record");
                    continue;
                };
                let image = match ticket.direction {
                    Direction::Forward => &plan.forward,
                    Direction::Rollback => &plan.rollback,
                };
                let error = match PinnedExecutable::open(image) {
                    Ok(pinned) => bound.exec(&pinned, &ticket),
                    Err(error) => error,
                };
                report(&format!("exec-failed {}", refusal(&error)));
            },
            ("reclaim", Owner::Released) => {
                // A failed exec: the source window claims its own publisher back for the
                // attempt it authorized.
                let ticket: AttemptTicket = serde_json::from_str(rest)?;
                let mut window = LeaseWindow::new(&binding, &plan.publisher);
                let reclaimed = (|| -> anyhow::Result<u32> {
                    let lease = lease.as_ref().ok_or_else(|| anyhow::anyhow!("no lease"))?;
                    let desktop = window
                        .desktop()
                        .ok_or_else(|| anyhow::anyhow!("the window has no desktop identity"))?;
                    let claim = fx::claim_lease(lease, &ticket, &desktop)?;
                    window.adopt(claim, &binding)?;
                    window.close_recovery()?;
                    Ok(window.publisher_pid().unwrap_or(0))
                })();
                match reclaimed {
                    Ok(pid) => {
                        if let Some(bound) = record.take() {
                            let _ = bound.discard();
                        }
                        report(&format!("reclaimed pid={pid}"));
                        owner = Owner::Window(window);
                    },
                    Err(error) => report(&format!("refused {}", refusal(&error))),
                }
            },
            ("die", _) => die(),
            ("exit", _) => return Ok(0),
            (verb, _) => report(&format!("unexpected {verb}")),
        }
    }
    Ok(0)
}

fn resume_entry(args: &[OsString]) -> i32 {
    let result = RuntimePaths::from_process().and_then(|paths| {
        resume::entry(
            Arc::new(paths),
            args,
            Some(NativeCallbacks {
                reopen: Box::new(|_, _| anyhow::bail!("the fixture does not reopen windows")),
                admit: Box::new(|_, input| admit(input)),
            }),
        )
    });
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{}", resume::entry_failure_report(&error));
            report(&format!("failed {}", refusal(&error)));
            1
        },
    }
}

/// Wait for `go` at a stage. `copy` goes to the window, `die` kills this process.
fn pause(stage: &str, window: &mut LeaseWindow) {
    report(stage);
    while let Some(line) = command() {
        let (verb, rest) = line.split_once(' ').unwrap_or((line.as_str(), ""));
        match verb {
            "go" => return,
            "die" => die(),
            "copy" => {
                let (name, text) = rest.split_once(' ').unwrap_or((rest, ""));
                window.copy(target(name), text);
                report(&format!("copied holding={}", window.holding()));
            },
            other => report(&format!("unexpected {other}")),
        }
    }
    die();
}

fn admit(input: NativeInput) -> anyhow::Result<i32> {
    let plan = plan()?;
    let binding = plan
        .claimant_desktop
        .as_ref()
        .unwrap_or(&plan.desktop)
        .binding()?;
    let (lease, observation) = fx::bound_lease(&input)?;
    let attempt = input.attempt().clone();
    let mut window = LeaseWindow::new(&binding, &plan.publisher);
    pause(
        &format!(
            "admitted {} {} {:?} observation={}",
            attempt.direction.as_str(),
            attempt.sequence,
            input.role(),
            observation
        ),
        &mut window,
    );
    let lease = lease.ok_or_else(|| anyhow::anyhow!("the bound record carries no lease"))?;
    let desktop = window
        .desktop()
        .ok_or_else(|| anyhow::anyhow!("the window has no desktop identity"))?;
    let claim = match fx::claim_lease(&lease, &attempt, &desktop) {
        Ok(claim) => claim,
        Err(error) => {
            report(&format!("claim-refused {}", refusal(&error)));
            let _ = input.relinquish();
            return Ok(3);
        },
    };
    pause(&format!("provisional pid={}", claim.pid()), &mut window);
    let admitted = input.consume()?;
    pause("consumed", &mut window);
    if let Err(error) = window.adopt(claim, &binding) {
        report(&format!("activate-refused {}", refusal(&error)));
        let _ = admitted.relinquish();
        return Ok(3);
    }
    pause(
        &format!("active pid={}", window.publisher_pid().unwrap_or(0)),
        &mut window,
    );
    let retired = admitted.retire();
    window.close_recovery()?;
    report(&format!("closed retired={}", retired.complete()));
    while let Some(line) = command() {
        let (verb, rest) = line.split_once(' ').unwrap_or((line.as_str(), ""));
        match verb {
            "copy" => {
                let (name, text) = rest.split_once(' ').unwrap_or((rest, ""));
                window.copy(target(name), text);
                report(&format!("copied holding={}", window.holding()));
            },
            "settle" => match window.settle(SETTLE) {
                Ok(owned) => report(&format!("settled {}", targets(&owned))),
                Err(error) => report(&format!("settle-failed {error}")),
            },
            "pid" => report(&format!("pid {}", window.publisher_pid().unwrap_or(0))),
            "die" => die(),
            "exit" => break,
            other => report(&format!("unexpected {other}")),
        }
    }
    drop(window);
    Ok(0)
}
