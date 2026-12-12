//! Independent, bounded public peer. Deliberately no host session implementation.
use std::io::{self, Read, Write};
use yinz_plugin_protocol::{decode_command, decode_typed_reply, v1::*, TypedReply};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mode = std::env::args().nth(1).expect("script");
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
    match mode.as_str() {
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
