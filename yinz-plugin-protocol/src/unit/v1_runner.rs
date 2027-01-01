//! Independent, bounded public peer. Deliberately no host session implementation.
use std::io::{self, Read, Write};
use yinz_plugin_protocol::{decode_command, decode_typed_reply, v1::*, TypedReply};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mode = std::env::args().nth(1).expect("script");
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if mode.starts_with("registry-") {
        return registry::run(&mode);
    }
    if mode.starts_with("probe-")
        && let Some(marker) = std::env::var_os("MANIFEST_START_MARKER")
    {
        std::fs::write(marker, "started")?;
    }
    // Select local fixture behavior before Ready, without inspecting Initialize.
    let mode = if mode == "manifest-local" {
        format!(
            "manifest-{}",
            std::fs::read_to_string(std::env::args_os().nth(3).unwrap())?
        )
    } else {
        mode
    };
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let HostMessage::Hello(h) = CODEC.read_json(&mut input)? else {
        panic!("expected Hello")
    };
    assert_eq!(h.exchange_id, 1);
    assert_eq!(h.versions, [1]);
    assert_eq!(
        h.limits,
        Limits {
            max_frame: 100663296,
            stderr_bound: 65536,
            call_deadline: 30000
        }
    );
    assert!(h.host.extensions.is_empty());
    let mut ready = Ready {
        exchange_id: 1,
        version: 1,
        runner: Identity {
            name: "script".into(),
            version: "2".into(),
        },
        capabilities: vec!["workers".into(), "render".into(), "unknown".into()],
    };
    let script = mode.strip_prefix("manifest-").unwrap_or(&mode);
    if script.starts_with("postcard-") {
        return postcard_peer(script, ready, &mut input, &mut output);
    }
    if mode.starts_with("manifest-") {
        ready.capabilities.clear();
        if mode.contains("-names") {
            ready.capabilities.push("describe-names".into());
        }
        if mode.contains("-workers") || mode == "manifest-configured" {
            ready.capabilities.push("workers".into());
        }
        if mode.starts_with("manifest-workers-ready")
            && std::path::Path::new("calls").exists()
            && std::fs::File::create_new("selected").is_ok()
        {
            match gate("child")? {
                b'r' => ready.capabilities.retain(|c| c != "workers"),
                b'x' => return Ok(()),
                b'y' => {},
                _ => panic!(),
            }
        }
        if mode != "manifest-no-render" {
            ready.capabilities.push("render".into());
        }
        if matches!(
            mode.as_str(),
            "manifest-pipe"
                | "manifest-history"
                | "manifest-commands"
                | "manifest-commands-workers"
        ) {
            ready.capabilities.push("pipe".into());
        }
        if mode.starts_with("manifest-describe") {
            ready.capabilities.push("describe".into());
        }
    }
    let reject_peer = mode == "manifest-peer"
        && match std::fs::File::create_new("primary") {
            Ok(_) => false,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => true,
            Err(e) => return Err(e.into()),
        };
    if reject_peer || mode == "manifest-reject" {
        eprintln!("negotiation detail\nREADY_STDERR_SUFFIX");
        ready.version = 42;
    }
    match mode.as_str() {
        "probe-exit" => return Ok(()),
        "probe-disagree" => ready.capabilities.clear(),
        "manifest-early-exit" => {
            eprintln!("EARLY_EXIT_SUFFIX");
            std::process::exit(25);
        },
        "manifest-large" => {
            ready.runner.name = "λ".repeat(5000);
            ready.runner.version = "山".repeat(5000);
        },
        "manifest-alternate" => ready.runner.version = "3".into(),
        "version" => ready.version = 2,
        "missing" => ready.capabilities.remove(1).clear(),
        "malformed" => {
            CODEC.write_payload(&mut output,br#"{"Ready":{"version":1,"runner":{"name":"script","version":"2"},"capabilities":null}}"#)?;
            output.flush()?;
            return Ok(());
        },
        "absent" => return Ok(()),
        _ => {},
    }
    CODEC.write_json(&mut output, &RunnerMessage::Ready(ready))?;
    let HostMessage::Initialize(init) = CODEC.read_json(&mut input)? else {
        panic!("expected Initialize")
    };
    assert_eq!(init.exchange_id, 2);
    if mode.starts_with("manifest-") {
        return manifest(&mode, init, &mut input, &mut output);
    }
    if mode.starts_with("probe-") {
        assert_eq!(init.role, Role::Parent);
        assert!(init.server.session.is_none() && init.server.incarnation.is_none());
        assert_eq!(init.root, std::env::current_dir()?);
        assert_eq!(init.runner, Json::Null);
        if let RunPluginLocation::File(path) = &init.plugin.location {
            assert_eq!(path, &init.root.join("plugin.kdl"));
        }
        CODEC.write_json(
            &mut output,
            &RunnerMessage::Finished(Finished::success(2, Value::Unit)),
        )?;
        let HostMessage::Call(call) = CODEC.read_json(&mut input)? else {
            panic!("expected Call")
        };
        assert!(call.actor.is_none());
        let Operation::Describe(config) = call.operation else {
            panic!("expected Describe")
        };
        let record = serde_json::json!({
            "ops": ["Hello", "Initialize", "Describe"],
            "pid": std::process::id(),
            "cwd": init.root,
            "location": init.plugin.location,
            "entry": init.entry,
            "argv": std::env::args().skip(1).collect::<Vec<_>>(),
            "config": config.configuration,
            "env": std::env::var("MANIFEST_OVERLAY").ok(),
            "runner": std::env::var("YINZ_PLUGIN_RUNNER")?,
        });
        std::fs::write("observed.tmp", record.to_string())?;
        std::fs::rename("observed.tmp", "observed.json")?;
        if mode != "probe-stall" {
            let mut finished = Finished::success(call.exchange_id, Value::Pane(false.into()));
            if mode == "probe-unsupported" {
                finished.value = Err("discovery unsupported".into());
            }
            CODEC.write_json(&mut output, &RunnerMessage::Finished(finished))?;
        }
        if input.read(&mut [0])? != 0 {
            std::fs::write("unexpected-call", "after Describe")?;
        }
        return Ok(());
    }
    if mode.starts_with("host-") {
        return host_script(&mode, init, &mut input, &mut output);
    }
    assert_eq!(init.plugin.generation, 7);
    let worker = matches!(init.role, Role::Worker(_));
    let mut f = Finished::success(2, Value::Unit);
    if worker {
        f.busy = Some(false);
        f.worker_init = Some(WorkerInit {
            phase: Phase::Bind,
            eval: Capture {
                output: "module".to_owned().into(),
                diagnostics: Port::default(),
            },
        });
        f.output = "bind".to_owned().into();
    }
    CODEC.write_json(&mut output, &RunnerMessage::Finished(f))?;
    let mut id = 2u64;
    let mut rendered = false;
    while let Ok(HostMessage::Call(c)) = CODEC.read_json(&mut input) {
        id = id.checked_add(1).unwrap();
        assert_eq!(c.exchange_id, id);
        assert_eq!(c.generation, 7);
        match mode.as_str() {
            "exit" => return Ok(()),
            "size" | "stall" | "stderr" => {
                if mode == "stderr" {
                    eprint!("short finite diagnostic");
                }
                if mode == "size" {
                    output.write_all(&100663297u32.to_be_bytes())?;
                } else {
                    // A partial header lets the host inject time at the next read.
                    output.write_all(&[0])?;
                }
                output.flush()?;
                // Stay alive until the host retires us or closes stdin. Otherwise
                // its status check can observe exit before it reads the header.
                let _ = input.read_exact(&mut [0; 1]);
                return Ok(());
            },
            "excess" => eprint!("short finite diagnostic"),
            _ => {},
        }
        if matches!(c.operation, Operation::Update(_)) || mode == "forbidden" {
            let client = c.actor.as_ref().map(|actor| actor.id);
            let callback = HostCall {
                exchange_id: id,
                actor: Some(c.actor),
                permission_id: None,
                command: json!("GetPluginIds"),
            };
            let kind = (&decode_command(callback.command.clone())?).into();
            CODEC.write_json(&mut output, &RunnerMessage::HostCall(callback))?;
            let HostMessage::HostReply(reply) = CODEC.read_json(&mut input)? else {
                panic!("expected HostReply")
            };
            assert_eq!(reply.exchange_id, id);
            assert_eq!(reply.reply.is_err(), mode == "forbidden");
            id = id.checked_add(1).unwrap();
            assert_eq!(reply.next_id, id);
            if let Ok(payload) = reply.reply {
                let TypedReply::PluginIds(ids) = decode_typed_reply(&kind, payload)? else {
                    panic!("expected PluginIds")
                };
                assert_eq!(ids.plugin_id.get(), init.plugin.id);
                assert_eq!(Some(ids.client_id.get()), client);
            }
        }
        let mut f = Finished::success(id, Value::Unit);
        f.busy = worker.then_some(false);
        match c.operation {
            Operation::Render(_) if mode == "deferred" && !rendered => {
                rendered = true;
                f.value = Ok(Value::Unchanged)
            },
            Operation::Render(_) => f.value = Ok(Value::Frame("settled".into())),
            Operation::Tick => f.render_requested = rendered,
            Operation::UnloadStatus => f.value = Ok(Value::Status(Status { finished: true })),
            _ => {},
        }
        if mode == "invalid" {
            f.value = Ok(Value::Frame(String::new()))
        }
        if mode == "stale" && id > 3 {
            f.exchange_id = 3;
        }
        CODEC.write_json(&mut output, &RunnerMessage::Finished(f))?;
    }
    Ok(())
}

// The host allocates the generation. This peer knows only the public wire types.
fn host_script(
    mode: &str,
    init: Initialize,
    input: &mut impl Read,
    output: &mut impl Write,
) -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(
        std::env::args().skip(1).collect::<Vec<_>>(),
        [mode, "one argument"]
    );
    let root = std::env::current_dir()?;
    assert_eq!(init.root, root);
    assert_eq!(
        init.entry,
        (mode == "host-parent").then(|| root.join("entry.data"))
    );
    assert_eq!(init.plugin.id, 1);
    assert_ne!(init.plugin.generation, 0);
    assert_eq!(
        init.plugin.location,
        RunPluginLocation::File("test-plugin.kdl".into())
    );
    assert_eq!(init.runner, json!([17,{"opaque":true}]));
    assert!(!init.server.binary.is_empty());
    assert!(init.server.session.is_some());
    assert!(init.server.incarnation.is_some_and(|s| s.len() == 36));
    let worker = mode.starts_with("host-worker");
    let mut f = Finished::success(2, Value::Unit);
    if worker {
        assert_eq!(
            init.role,
            Role::Worker(Worker {
                name: "task".into()
            })
        );
        f.busy = Some(true);
        f.worker_init = Some(WorkerInit {
            phase: Phase::Bind,
            eval: Capture {
                output: "eval-out".to_owned().into(),
                diagnostics: "eval-log".to_owned().into(),
            },
        });
        f.output = "bind-out".to_owned().into();
        f.diagnostics = "bind-log".to_owned().into();
    } else {
        assert_eq!(init.role, Role::Parent);
    }
    CODEC.write_json(output, &RunnerMessage::Finished(f))?;
    let mut id = 2;
    let mut saved = None;
    let steps: &[&str] = match mode {
        "host-parent" => &[
            "load",
            "permission",
            "answer",
            "save",
            "resume",
            "render",
            "tick",
            "frame",
            "unload",
            "status",
            "cancel",
        ],
        "host-worker" => &["tick", "message", "tick"],
        "host-interrupt" => &["held"],
        "host-pending" => &["unload", "status", "held"],
        // The host leaves out what it cannot send before each `event` and `lone answer`.
        "host-worker-event" => &["event"],
        "host-lone-answer" => &["lone answer"],
        "host-unload-event" => &["unload", "pending", "pending", "event", "status", "cancel"],
        _ => panic!("unknown host script"),
    };
    for &step in steps {
        let HostMessage::Call(c) = CODEC.read_json(input)? else {
            panic!("expected {step}")
        };
        id += 1;
        assert_eq!(c.exchange_id, id);
        assert_eq!(c.generation, init.plugin.generation);
        assert_eq!(
            c.group,
            if matches!(step, "answer" | "status" | "cancel" | "pending")
                || (step == "held" && mode == "host-pending")
                || (step == "event" && !worker)
            {
                Group::Continue
            } else {
                Group::Start
            }
        );
        assert_eq!(
            c.entry,
            if matches!(step, "answer" | "cancel") {
                Entry::Restore
            } else {
                Entry::Enter
            }
        );
        let actor = c.actor;
        let expected = match step {
            "status" | "pending" => None,
            "save" => Some(2),
            "held" if mode == "host-pending" => Some(3),
            // Cleanup acts for the instance owner, not the last caller.
            "load" | "permission" | "answer" | "lone answer" | "held" | "unload" | "cancel" => {
                Some(1)
            },
            "event" if !worker => Some(1),
            _ => Some(2),
        };
        assert_eq!(actor.as_ref().map(|a| a.id), expected, "{step}");
        let attachment = match expected {
            Some(2) if worker || step == "save" => Some("02020202-0202-0202-0202-020202020202"),
            Some(2) => Some("03030303-0303-0303-0303-030303030303"),
            Some(3) => Some("04040404-0404-0404-0404-040404040404"),
            _ => None,
        };
        assert_eq!(
            actor.as_ref().and_then(|a| a.generation.as_deref()),
            attachment,
            "{step}"
        );
        let mut callback = |scope: Option<Option<Actor>>,
                            permission_id: Option<String>,
                            command: Json|
         -> Result<TypedReply, Box<dyn std::error::Error>> {
            let kind = (&decode_command(command.clone())?).into();
            CODEC.write_json(
                output,
                &RunnerMessage::HostCall(HostCall {
                    exchange_id: id,
                    actor: scope,
                    permission_id,
                    command,
                }),
            )?;
            let HostMessage::HostReply(reply) = CODEC.read_json(input)? else {
                panic!("expected HostReply")
            };
            assert_eq!(reply.exchange_id, id);
            id += 1;
            assert_eq!(reply.next_id, id);
            Ok(decode_typed_reply(&kind, reply.reply?)?)
        };
        let mut value = Value::Unit;
        match (step, c.operation) {
            ("load", Operation::Load(l)) => {
                assert!(l.initial_render);
                assert_eq!(l.configuration, json!({"fixture":"plain"}));
                assert!(matches!(
                    callback(
                        Some(actor),
                        Some("read".into()),
                        json!({"RequestPluginPermissions":["ReadApplicationState"]})
                    )?,
                    TypedReply::Unit(())
                ));
            },
            ("permission", Operation::Update(e)) => {
                assert_eq!(e.event, json!({"PermissionRequestResult":"Granted"}))
            },
            ("event", Operation::Update(e) | Operation::Event(e)) => {
                assert_eq!(e.event, json!("ConfigWasWrittenToDisk"));
            },
            ("answer" | "lone answer", Operation::PermissionResult(p)) => {
                assert_eq!(p.id, "read");
                assert_eq!(p.outcome, Ok(PermissionStatus::Granted));
            },
            ("save", Operation::Update(_)) => saved = actor,
            ("resume", Operation::Update(_)) => {
                assert_ne!(actor, saved);
                for scope in [Some(actor.clone()), Some(saved.take()), None] {
                    let TypedReply::PluginIds(ids) = callback(scope, None, json!("GetPluginIds"))?
                    else {
                        panic!("expected IDs")
                    };
                    assert_eq!((ids.plugin_id.get(), ids.client_id.get()), (1, 2));
                }
                let TypedReply::String(path) = callback(Some(actor), None, json!("GetLayoutDir"))?
                else {
                    panic!("expected layout directory")
                };
                assert_eq!(path, "/fixture/layouts");
            },
            ("held", Operation::Update(_)) => {
                callback(Some(actor), None, json!("GetPluginIds"))?;
                panic!("host replied after interrupt")
            },
            ("message", Operation::Message(m)) => {
                assert_eq!(m.name, "A");
                assert_eq!(m.payload, "payload");
            },
            ("render" | "frame", Operation::Render(r)) => {
                assert_eq!((r.rows, r.columns), (5, 40));
                value = if step == "frame" {
                    Value::Frame("settled".into())
                } else {
                    Value::Unchanged
                };
            },
            ("status" | "pending", Operation::UnloadStatus) => {
                value = Value::Status(Status {
                    finished: step == "status" && mode != "host-pending",
                })
            },
            ("tick", Operation::Tick)
            | ("unload", Operation::Unload)
            | ("cancel", Operation::Cancel) => {},
            (_, op) => panic!("expected {step}, got {op:?}"),
        }
        let mut f = Finished::success(id, value);
        f.busy = worker.then_some(step == "message");
        f.render_requested =
            !worker && matches!(step, "tick" | "resume" | "answer" | "lone answer");
        CODEC.write_json(output, &RunnerMessage::Finished(f))?;
    }
    // Keep the process alive through the host's final validated read.
    assert!(input.read_exact(&mut [0; 1]).is_err());
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod registry {
    use super::*;
    use std::{env, fs, os::unix::ffi::OsStrExt};
    type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
    fn hold() -> ! {
        loop {
            unsafe {
                libc::pause();
            }
        }
    }
    pub(super) fn run(mode: &str) -> Result<()> {
        if mode == "registry-test-child" {
            unsafe {
                libc::alarm(120);
            }
            println!("{} {}", std::process::id(), unsafe { libc::getpgrp() });
            io::stdout().flush()?;
            hold()
        }
        // Bound every wait, including an abandoned test rendezvous.
        unsafe {
            libc::alarm(45);
        }
        if mode == "registry-member" || mode == "registry-leader" {
            println!("{}", unsafe { libc::getpgrp() });
            io::stdout().flush()?;
            io::stdin().read_exact(&mut [0])?;
            std::process::exit(23);
        }
        let cwd = env::current_dir()?.canonicalize()?;
        {
            // Enumerate before opening observation files. The iterator owns one fd.
            let directory = if cfg!(target_os = "linux") {
                "/proc/self/fd"
            } else {
                "/dev/fd"
            };
            let fds = fs::read_dir(directory)?
                .map(|item| {
                    item.unwrap()
                        .file_name()
                        .to_string_lossy()
                        .parse::<i32>()
                        .unwrap()
                })
                .collect::<Vec<_>>();
            for fd in fds.into_iter().filter(|fd| *fd > 2) {
                assert_eq!(
                    unsafe { libc::fcntl(fd, libc::F_GETFD) },
                    -1,
                    "inherited fd {fd}"
                );
            }
            assert_eq!(unsafe { libc::getpgrp() }, std::process::id() as i32);
        }
        let args = env::args_os()
            .map(|arg| arg.as_bytes().to_vec())
            .collect::<Vec<_>>();
        let observation = json!({
            "args":args,"cwd":cwd,"exe":env::current_exe()?.canonicalize()?,
            "id":env::var("YINZ_PLUGIN_ID").ok(),"key":env::var("YINZ_PLUGIN_RUNNER").ok(),
            "sentinel":env::var("YINZ_FIXTURE_SENTINEL").ok(),
            "bytes":env::var_os("YINZ_FIXTURE_BYTES").map(|x|x.as_bytes().to_vec())
        });
        let marker = || -> io::Result<()> {
            io::stderr().write_all(b"unique-prefix\n")?;
            io::stderr().flush()
        };
        if mode == "registry-exit" {
            marker()?;
            std::process::exit(23);
        }
        if mode == "registry-closed" {
            marker()?;
            assert_eq!(unsafe { libc::close(0) }, 0);
            fs::write("closed", b"ready")?;
            hold()
        }
        let mut input = io::stdin().lock();
        let mut output = io::stdout().lock();
        let HostMessage::Hello(hello) = CODEC.read_json(&mut input)? else {
            panic!("expected Hello")
        };
        assert_eq!(hello.versions, [1]);
        assert!(hello.host.extensions.is_empty());
        assert_eq!(hello.exchange_id, 1);
        let mut ready = Ready::fixture();
        ready.runner.name = "script".into();
        ready.runner.version = "2".into();
        match mode {
            "registry-silent" => return Ok(()),
            "registry-late" => {
                marker()?;
                io::stderr().write_all(b"late\xff")?;
                return Ok(());
            },
            "registry-overflow" => {
                marker()?;
                io::stderr().write_all(&[b'X'; 65536])?;
                return Ok(());
            },
            "registry-version" => {
                marker()?;
                ready.version = 2;
            },
            "registry-malformed" => {
                marker()?;
                CODEC.write_payload(&mut output,br#"{"Ready":{"exchange_id":1,"version":1,"runner":{"name":"script","version":"2"},"capabilities":null}}"#)?;
                output.flush()?;
                hold()
            },
            "registry-expire" | "registry-cancel" => {
                marker()?;
                output.write_all(&[0])?;
                output.flush()?;
                hold()
            },
            _ => {},
        }
        CODEC.write_json(&mut output, &RunnerMessage::Ready(ready))?;
        output.flush()?;
        if mode == "registry-version" {
            hold();
        }
        let HostMessage::Initialize(init) = CODEC.read_json(&mut input)? else {
            panic!("Initialize")
        };
        assert_eq!(init.plugin.id, 1);
        assert_ne!(init.plugin.generation, 0);
        assert_eq!(init.role, Role::Parent);
        assert_eq!(
            init.plugin.location,
            RunPluginLocation::File("test-plugin.kdl".into())
        );
        assert!(
            !init.server.binary.is_empty()
                && init.server.session.is_some()
                && init.server.incarnation.is_some()
        );
        {
            assert_eq!(init.root, cwd);
            assert_eq!(init.runner, json!([17,{"opaque":true}]));
            assert_eq!(
                init.entry,
                (observation["key"] != "exec").then(|| cwd.join("entry.data"))
            );
            assert_eq!(observation["id"], "1");
        }
        fs::write(
            init.root.join("observed.json"),
            json!({"entry":observation,"init":init}).to_string(),
        )?;
        CODEC.write_json(
            &mut output,
            &RunnerMessage::Finished(Finished::success(init.exchange_id, Value::Unit)),
        )?;
        output.flush()?;
        while let Ok(HostMessage::Call(call)) = CODEC.read_json(&mut input) {
            assert_eq!(call.generation, init.plugin.generation);
            if mode == "registry-call" {
                output.write_all(&[0])?;
                output.flush()?;
                hold();
            }
            let mut reply = Finished::success(call.exchange_id, Value::Unit);
            reply.loaded = matches!(call.operation, Operation::Load(_));
            reply.render_requested = matches!(call.operation, Operation::Tick);
            CODEC.write_json(&mut output, &RunnerMessage::Finished(reply))?;
            output.flush()?;
        }
        Ok(())
    }
}

// A test controls exactly when the peer may proceed or exit, independently of stdin.
fn gate(label: &str) -> io::Result<u8> {
    let socket = std::os::unix::net::UnixDatagram::bind(label)?;
    socket.set_read_timeout(Some(std::time::Duration::from_secs(40)))?;
    socket.send_to(label.as_bytes(), "control")?;
    let mut byte = [0];
    socket.recv(&mut byte)?;
    Ok(byte[0])
}

fn registration_commands(pattern: &str) -> [Json; 3] {
    [
        json!("InterceptKeyPresses"),
        json!({"RegisterDefaultKeybindings":
            r#"keybinds { normal { bind "Alt x" { NoOp; }; }; }"#
        }),
        json!({"SetPaneRegexHighlights":[{"Terminal":1},[{
            "pattern":pattern, "style":"Emphasis0", "layer":"Hint",
            "context":{}, "on_hover":false, "bold":false,
            "italic":false, "underline":true
        }]]}),
    ]
}

/// The `SetCommands` request a test left in the plugin's directory.
fn named_commands() -> Result<Json, Box<dyn std::error::Error>> {
    Ok(json!({"SetCommands": serde_json::from_slice::<Json>(&std::fs::read("commands.json")?)?}))
}

/// How the host answered a `SetCommands`, as a log line.
fn named_commands_outcome<E: std::fmt::Display>(reply: Result<Json, E>) -> String {
    match reply {
        Ok(reply) => {
            assert_eq!(reply, Json::Null);
            "commands set".into()
        },
        Err(reason) => format!("commands refused: {reason}"),
    }
}

fn manifest(
    mode: &str,
    init: Initialize,
    input: &mut impl Read,
    output: &mut impl Write,
) -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::current_dir()?;
    assert_eq!(root, init.root);
    let worker = match &init.role {
        Role::Parent => None,
        Role::Worker(worker) => Some(worker.name.as_str()),
    };
    assert_ne!(init.plugin.generation, 0);
    assert!(!init.server.binary.is_empty());
    assert_eq!(init.runner, Json::Null);
    let local = std::env::args().nth(1).as_deref() == Some("manifest-local");
    let mut args = std::env::args().skip(2);
    let mut label = args.next().expect("label");
    let session_test = mode.starts_with("manifest-test-");
    if mode == "manifest-test-custom" {
        assert_eq!(
            init.plugin.location,
            RunPluginLocation::File(root.join("plugin.kdl"))
        );
        let entry = root.join("entry.data");
        assert_eq!(init.entry.as_ref(), Some(&entry));
        assert_eq!(args.next().as_deref(), Some("$literal *"));
        assert_eq!(args.next().as_deref(), entry.to_str());
        assert_eq!(std::env::var("SELECTED")?, "explicit value");
        assert!(std::env::var_os("UNRELATED").is_none());
        assert_eq!(std::env::current_exe()?.canonicalize()?, root.join("peer"));
    } else if mode == "manifest-configured" {
        assert!(matches!(init.plugin.location, RunPluginLocation::Git(_)));
        let entry = root.join("entry.data");
        assert_eq!(init.entry.as_ref(), Some(&entry));
        assert_eq!(args.next().as_deref(), entry.to_str());
    } else if mode == "manifest-workers-stop-git" {
        assert!(matches!(init.plugin.location, RunPluginLocation::Git(_)));
        assert_eq!(init.entry, None);
    } else {
        if local {
            let entry = root.join("entry.data");
            assert_eq!(init.entry.as_ref(), Some(&entry));
            assert_eq!(args.next().as_deref(), entry.to_str());
            label = root.file_name().unwrap().to_str().unwrap().to_owned();
        } else {
            assert_eq!(init.entry, None);
        }
        assert_eq!(
            init.plugin.location,
            RunPluginLocation::File(root.join("plugin.kdl"))
        );
    }
    assert!(args.next().is_none());
    if mode.contains("-workers") || mode == "manifest-configured" {
        assert_eq!(std::env::var("YINZ_PLUGIN_ID")?, init.plugin.id.to_string());
        assert_eq!(
            std::env::var("YINZ_PLUGIN_RUNNER")?,
            if init.entry.is_some() {
                "example"
            } else {
                "exec"
            }
        );
    }
    let path = worker.map_or_else(
        || "calls".to_owned(),
        |_| format!("worker-{}", init.plugin.generation),
    );
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    if let Some(name) = worker {
        writeln!(log, "worker {name} {}", std::process::id())?;
    }
    writeln!(
        log,
        "init {label} {} {}",
        init.plugin.id, init.plugin.generation
    )?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if matches!(mode, "manifest-hang" | "manifest-keyboard") {
        assert_eq!(unsafe { libc::getpgrp() }, std::process::id() as i32);
        writeln!(log, "process {} {}", std::process::id(), unsafe {
            libc::getppid()
        })?;
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let _member = if session_test {
        use std::{
            io::BufRead,
            process::{Command, Stdio},
        };
        // The supervisor must retire this member even if the leader sees EOF.
        unsafe {
            libc::alarm(120);
        }
        let mut child = Command::new(std::env::current_exe()?)
            .arg("registry-test-child")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut line = String::new();
        io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut line)?;
        let leader = std::process::id();
        assert_eq!(line.trim(), format!("{} {leader}", child.id()));
        assert_eq!(unsafe { libc::getpgrp() }, leader as i32);
        std::fs::write("group.tmp", format!("{leader} {line}"))?;
        std::fs::rename("group.tmp", "group")?;
        Some(child)
    } else {
        None
    };
    let mut id = 2;
    let forbidden = |id| {
        RunnerMessage::HostCall(HostCall {
            exchange_id: id,
            actor: None,
            permission_id: None,
            command: json!("GetPluginIds"),
        })
    };
    if mode == "manifest-exit" {
        eprintln!("INITIALIZE_EXIT_SUFFIX");
        std::process::exit(26);
    }
    if mode == "manifest-init-host" {
        CODEC.write_json(output, &forbidden(id))?;
        let _: HostMessage = CODEC.read_json(input)?;
        return Ok(());
    }
    let mut initial = Finished::success(id, Value::Unit);
    if worker.is_some() {
        if mode == "manifest-configured" {
            eprintln!("configured worker ready");
        }
        initial.busy = Some(mode == "manifest-workers-busy");
        initial.worker_init = Some(WorkerInit {
            phase: Phase::Bind,
            eval: Capture {
                output: "worker module".to_string().into(),
                diagnostics: Port::default(),
            },
        });
        initial.output = "worker bind".to_string().into();
        if mode == "manifest-workers-init-error" {
            initial.value = Err("worker initialization refused".into());
        }
    }
    if mode == "manifest-logs" {
        eprintln!("stderr-{label}");
        initial.output = format!("output-{label}\nsecond-{label}").into();
        initial.diagnostics = format!("diagnostic-{label}").into();
    }
    CODEC.write_json(output, &RunnerMessage::Finished(initial))?;
    let mut count = 0;
    let mut changed = false;
    let mut last_payload = String::new();
    let mut loaded = false;
    let mut described = false;
    let mut dirty = false;
    while let Ok(HostMessage::Call(call)) = CODEC.read_json(input) {
        id += 1;
        assert_eq!(call.exchange_id, id);
        assert_eq!(call.generation, init.plugin.generation);
        let mut value = Value::Unit;
        let mut redraw = false;
        let mut callback = |command, permission_id| -> Result<_, Box<dyn std::error::Error>> {
            CODEC.write_json(
                output,
                &RunnerMessage::HostCall(HostCall {
                    exchange_id: id,
                    actor: Some(call.actor.clone()),
                    permission_id,
                    command,
                }),
            )?;
            let HostMessage::HostReply(r) = CODEC.read_json(input)? else {
                panic!()
            };
            assert_eq!(id, r.exchange_id);
            id += 1;
            assert_eq!(id, r.next_id);
            Ok(r.reply)
        };
        let mut busy = false;
        let mut rejection = false;
        let mut failure = false;
        let mut exit = false;
        if worker.is_some() {
            assert!(matches!(
                call.operation,
                Operation::Message(_)
                    | Operation::Event(_)
                    | Operation::Tick
                    | Operation::PermissionResult(_)
            ));
        }
        match call.operation {
            Operation::Message(message) => {
                let name = worker.unwrap();
                count += 1;
                writeln!(
                    log,
                    "job {count} {} {} {}",
                    message.name,
                    message.payload,
                    call.actor.as_ref().unwrap().id
                )?;
                match message.name.as_str() {
                    "register" => {
                        gate("active")?;
                        for command in registration_commands("late") {
                            callback(command, None)??;
                        }
                    },
                    "commands" => {
                        let reply = callback(named_commands()?, None)?;
                        writeln!(log, "{}", named_commands_outcome(reply))?;
                    },
                    "interrupt" => {
                        gate("active")?;
                    },
                    "crash" => return Ok(()),
                    "fail" => failure = true,
                    "reject" => rejection = true,
                    "hold" => busy = true,
                    "exit" | "busy-exit" => {
                        busy = message.name == "busy-exit";
                        exit = true;
                    },
                    "clients" => {
                        callback(json!("ListClients"), None)??;
                        busy = true;
                    },
                    "timer" => {
                        callback(json!({"SetTimeout":0.001}), None)??;
                    },
                    "reply" => {
                        callback(
                            json!({"PostMessageToPlugin":{"name":name,"payload":message.payload}}),
                            None,
                        )??;
                    },
                    "read" | "empty" if mode == "manifest-workers-overlap" => {
                        let list = if message.name == "read" {
                            json!(["ReadApplicationState"])
                        } else {
                            json!([])
                        };
                        callback(json!({"RequestPluginPermissions":list}), Some(message.name))??;
                    },
                    "permissions" => {
                        match callback(json!("GetLayoutDir"), None)? {
                            Ok(_) => writeln!(log, "read granted")?,
                            Err(error) => writeln!(log, "read denied {error}")?,
                        }
                        for (key, list) in [
                            ("read", json!(["ReadApplicationState"])),
                            ("empty", json!([])),
                        ] {
                            callback(json!({"RequestPluginPermissions":list}), Some(key.into()))??;
                        }
                        busy = true;
                    },
                    _ => {},
                }
            },
            Operation::Event(e) => writeln!(log, "event {} {}", e.event, call.actor.unwrap().id)?,
            Operation::DescribeNames => {
                assert!(!loaded && call.actor.is_none() && worker.is_none());
                writeln!(log, "names")?;
                if mode == "manifest-names-host" {
                    CODEC.write_json(output, &forbidden(id))?;
                    let _: HostMessage = CODEC.read_json(input)?;
                    return Ok(());
                }
                value = match mode {
                    "manifest-names-pane" => Value::Pane(json!(true)),
                    "manifest-names" | "manifest-describe-names" => Value::Names(json!([])),
                    _ => Value::Names(serde_json::from_slice(&std::fs::read("names.json")?)?),
                };
            },
            Operation::Describe(d) => {
                assert!(!loaded && call.actor.is_none() && mode.starts_with("manifest-describe"));
                described = true;
                writeln!(log, "describe")?;
                if mode == "manifest-describe-host" {
                    CODEC.write_json(output, &forbidden(id))?;
                    let _: HostMessage = CODEC.read_json(input)?;
                    return Ok(());
                }
                if mode == "manifest-describe-size" {
                    output.write_all(&100663297u32.to_be_bytes())?;
                    output.flush()?;
                    input.read_exact(&mut [0])?;
                    return Ok(());
                }
                value = Value::Pane(match mode {
                    "manifest-describe-object" => json!({"pane":true,"workers":[]}),
                    "manifest-describe-bad" => json!("true"),
                    "manifest-describe-false" => json!(false),
                    _ => json!(d.configuration["view"] != "off"),
                });
            },
            Operation::Load(l) => {
                assert!(!loaded);
                assert_eq!(described, mode.starts_with("manifest-describe"));
                loaded = true;
                dirty = true;
                writeln!(log, "load {}", l.initial_render)?;
                if mode == "manifest-split" {
                    io::stderr().write_all(b"first line\nsplit-\xc3")?;
                } else if mode == "manifest-crash" {
                    eprint!("partial-");
                }
                callback(
                    json!({"Subscribe":["Key","ConfigWasWrittenToDisk","BeforeClose"]}),
                    None,
                )??;
                if mode == "manifest-providers" {
                    for (label, command) in [
                        (
                            "agent",
                            json!({"RegisterAgentProvider":{"kind":"peer-agent","executable":"peer-agent"}}),
                        ),
                        (
                            "project",
                            json!({"RegisterProjectProvider":{"id":"peer-project","priority":3,"plugin_id":999,"generation":999}}),
                        ),
                    ] {
                        let kind = (&decode_command(command.clone())?).into();
                        match callback(command, None)? {
                            Ok(response) => {
                                match decode_typed_reply(&kind, response)? {
                                    TypedReply::AgentProviders(list) if label == "agent" => {
                                        assert!(list.iter().any(|p| p.kind == "peer-agent"));
                                    },
                                    TypedReply::ProjectProviders(list) if label == "project" => {
                                        assert!(list.iter().any(|p| p.id == "peer-project"
                                            && p.generation == init.plugin.generation
                                            && p.plugin_id == init.plugin.id));
                                    },
                                    _ => panic!("unexpected {label} provider reply"),
                                }
                                writeln!(log, "{label} registered")?;
                            },
                            Err(reason) => writeln!(log, "{label} denied: {reason}")?,
                        }
                    }
                }
                if mode.starts_with("manifest-commands") {
                    writeln!(log, "pid {}", std::process::id())?;
                    callback(json!({"Subscribe":["CustomMessage"]}), None)??;
                    let reply = callback(named_commands()?, None)?;
                    writeln!(log, "{}", named_commands_outcome(reply))?;
                }
                if mode.starts_with("manifest-layer") {
                    writeln!(log, "pid {}", std::process::id())?;
                    let layer = json!({"bindings":[
                        {"keys":[{"bare_key":{"Char":"j"},"key_modifiers":[]}],"actions":["NoOp"]}
                    ]});
                    let reply = callback(json!({"SetInputLayer":{"layer":layer}}), None)??;
                    assert_eq!(reply, Json::Null);
                }
                if mode == "manifest-layer-load-crash" {
                    return Ok(());
                }
                if mode == "manifest-workers-load-crash" {
                    return Ok(());
                }
                if mode == "manifest-workers-jobs" {
                    callback(json!({"Subscribe":["CustomMessage"]}), None)??;
                    callback(
                        json!({"RequestPluginPermissions":["ReadApplicationState"]}),
                        Some("parent".into()),
                    )??;
                }
                if mode == "manifest-key-crash" {
                    callback(json!({"Subscribe":["InterceptedKeyPress"]}), None)??;
                    callback(json!("InterceptKeyPresses"), None)??;
                }
                if mode == "manifest-hook" {
                    callback(json!({"Subscribe":["Hook"]}), None)??;
                }
                if let Some(pattern) = mode.strip_prefix("manifest-register-") {
                    for command in registration_commands(pattern) {
                        callback(command, None)??;
                    }
                }
                if mode == "manifest-register-load-crash" {
                    return Ok(());
                }
                if mode == "manifest-palette" {
                    assert!(callback(json!("GetLayoutDir"), None)?
                        .unwrap_err()
                        .to_string()
                        .contains("ReadApplicationState"));
                    if let Some(name) = l.configuration["instance"].as_str() {
                        label = format!("INSTANCE {name}");
                    } else if label == "CURRENT" {
                        let command = json!("GetPluginIds");
                        let kind = (&decode_command(command.clone())?).into();
                        let TypedReply::PluginIds(ids) =
                            decode_typed_reply(&kind, callback(command, None)??)?
                        else {
                            panic!()
                        };
                        label = format!("CURRENT SOURCE cwd={}", ids.initial_cwd.display());
                    }
                }
                if mode == "manifest-history" {
                    callback(json!("ListNotifications"), None)??;
                    assert!(callback(json!("CloseFocus"), None)?.is_err());
                    std::fs::write("history-ready", "ready")?;
                }
                if session_test {
                    let read = callback(json!("GetLayoutDir"), None)?;
                    if mode == "manifest-test-custom" {
                        read?;
                    } else {
                        assert!(read
                            .unwrap_err()
                            .to_string()
                            .contains("ReadApplicationState"));
                    }
                }
                if mode == "manifest-grants" {
                    callback(json!("GetLayoutDir"), None)??;
                    let denial = callback(json!("CloseFocus"), None)?.unwrap_err();
                    writeln!(log, "{denial}")?;
                    for (name, list) in [
                        ("read", json!(["ReadApplicationState"])),
                        ("empty", json!([])),
                        (
                            "mixed",
                            json!(["ReadApplicationState", "ChangeApplicationState"]),
                        ),
                    ] {
                        callback(json!({"RequestPluginPermissions":list}), Some(name.into()))??;
                    }
                    callback(json!("GetLayoutDir"), None)??;
                }
            },
            Operation::PermissionResult(p) => writeln!(
                log,
                "answer {} {:?} {}",
                p.id,
                p.outcome?,
                call.actor.unwrap().id
            )?,
            Operation::Tick => {
                writeln!(log, "tick")?;
                redraw = std::mem::take(&mut dirty);
            },
            Operation::Render(_) => {
                assert!(loaded);
                writeln!(log, "render")?;
                value = Value::Frame(format!(
                    "size {label}{};{last_payload}",
                    if changed { " edited" } else { "" }
                ));
            },
            Operation::Update(e) => {
                writeln!(log, "update {}", e.event)?;
                if mode == "manifest-commands"
                    && let Some([name, body]) =
                        e.event["CustomMessage"].as_array().map(Vec::as_slice)
                    && name == "command-result"
                {
                    writeln!(log, "result {}", body.as_str().unwrap())?;
                }
                if mode == "manifest-workers-overlap" && e.event == "ConfigWasWrittenToDisk" {
                    callback(
                        json!({"RequestPluginPermissions":[]}),
                        Some("parent".into()),
                    )??;
                }
                if mode == "manifest-workers-jobs" {
                    writeln!(log, "actor {}", call.actor.as_ref().unwrap().id)?;
                    if e.event == "ConfigWasWrittenToDisk" {
                        callback(
                            json!({"PostMessageTo":{"worker_name":"first","name":"reply","payload":"echo"}}),
                            None,
                        )??;
                    }
                }
                if mode.starts_with("manifest-commands") && e.event == "ConfigWasWrittenToDisk" {
                    let reply = callback(named_commands()?, None)?;
                    writeln!(log, "{}", named_commands_outcome(reply))?;
                }
                if mode == "manifest-split" && e.event == "ConfigWasWrittenToDisk" {
                    io::stderr().write_all(b"\xa9\nlast fragment")?;
                }
                if mode == "manifest-close" && e.event == "BeforeClose" {
                    eprintln!("CLOSE_EXIT_SUFFIX");
                    std::process::exit(27);
                }
                if mode == "manifest-crash" && e.event == "ConfigWasWrittenToDisk" {
                    eprint!("UPDATE_EXIT_SUFFIX");
                    std::process::exit(28);
                }
                if e.event.get("Hook").is_some() {
                    writeln!(log, "hook {}", call.actor.as_ref().unwrap().id)?;
                }
                if mode.starts_with("manifest-register-") && e.event.get("Key").is_some() {
                    callback(json!("InterceptKeyPresses"), None)??;
                }
                if mode == "manifest-key-crash" && e.event.get("InterceptedKeyPress").is_some() {
                    return Ok(());
                }
                if e.event == "ConfigWasWrittenToDisk" {
                    if matches!(mode, "manifest-register-crash" | "manifest-layer-crash") {
                        return Ok(());
                    }
                    if mode == "manifest-register-timeout" {
                        output.write_all(&[0])?;
                        output.flush()?;
                        input.read_exact(&mut [0])?;
                        return Ok(());
                    }
                }
                if e.event.get("Key").is_some()
                    || (!session_test && e.event == "ConfigWasWrittenToDisk")
                {
                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                    if session_test && root.join("notify").exists() {
                        std::os::unix::net::UnixDatagram::unbound()?.send_to(b"key", "notify")?;
                    }
                    changed = true;
                    redraw = true;
                }
            },
            Operation::Pipe(delivery) => {
                writeln!(log, "pipe")?;
                if mode == "manifest-commands" {
                    writeln!(
                        log,
                        "piped {} private={} actor={} payload={}",
                        delivery.message["name"].as_str().unwrap(),
                        delivery.message["is_private"],
                        call.actor.as_ref().unwrap().id,
                        delivery.message["payload"]
                    )?;
                    if delivery.message["name"] == "crash" {
                        return Ok(());
                    }
                    if let Some(id) = delivery.message.get("call") {
                        writeln!(
                            log,
                            "call {} {}",
                            id.as_str().unwrap(),
                            delivery.message["name"]
                        )?;
                        writeln!(log, "caller {}", delivery.message["source"])?;
                    }
                    // A call stays held unless its payload is an answer. `answer` can answer any
                    // call from a later message.
                    let payload = delivery.message["payload"].as_str().unwrap_or_default();
                    // `calls` are made first, so that a call can be answered after it calls others.
                    // `exit` ends the process instead.
                    let mut answer = serde_json::from_str::<Json>(payload)
                        .ok()
                        .filter(Json::is_object)
                        .unwrap_or_else(|| json!({}));
                    for command in answer["calls"].take().as_array().into_iter().flatten() {
                        let outcome = match callback(json!({"CallCommand":command}), None)? {
                            Ok(reply) => {
                                assert_eq!(reply, Json::Null);
                                "accepted".to_owned()
                            },
                            Err(reason) => format!("refused: {reason}"),
                        };
                        writeln!(log, "called {} {outcome}", command["id"])?;
                    }
                    if answer.get("exit").is_some() {
                        return Ok(());
                    }
                    if answer.get("result").is_some() {
                        if let Some(id) = delivery.message.get("call") {
                            answer["call"] = id.clone();
                        }
                        let answer = json!({"call":answer["call"],"result":answer["result"]});
                        let reply = callback(json!({"ReplyToCall":answer}), None)??;
                        assert_eq!(reply, Json::Null);
                    }
                }
                if mode == "manifest-history" {
                    let pipe = &delivery.message["source"]["Cli"];
                    let command = json!("ListNotifications");
                    let kind = (&decode_command(command.clone())?).into();
                    let TypedReply::Notifications(entries) =
                        decode_typed_reply(&kind, callback(command, None)??)?
                    else {
                        panic!()
                    };
                    callback(
                        json!({"CliPipeOutput":[pipe,serde_json::to_string(&entries)?]}),
                        None,
                    )??;
                    callback(json!({"UnblockCliPipeInput":pipe}), None)??;
                }
                if delivery.message["name"] == "refresh"
                    && let Some(payload) = delivery.message["payload"].as_str()
                {
                    last_payload = payload.to_owned();
                    redraw = true;
                }
            },
            Operation::Unload => {
                writeln!(log, "unload")?;
                if matches!(mode, "manifest-workers-stop" | "manifest-workers-stop-git") {
                    gate("closing")?;
                }
                if mode == "manifest-hang" {
                    writeln!(log, "hanging unload {}", std::process::id())?;
                    input.read_exact(&mut [0])?;
                    return Ok(());
                }
            },
            Operation::UnloadStatus => value = Value::Status(Status { finished: true }),
            Operation::Cancel => writeln!(log, "cancel")?,
            Operation::RetireClient(_) => {},
            other => panic!("unexpected {other:?}"),
        }
        let duplicate =
            matches!(&value, Value::Names(names) if names == &json!(["first", "first"]));
        let mut finished = Finished::success(id, value);
        if duplicate {
            finished.output = "roster display".to_owned().into();
            finished.diagnostics = "roster diagnostic".to_owned().into();
        }
        finished.render_requested = redraw;
        finished.loaded = loaded;
        finished.busy = worker.map(|_| busy);
        if rejection {
            finished.diagnostics = "rejected fixture job".to_string().into();
        }
        if failure {
            finished.value = Err("terminal fixture failure".into());
        }
        CODEC.write_json(output, &RunnerMessage::Finished(finished))?;
        if exit {
            output.flush()?;
            if gate(&format!("exit-{}", init.plugin.generation))? == b'x' {
                std::process::exit(28);
            }
        }
    }
    Ok(())
}

// Deliberately violate individual turns without using Session on the peer side.
fn postcard_peer(
    mode: &str,
    mut ready: Ready,
    input: &mut impl Read,
    output: &mut impl Write,
) -> Result<(), Box<dyn std::error::Error>> {
    use yinz_plugin_protocol::postcard::{Codec, Handshake, CAPABILITY, MESSAGE_CAPABILITY};
    let pane = matches!(mode, "postcard-pane" | "postcard-no-render");
    if pane {
        ready.capabilities.push("describe".into());
    }
    if mode == "postcard-no-pipe" {
        ready.capabilities.push("pipe".into());
    }
    ready.capabilities.push(
        if mode == "postcard-near" {
            "yinz-postcard/10"
        } else {
            CAPABILITY
        }
        .into(),
    );
    if mode != "postcard-original" {
        ready.capabilities.push(MESSAGE_CAPABILITY.into());
    }
    let handshake = Handshake::after_ready(&ready);
    CODEC.write_json(output, &RunnerMessage::Ready(ready))?;
    let codec = if matches!(
        mode,
        "postcard-near" | "postcard-original" | "postcard-force" | "postcard-stale-force"
    ) {
        Codec::Json
    } else {
        let handshake = handshake.unwrap();
        let control = FrameCodec::new(handshake.limit());
        let offer: Json = control.read_json(input)?;
        let mut inventory = offer["PostcardMessages"].clone();
        assert_eq!(inventory["exchange_id"], 1);
        match mode {
            "postcard-decline" | "postcard-stale-decline" => {
                inventory["envelope"] = json!(2);
                control.write_json(output, &json!({"PostcardDecline":inventory}))?;
                Codec::Json
            },
            "postcard-invalid" | "postcard-oversize" | "postcard-timeout" => {
                if mode == "postcard-invalid" {
                    control.write_json(output,&json!({"PostcardSelection":{"runner":inventory,"selected":[],"secret-payload":true}}))?;
                } else if mode == "postcard-oversize" {
                    output.write_all(&(handshake.limit() as u32 + 1).to_be_bytes())?;
                    output.flush()?;
                }
                assert_eq!(input.read(&mut [0])?, 0);
                return Ok(());
            },
            mode if mode.starts_with("postcard-no-") => {
                // The parent completes Initialize before its child starts.
                // Only the child lacks a worker delivery path.
                let missing = match mode {
                    "postcard-no-render" => Some(13..14),
                    "postcard-no-pipe" => Some(14..15),
                    "postcard-no-message" if std::path::Path::new("calls").exists() => Some(19..20),
                    "postcard-no-event" if std::path::Path::new("calls").exists() => Some(300..500),
                    _ => None,
                };
                if let Some(ids) = missing {
                    inventory["revisions"]
                        .as_array_mut()
                        .unwrap()
                        .retain(|r| !ids.contains(&r["id"].as_u64().unwrap()));
                }
                // The host offered the full local registry. Compute the same
                // intersection in reverse, then advertise the reduced inventory.
                let reduced = control.encode_json(&json!({"PostcardMessages": inventory}))?;
                let (selection, n) = handshake.respond(&reduced)?;
                let mut response: Json = control.read_json(&mut selection.as_slice())?;
                response["PostcardSelection"]["runner"] = inventory;
                control.write_json(output, &response)?;
                Codec::Postcard(n.unwrap())
            },
            _ => {
                let (selection, n) = handshake.respond(&control.encode_json(&offer)?)?;
                output.write_all(&selection)?;
                output.flush()?;
                Codec::Postcard(n.unwrap())
            },
        }
    };
    let read = |input: &mut dyn Read| codec.decode_host(&CODEC.read_payload(&mut &mut *input)?);
    let mut send = |msg| -> Result<(), Box<dyn std::error::Error>> {
        output.write_all(&codec.encode_runner(&msg, MAX_FRAME)?)?;
        output.flush()?;
        Ok(())
    };
    let HostMessage::Initialize(init) = read(input)? else {
        panic!("expected Initialize")
    };
    assert_eq!(init.exchange_id, 2);
    if pane || mode.starts_with("postcard-no-") {
        assert_eq!(init.role, Role::Parent);
        let mut log = std::fs::File::create("calls")?;
        writeln!(log, "init")?;
        send(RunnerMessage::Finished(Finished::success(2, Value::Unit)))?;
        while let Ok(HostMessage::Call(call)) = read(input) {
            let mut finished = Finished::success(call.exchange_id, Value::Unit);
            match call.operation {
                Operation::DescribeMap { .. } => {
                    writeln!(log, "describe")?;
                    finished.value = Ok(Value::Pane(json!(pane)));
                },
                Operation::ConfiguredLoad { .. } => {
                    writeln!(log, "load")?;
                    finished.loaded = true;
                },
                Operation::Tick => {
                    finished.loaded = true;
                    finished.render_requested = pane;
                },
                Operation::Render(_) => finished.value = Ok(Value::Frame("size ready;".into())),
                Operation::Unload | Operation::Cancel => {},
                Operation::UnloadStatus => {
                    finished.value = Ok(Value::Status(Status { finished: true }))
                },
                other => panic!("unexpected {other:?}"),
            }
            send(RunnerMessage::Finished(finished))?;
        }
        return Ok(());
    }
    if mode.starts_with("postcard-stale") {
        let worker = matches!(init.role, Role::Worker(_));
        let mut finished = Finished::success(2, Value::Unit);
        if worker {
            finished.busy = Some(false);
            finished.worker_init = Some(WorkerInit {
                phase: Phase::Bind,
                eval: Capture {
                    output: Port::default(),
                    diagnostics: Port::default(),
                },
            });
        }
        send(RunnerMessage::Finished(finished))?;
        let HostMessage::Call(call) = read(input)? else {
            panic!("expected Tick")
        };
        assert_eq!(call.exchange_id, 3);
        assert!(matches!(call.operation, Operation::Tick));
        let actor = call.actor.unwrap();
        let mut stale = actor.clone();
        stale.generation = Some("00000000-0000-0000-0000-000000000000".into());
        let request = |id, actor| {
            RunnerMessage::HostCall(HostCall {
                exchange_id: id,
                actor: Some(Some(actor)),
                permission_id: None,
                command: if worker {
                    json!("GetYinzVersion")
                } else {
                    json!({"Subscribe":["InputReceived"]})
                },
            })
        };
        for (id, scope) in [(3, stale), (4, actor.clone())] {
            send(request(id, scope))?;
            let HostMessage::HostReply(r) = read(input)? else {
                panic!("expected HostReply")
            };
            assert_eq!((r.exchange_id, r.next_id), (id, id + 1));
            if id == 3 {
                assert!(r
                    .reply
                    .unwrap_err()
                    .contains("unknown plugin acting attachment"));
            } else if worker {
                assert!(r.reply.unwrap().is_string());
            } else {
                assert_eq!(r.reply.unwrap(), Json::Null);
            }
        }
        // This grant has already produced a success. No second effect is legal.
        send(request(4, actor))?;
    } else if mode == "postcard-forbidden" {
        send(RunnerMessage::HostCall(HostCall {
            exchange_id: 2,
            actor: None,
            permission_id: None,
            command: json!("GetPluginIds"),
        }))?;
        let HostMessage::HostReply(reply) = read(input)? else {
            panic!("expected denial")
        };
        assert_eq!((reply.exchange_id, reply.next_id), (2, 3));
        assert!(reply.reply.is_err());
    } else {
        send(RunnerMessage::Finished(Finished::success(2, Value::Unit)))?;
        if mode == "postcard-duplicate" {
            let HostMessage::Call(c) = read(input)? else {
                panic!("expected call")
            };
            assert_eq!(c.exchange_id, 3);
            send(RunnerMessage::Finished(Finished::success(2, Value::Unit)))?;
        } else if mode == "postcard-render" {
            for (id, value) in [(3, Value::Frame(String::new())), (4, Value::Unchanged)] {
                let HostMessage::Call(c) = read(input)? else {
                    panic!("expected render")
                };
                assert_eq!(c.exchange_id, id);
                assert!(matches!(c.operation, Operation::Render(_)));
                send(RunnerMessage::Finished(Finished::success(id, value)))?;
            }
        }
    }
    assert_eq!(input.read(&mut [0])?, 0);
    Ok(())
}
