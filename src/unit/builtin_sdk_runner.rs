#![cfg(any(target_os = "linux", target_os = "macos"))]

#[cfg(not(feature = "builtin-sdk-fixture"))]
use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
use std::{
    path::Path,
    process::{Command, Output, Stdio},
};
use yinz_builtins::BUILTIN_SDK_RUNNER_ARG as ARG;
use yinz_runtime::errors::prelude::*;

const BIN: &str = env!("CARGO_BIN_EXE_yinz");
const FIXTURE: &str = "test-fixture";
const ARITY: &str = "expected exactly one builtin SDK identity";

fn command(root: &Path) -> Command {
    let mut command = Command::new(BIN);
    command
        .current_dir(root)
        .env_clear()
        .env("PATH", "")
        .env("HOME", root)
        .env("TMPDIR", root)
        .stdin(Stdio::piped());
    command
}

fn refusal(output: &Output, diagnostic: &str) {
    assert!(
        output.status.code().is_some_and(|code| code != 0),
        "{output:?}"
    );
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(diagnostic), "{stderr}");
}

#[cfg(not(feature = "builtin-sdk-fixture"))]
#[test]
fn builtin_sdk_runner_default_cli() -> Result<()> {
    let dir = tempfile::tempdir().context("create isolated CLI root")?;
    let root = dir.path();
    for args in [&[ARG][..], &[ARG, FIXTURE, "extra"]] {
        refusal(
            &command(root).args(args).output().context("arity case")?,
            ARITY,
        );
    }
    for tag in [FIXTURE, "test-fixture-unknown", "test-fixture-conditional"] {
        assert!(yinz_builtins::lookup(tag).is_none());
        let run =
            yinz_runtime::plugin_location::run_plugin_from_url(&format!("yinz:{tag}")).unwrap();
        let error = yinz_config::plugins::PluginConfig::select_in(&run, []).unwrap_err();
        assert_eq!(error.to_string(), format!("unknown builtin {tag}"));
    }
    let listing = command(root)
        .args(["plugins", "list"])
        .output()
        .context("list default builtin registrations")?;
    assert!(listing.status.success(), "{listing:?}");
    let listing: serde_json::Value = serde_json::from_slice(&listing.stdout)?;
    let builtins = listing["builtins"].as_array().unwrap();
    assert_eq!(builtins.len(), yinz_builtins::BUILTINS.len());
    for builtin in yinz_builtins::BUILTINS {
        assert!(builtins.contains(&serde_json::json!({
            "location": format!("yinz:{}", builtin.tag),
            "runner_kind": "sdk",
        })));
        // The check fails when this executable has no factory for a registered SDK builtin.
        let check = command(root)
            .args([
                "plugins",
                "check",
                &format!("yinz:{}", builtin.tag),
                "--json",
            ])
            .output()
            .with_context(|| format!("check {}", builtin.tag))?;
        assert!(check.status.success(), "{}: {check:?}", builtin.tag);
        let report: serde_json::Value = serde_json::from_slice(&check.stdout)
            .with_context(|| format!("decode manifest report for {}", builtin.tag))?;
        let pane = match builtin.pane {
            yinz_builtins::PanePolicy::None => "no (headless)",
            yinz_builtins::PanePolicy::Always => "yes",
            yinz_builtins::PanePolicy::Unless { .. } => "conditional",
        };
        assert_eq!(report["pane"], pane, "{}", builtin.tag);
    }
    let invalid_utf8 = OsStr::from_bytes(b"\xff");
    for identity in [
        OsStr::new("unknown"),
        OsStr::new("./test-fixture"),
        OsStr::new("test-fixture-conditional"),
        OsStr::new("agent-opencode"),
        OsStr::new("repl"),
        OsStr::new(FIXTURE),
        invalid_utf8,
    ] {
        refusal(
            &command(root)
                .arg(ARG)
                .arg(identity)
                .output()
                .with_context(|| format!("identity case {identity:?}"))?,
            "unknown builtin SDK identity",
        );
    }
    for (arg, expected) in [("--help", "Usage:"), ("--version", "yinz ")] {
        let out = command(root).arg(arg).output().context(arg)?;
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        let stdout = String::from_utf8(out.stdout).context("decode CLI stdout")?;
        assert!(stdout.contains(expected), "{stdout}");
        assert!(!stdout.contains(ARG), "{stdout}");
    }
    let out = command(root)
        .args(["skills", "show", "--", ARG])
        .output()
        .context("pass the reserved spelling to an ordinary command")?;
    refusal(&out, &format!("unknown skill {ARG}; use yinz skills list"));
    Ok(())
}

#[cfg(feature = "builtin-sdk-fixture")]
use fixture_tests::*;

#[cfg(feature = "builtin-sdk-fixture")]
#[test]
fn builtin_sdk_runner_supervised_lifecycle() -> Result<()> {
    let dir = tempfile::tempdir().context("create isolated runner root")?;
    let root = dir.path().canonicalize().context("resolve runner root")?;
    assert!(Path::new(BIN).is_absolute());
    let mut left = launch(&root, 1, 11, true)?;
    let mut right = launch(&root, 2, 22, false)?;
    left.check_running().context("left fixture is live")?;
    right.check_running().context("right fixture is live")?;
    assert_ne!(
        left.test_runtime().runner_pid(),
        right.test_runtime().runner_pid()
    );

    let actor = Actor {
        id: 7,
        generation: Some("12345678-1234-1234-1234-123456789abc".into()),
    };
    exercise(&mut left, &actor, "left", "one")?;
    exercise(&mut right, &actor, "right", "two")?;
    render(&mut left.group(), &actor, "left", "one")?;

    let left_handle = left.interruption_handle();
    let left_status = left.test_runtime().reaped_status();
    let error = left
        .group()
        .call(Some(Entry::Enter(actor.clone())), update("exit", "")?)
        .expect_err("fixture must exit during Update");
    assert!(
        format!("{error:#}").contains("builtin SDK fixture deliberate exit"),
        "{error:#}"
    );
    drop(left);
    assert_eq!(reaped(left_status)?.code(), Some(73));
    drop(left_handle);

    right.check_running().context("surviving fixture is live")?;
    render(&mut right.group(), &actor, "right", "two")?;
    {
        let mut group = right.group();
        call(
            &mut group,
            Some(Entry::Enter(actor.clone())),
            Op::Unload,
            "unload right\n",
        )?;
        let status = call(&mut group, None, Op::UnloadStatus, "")?;
        assert_eq!(status.unloaded, Some(true));
        call(&mut group, Some(Entry::Restore(actor)), Op::Cancel, "")?;
    }
    right
        .check_running()
        .context("fixture still live after Cancel")?;
    let right_handle = right.interruption_handle();
    let right_status = right.test_runtime().reaped_status();
    drop(right);
    reaped(right_status)?;
    drop(right_handle);
    Ok(())
}

#[cfg(feature = "builtin-sdk-fixture")]
#[test]
fn builtin_sdk_runner_executable_boundary() -> Result<()> {
    let dir = tempfile::tempdir().context("create isolated protocol root")?;
    let root = dir.path().canonicalize().context("resolve protocol root")?;
    for (identity, extra_args, diagnostic) in [
        (FIXTURE, &["extra"][..], ARITY),
        (
            "test-fixture-unknown",
            &[][..],
            "unknown builtin SDK identity",
        ),
        (FIXTURE, &[][..], "runner transport: expected Hello"),
    ] {
        let mut cmd = command(&root);
        cmd.args([ARG, identity]).args(extra_args);
        refusal(&direct_exchange(cmd, |_, _| Ok(()))?, diagnostic);
    }

    let mut cmd = command(&root);
    cmd.args([ARG, FIXTURE]);
    let output = direct_exchange(cmd, |writer, reader| {
        initialize_pipes(writer, reader, &root)
    })?;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(
        output.stdout.is_empty() && output.stderr.is_empty(),
        "{output:?}"
    );
    Ok(())
}

#[cfg(feature = "builtin-sdk-fixture")]
mod fixture_tests {
    use super::*;
    use anyhow::ensure;
    use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
    use protocol::supervisor::{ProcessStatus, ProcessSupervisor, RetirementOutcome};
    use std::{
        io::{self, Read, Write},
        os::fd::AsFd,
        process::{ChildStdin, ChildStdout, ExitStatus},
        time::{Duration, Instant},
    };
    pub(super) use v1::{Actor, Operation as Op};
    pub(super) use yinz_plugin_host::runner_client::Entry;
    use yinz_plugin_host::runner_client::{
        Client, CommandLaunch, Group, Initialization, LifecycleResult, Payload,
    };
    use yinz_plugin_sdk::{json, protocol, v1, Event};
    use yinz_types::{data::PluginTag, input::layout::RunPluginLocation};

    const DEADLINE: Duration = Duration::from_secs(20);

    fn identity(id: u32, generation: u64) -> Initialization {
        Initialization {
            plugin: v1::Plugin {
                id,
                location: RunPluginLocation::Yinz(PluginTag::new(FIXTURE)),
                generation,
            },
            role: v1::Role::Parent,
            server: v1::ServerMetadata {
                binary: BIN.into(),
                session: None,
                incarnation: None,
            },
        }
    }

    pub(super) fn launch(root: &Path, id: u32, generation: u64, binary: bool) -> Result<Client> {
        use protocol::postcard::{CAPABILITY, FORCE_JSON, MESSAGE_CAPABILITY};
        use protocol::PROVIDER_ENVIRONMENT;
        let mut client = Client::command(
            CommandLaunch {
                program: Path::new(BIN),
                args: &[ARG.into(), FIXTURE.into()],
                root,
                label: "builtin-sdk",
                id: id.to_string(),
                postcard: Default::default(),
                overlay: Default::default(),
                inherited: [
                    ("PATH".into(), "".into()),
                    (FORCE_JSON.into(), if binary { "0" } else { "1" }.into()),
                ]
                .into(),
            },
            Default::default(),
            |_, _, _| panic!("unexpected host callback"),
            |_| Ok(()),
        )
        .context("launch builtin SDK command")?;
        let ready = client.ready().context("missing Ready")?;
        assert_eq!(ready.version, 1);
        if binary {
            assert_eq!(
                ready.capabilities,
                [
                    "render",
                    PROVIDER_ENVIRONMENT,
                    CAPABILITY,
                    MESSAGE_CAPABILITY
                ]
            );
        } else {
            assert_eq!(ready.capabilities, ["render", PROVIDER_ENVIRONMENT]);
        }
        assert_eq!(client.codec(), if binary { CAPABILITY } else { "json/1" });
        assert_eq!(client.typed_events(false), binary);
        let initialized = client
            .group()
            .initialize(
                identity(id, generation),
                Payload {
                    root: root.to_owned(),
                    entry: None,
                    runner: json!(null),
                },
            )
            .context("Initialize fixture")?;
        initialized
            .result
            .map_err(|error| anyhow!("fixture Initialize result: {error:?}"))?;
        assert!(initialized.output.is_empty() && initialized.logs.is_empty());
        Ok(client)
    }

    pub(super) fn call(
        group: &mut Group<'_>,
        entry: Option<Entry>,
        op: Op,
        marker: &str,
    ) -> Result<LifecycleResult> {
        let context = format!("fixture {op:?}");
        let outcome = group.call(entry, op).with_context(|| context.clone())?;
        assert_eq!(outcome.output, marker, "{context}");
        assert!(outcome.logs.is_empty(), "{context}: {}", outcome.logs);
        outcome.result.context(context)
    }

    pub(super) fn update(key: &str, value: &str) -> Result<Op> {
        let event = protocol::encode_event(&Event::CustomMessage(key.into(), value.into()))
            .context("encode typed fixture event")?;
        Ok(Op::Update(v1::Event { event }))
    }

    pub(super) fn exercise(
        client: &mut Client,
        actor: &Actor,
        label: &str,
        value: &str,
    ) -> Result<()> {
        let mut group = client.group();
        let entry = || Some(Entry::Enter(actor.clone()));
        let load = Op::Load(v1::Load {
            configuration: json!({ "label": label }),
            initial_render: false,
        });
        assert!(call(&mut group, entry(), load, &format!("load {label}\n"))?.loaded);
        let updated = call(
            &mut group,
            entry(),
            update("set", value)?,
            &format!("update {value}\n"),
        )?;
        assert!(updated.loaded && updated.render_requested);
        render(&mut group, actor, label, value)
    }

    pub(super) fn render(
        group: &mut Group<'_>,
        actor: &Actor,
        label: &str,
        value: &str,
    ) -> Result<()> {
        let op = Op::Render(v1::Render {
            rows: 2,
            columns: 20,
        });
        let state = call(
            group,
            Some(Entry::Enter(actor.clone())),
            op,
            &format!("render {label}\n"),
        )?;
        assert_eq!(
            state.frame.as_deref(),
            Some(format!("{label}:{value} (2x20)").as_str())
        );
        Ok(())
    }

    pub(super) fn reaped(status: impl Fn() -> Option<ExitStatus>) -> Result<ExitStatus> {
        let end = Instant::now() + DEADLINE;
        loop {
            if let Some(status) = status() {
                return Ok(status);
            }
            ensure!(
                Instant::now() < end,
                "supervisor did not save a reaped status"
            );
            std::thread::yield_now();
        }
    }

    // The supervisor hands out independent nonblocking pipes. Preserve one deadline
    // across every frame and the natural exit after closing the host's input.
    pub(super) struct Timed<T>(T, Instant);

    impl<T: AsFd> Timed<T> {
        fn wait(&self, event: PollFlags) -> io::Result<()> {
            let timeout = PollTimeout::try_from(self.1.saturating_duration_since(Instant::now()))
                .unwrap_or(PollTimeout::MAX);
            let mut fds = [PollFd::new(self.0.as_fd(), event)];
            if timeout == PollTimeout::ZERO || poll(&mut fds, timeout)? == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "runner pipe deadline",
                ));
            }
            Ok(())
        }
    }

    impl<T: Read + AsFd> Read for Timed<T> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.wait(PollFlags::POLLIN)?;
            self.0.read(buffer)
        }
    }

    impl<T: Write + AsFd> Write for Timed<T> {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            self.wait(PollFlags::POLLOUT)?;
            self.0.write(buffer)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.0.flush()
        }
    }

    pub(super) fn direct_exchange(
        cmd: Command,
        exchange: impl FnOnce(&mut Timed<ChildStdin>, &mut Timed<ChildStdout>) -> Result<()>,
    ) -> Result<Output> {
        let child = ProcessSupervisor::spawn(cmd).context("spawn direct SDK runner")?;
        let end = Instant::now() + DEADLINE;
        let mut owner = child.supervisor;
        let mut writer = Timed(child.pipes.stdin, end);
        let mut reader = Timed(child.pipes.stdout, end);
        exchange(&mut writer, &mut reader)?;
        drop(writer);
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        reader
            .take(4096)
            .read_to_end(&mut stdout)
            .context("read runner stdout through EOF")?;
        Timed(child.pipes.stderr, end)
            .take(4096)
            .read_to_end(&mut stderr)
            .context("read runner stderr through EOF")?;
        while matches!(
            owner.status().context("observe runner status")?,
            ProcessStatus::Running
        ) {
            ensure!(Instant::now() < end, "runner did not exit after stdin EOF");
            std::thread::yield_now();
        }
        let status = loop {
            match owner.retire().outcome {
                RetirementOutcome::Reaped(status) => break status,
                RetirementOutcome::Pending(_) if Instant::now() < end => std::thread::yield_now(),
                other => bail!("failed to reap the exited runner: {other:?}"),
            }
        };
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }

    pub(super) fn initialize_pipes(
        writer: &mut Timed<ChildStdin>,
        reader: &mut Timed<ChildStdout>,
        root: &Path,
    ) -> Result<()> {
        use v1::{Finished, HostMessage, RunnerMessage, Session, CODEC};

        let hello = v1::Hello::default();
        CODEC
            .write_json(writer, &HostMessage::Hello(hello.clone()))
            .context("send Hello")?;
        let RunnerMessage::Ready(ready) = CODEC.read_json(reader).context("read Ready")? else {
            bail!("expected Ready");
        };
        let mut session = Session::negotiate(&hello, ready).context("negotiate public v1")?;
        session
            .ready()
            .require("render")
            .context("require render capability")?;
        let identity = identity(1, 11);
        let init = v1::Initialize {
            exchange_id: session.next_id().context("Initialize exchange ID")?,
            plugin: identity.plugin,
            role: identity.role,
            server: identity.server,
            entry: None,
            root: root.to_owned(),
            runner: json!(null),
        };
        let exchange_id = init.exchange_id;
        session.initialize(&init).context("stage Initialize")?;
        CODEC
            .write_json(writer, &HostMessage::Initialize(init))
            .context("send Initialize")?;
        let RunnerMessage::Finished(mut finished) =
            CODEC.read_json(reader).context("read Finished")?
        else {
            bail!("expected Finished");
        };
        session.finish(&mut finished).context("validate Finished")?;
        assert_eq!(finished, Finished::success(exchange_id, v1::Value::Unit));
        Ok(())
    }
}
