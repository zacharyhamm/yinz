use super::*;
use client::{
    runner::{with_startup_probe, CommandLaunch, Payload},
    Observation,
};
use serde_json::json;
use std::{ffi::OsString, sync::atomic::AtomicUsize};
use yinz_plugin_protocol::postcard::{CAPABILITY, FORCE_JSON, TEST_POSTCARD};

fn actor() -> Actor {
    Actor {
        id: 7,
        generation: Some("12345678-1234-1234-1234-123456789abc".into()),
    }
}

fn start(mode: &str, calls: Arc<AtomicUsize>) -> Result<Client> {
    start_with_policy(mode, calls, mode == "postcard-force")
}

fn start_with_policy(mode: &str, calls: Arc<AtomicUsize>, force_json: bool) -> Result<Client> {
    let sdk = matches!(mode, "manifest-sdk" | "deferred");
    start_peer(mode, sdk, force_json, move |scope, permission, command| {
        let command = command.decode()?;
        assert!(sdk, "unexpected callback");
        assert_eq!(scope, Some(actor()));
        assert_eq!(permission, None);
        assert_eq!(
            yinz_plugin_protocol::reply_model(&CommandType::from(&command)),
            yinz_plugin_protocol::ReplyModel::Unit
        );
        calls.fetch_add(1, Ordering::Relaxed);
        Granted::new(CommandType::from(&command), TypedReply::Unit(()))
    })
}

fn start_peer(
    mode: &str,
    sdk: bool,
    force_json: bool,
    host: impl FnMut(Option<Actor>, Option<String>, PendingCommand<'_>) -> Result<Granted>
        + Send
        + 'static,
) -> Result<Client> {
    let program = std::env::var_os(if sdk {
        "YINZ_TEST_SDK_RUNNER"
    } else {
        "YINZ_TEST_V1_RUNNER"
    })
    .unwrap();
    let mut inherited = BTreeMap::new();
    if mode != "postcard-default" {
        inherited.insert(TEST_POSTCARD.into(), "1".into());
    }
    if force_json {
        inherited.insert(FORCE_JSON.into(), "1".into());
    }
    Client::command(
        CommandLaunch {
            program: Path::new(&program),
            root: Path::new("/"),
            args: &[OsString::from(mode)],
            label: "test",
            id: "9".into(),
            overlay: Default::default(),
            inherited,
        },
        Default::default(),
        host,
        |_| Ok(()),
    )
}

fn initialize(client: &mut Client, worker: bool) -> Result<()> {
    let mut group = client.group();
    group
        .initialize(
            Initialization {
                plugin: v::Plugin {
                    id: 9,
                    generation: if worker { 33 } else { 22 },
                    location: v::RunPluginLocation::File("/plugin.kdl".into()),
                },
                role: if worker {
                    v::Role::Worker(v::Worker {
                        name: "echo".into(),
                    })
                } else {
                    v::Role::Parent
                },
                server: v::ServerMetadata {
                    binary: "yinz".into(),
                    session: Some("fixture".into()),
                    incarnation: None,
                },
            },
            Payload {
                root: "/".into(),
                entry: None,
                runner: Value::Null,
            },
        )?
        .result
        .map_err(EvalError::into_error)?;
    assert_eq!(group.binding_pending(), worker);
    if worker {
        assert!(!group.bind_worker()?.result?.busy);
    }
    Ok(())
}

fn turn(client: &mut Client, op: Op) -> Result<LifecycleResult> {
    client.group().call(Some(Entry::Enter(actor())), op)?.result
}

#[test]
fn postcard_sdk_parent_and_worker_callbacks_and_cleanup() -> Result<()> {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut parent = start("manifest-sdk", calls.clone())?;
    assert_eq!(parent.codec(), CAPABILITY);
    initialize(&mut parent, false)?;
    assert_eq!(parent.group().describe_names()?.result?, ["echo"]);
    assert!(
        !parent
            .group()
            .describe(BTreeMap::from([("key".into(), "value".into())]))?
            .result?
    );
    let mut worker = start("manifest-sdk", calls.clone())?;
    assert_eq!(worker.codec(), CAPABILITY);
    initialize(&mut worker, true)?;
    assert!(
        turn(
            &mut parent,
            Op::Load(v::Load {
                configuration: json!({}),
                initial_render: false
            })
        )?
        .loaded
    );
    turn(
        &mut parent,
        Op::Update(v::Event {
            event: json!("ConfigWasWrittenToDisk"),
        }),
    )?;
    assert!(
        turn(
            &mut worker,
            Op::Message(v::Message {
                name: "reverse".into(),
                payload: "rust".into()
            })
        )?
        .busy
    );
    assert!(
        !turn(
            &mut worker,
            Op::Event(v::Event {
                event: json!({"Timer":0.0})
            })
        )?
        .busy
    );
    let mut group = parent.group();
    let result = group.call(
        Some(Entry::Enter(actor())),
        Op::Update(v::Event {
            event: json!({"CustomMessage":["answer","tsur"]}),
        }),
    )?;
    result.result?;
    assert!(result.logs.contains("tsur for client 7 generation 22"));
    group
        .call(Some(Entry::Enter(actor())), Op::Unload)?
        .result?;
    assert_eq!(
        group.call(None, Op::UnloadStatus)?.result?.unloaded,
        Some(true)
    );
    group
        .call(Some(Entry::Restore(actor())), Op::Cancel)?
        .result?;
    assert!(calls.load(Ordering::Relaxed) >= 5);
    Ok(())
}

fn deferred(force_json: bool) -> Result<Client> {
    let mut parent = start_with_policy("deferred", Arc::default(), force_json)?;
    assert_eq!(
        parent.codec(),
        if force_json { "json/1" } else { CAPABILITY }
    );
    initialize(&mut parent, false)?;
    turn(
        &mut parent,
        Op::ConfiguredLoad {
            configuration: BTreeMap::new(),
            initial_render: true,
        },
    )?;
    Ok(parent)
}

fn render() -> Op {
    Op::Render(v::Render {
        rows: 3,
        columns: 4,
    })
}

fn message(tag: &str, value: &str) -> Op {
    Op::Update(v::Event {
        event: json!({"CustomMessage":[tag, value]}),
    })
}

#[test]
fn postcard_near_limit_command_completes_on_revision_two() -> Result<()> {
    let mut parent = deferred(false)?;
    turn(&mut parent, message("render", "near-limit-command"))?;
    turn(&mut parent, render())?;
    // With the first SDK token at generation 22 the revision 2 fallback
    // fits with ten bytes to spare. The revision 1 wrapper costs 21 bytes.
    let context = [
        ("k".into(), "x".repeat((4 << 20) - 135)),
        ("yinz.sdk.request".into(), "yinz.sdk:22:1".into()),
    ]
    .into();
    let event = encode_for(
        &[],
        &Event::RunCommandResult(Some(0), vec![], vec![], context),
    )?;
    assert!(turn(&mut parent, Op::Update(v::Event { event }))?.render_requested);
    assert_eq!(turn(&mut parent, render())?.frame.as_deref(), Some("done"));
    Ok(())
}

#[test]
fn postcard_oversized_completions_settle_same_size_renders() -> Result<()> {
    let mut parent = deferred(false)?;
    turn(&mut parent, message("large-context", ""))?;
    turn(&mut parent, message("render", "F"))?;
    assert_eq!(turn(&mut parent, render())?.frame.as_deref(), Some("F"));
    for (n, pending, size, expected) in [
        (1, "X", 3 << 20, "X"),
        (2, "web", 3 << 20, "result exceeds Postcard limits"),
        (3, "web", 64, "received 64 bytes"),
    ] {
        turn(&mut parent, message("render", pending))?;
        assert_eq!(turn(&mut parent, render())?.frame.as_deref(), Some("F"));
        let context = [("yinz.sdk.request".into(), format!("yinz.sdk:22:{n}"))].into();
        let body = vec![0; size];
        let result = if pending == "X" {
            Event::RunCommandResult(Some(0), body, vec![], context)
        } else {
            Event::WebRequestResult(
                200,
                [("header".into(), "value".into())].into(),
                body,
                context,
            )
        };
        let event = encode_for(&[], &result)?;
        assert!(turn(&mut parent, Op::Update(v::Event { event }))?.render_requested);
        assert_eq!(
            turn(&mut parent, render())?.frame.as_deref(),
            Some(expected)
        );
        turn(&mut parent, message("refresh", "F"))?;
        assert_eq!(turn(&mut parent, render())?.frame.as_deref(), Some("F"));
    }
    Ok(())
}

#[test]
fn postcard_oversized_named_reply_keeps_id_and_ordinary_skip() -> Result<()> {
    let mut parent = deferred(false)?;
    // A normal oversized message still skips without spending the grant.
    let quotes = "\"".repeat(1 << 20);
    let reply = json!({"id":"call","result":{"Ok":quotes}}).to_string();
    let err = turn(&mut parent, message("render", &reply)).unwrap_err();
    assert!(err.is::<NotSent>());
    turn(&mut parent, message("command-result", &reply))?;
    let frame = turn(&mut parent, render())?.frame.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&frame)?,
        json!({
            "id":"call", "result":{"Err":{"kind":"failed","message":"the reply is too large"}}
        })
    );
    let mut parent = deferred(true)?;
    turn(&mut parent, message("command-result", &reply))?;
    assert_eq!(
        turn(&mut parent, render())?.frame.as_deref(),
        Some(reply.as_str())
    );
    Ok(())
}

#[test]
fn postcard_fallback_and_fresh_selection() -> Result<()> {
    for mode in [
        "postcard-default",
        "postcard-force",
        "postcard-near",
        "postcard-decline",
        "postcard-render",
    ] {
        let mut client = start(mode, Arc::default())?;
        let binary = mode == "postcard-render";
        assert_eq!(client.codec(), if binary { CAPABILITY } else { "json/1" });
        initialize(&mut client, false)?;
        if binary {
            let render = || {
                Op::Render(v::Render {
                    rows: 2,
                    columns: 3,
                })
            };
            assert_eq!(turn(&mut client, render())?.frame, Some(String::new()));
            assert_eq!(turn(&mut client, render())?.frame, None);
        }
    }
    Ok(())
}

#[test]
fn postcard_invalid_selection_and_oversized_header_retire() {
    for (mode, reason) in [
        ("postcard-invalid", "invalid Postcard"),
        ("postcard-oversize", "65536"),
    ] {
        let err = start(mode, Arc::default()).err().unwrap();
        let message = format!("{err:#}");
        assert!(message.contains(reason), "{message}");
        assert!(!message.contains("secret-payload"));
    }
}

#[test]
fn postcard_offer_uses_original_deadline() {
    let error = with_startup_probe(
        move |runtime, _, deadline| {
            let reads = AtomicUsize::new(0);
            let expired = AtomicBool::new(false);
            runtime.observe(move |event| {
                match event {
                    Observation::Receive(d) => {
                        assert_eq!(deadline, d);
                        reads.fetch_add(1, Ordering::Relaxed);
                    },
                    Observation::Blocked if reads.load(Ordering::Relaxed) == 2 => {
                        expired.store(true, Ordering::Relaxed)
                    },
                    _ => {},
                }
                if expired.load(Ordering::Relaxed) {
                    deadline + Duration::from_secs(1)
                } else {
                    Instant::now()
                }
            });
            Box::new(|r| assert!(r.reaped_status()().is_some()))
        },
        || start("postcard-timeout", Arc::default()),
    )
    .err()
    .unwrap();
    assert!(format!("{error:#}").contains("deadline"), "{error:#}");
}

#[test]
fn postcard_forbidden_or_duplicate_grant_stays_retired() -> Result<()> {
    for mode in ["postcard-forbidden", "postcard-duplicate"] {
        let mut client = start(mode, Arc::default())?;
        let result = initialize(&mut client, false);
        if mode == "postcard-forbidden" {
            assert!(format!("{:#}", result.unwrap_err()).contains("forbidden HostCall"));
        } else {
            result?;
            assert!(format!("{:#}", turn(&mut client, Op::Tick).unwrap_err()).contains("grant"));
        }
        assert!(client.test_runtime().reaped_status()().is_some());
        assert!(turn(&mut client, Op::Tick).is_err());
    }
    Ok(())
}

#[test]
fn postcard_interrupted_write_never_replays_the_grant() -> Result<()> {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut client = start("manifest-sdk", calls.clone())?;
    initialize(&mut client, false)?;
    let stop = client.interruption_handle();
    let written = Arc::new(AtomicUsize::new(0));
    let observed = written.clone();
    // The ordered writer sends the prefix separately. Interrupt synchronously
    // on its first successful write, before it can send any payload.
    client.test_runtime().trace_wire(move |sending, bytes| {
        if sending && !bytes.is_empty() {
            observed.fetch_add(bytes.len(), Ordering::Relaxed);
            stop.interrupt();
        }
    });
    let load = || Op::ConfiguredLoad {
        configuration: BTreeMap::new(),
        initial_render: false,
    };
    assert!(turn(&mut client, load()).is_err());
    assert!(client.test_runtime().reaped_status()().is_some());
    assert!(turn(&mut client, load()).is_err());
    assert_eq!(written.load(Ordering::Relaxed), 4);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    Ok(())
}

#[test]
fn postcard_and_json_authorize_sdk_callbacks_and_never_repeat_an_effect() -> Result<()> {
    for force_json in [false, true] {
        for (builtin, interrupt) in [(false, false), (true, false), (false, true)] {
            let mut env = crate::test_env::test_env();
            env.builtin_sdk = builtin;
            env.plugin_id = crate::PluginId::new(9);
            env.generation = Some(22);
            env.fixed_grants = true;
            let owner = env.client_id;
            env.issued_actors.insert(crate::ClientId::for_attachment(
                7,
                yinz_types::render_negotiation::AttachmentGeneration(
                    *uuid::Uuid::parse_str(actor().generation.as_deref().unwrap())?.as_bytes(),
                ),
            ));
            let subscriptions = env.subscriptions.clone();
            let effects = Arc::new(AtomicUsize::new(0));
            let count = effects.clone();
            let mut client = start_peer(
                "callback-check",
                true,
                force_json,
                move |scope, permission, command| {
                    assert_eq!(scope, Some(actor()));
                    let result = dispatch_scoped(&mut env, scope, permission, || {
                        let command = command.decode()?;
                        if matches!(command, PluginCommand::Subscribe(_)) {
                            count.fetch_add(1, Ordering::Relaxed);
                        }
                        Ok(command)
                    });
                    assert_eq!(env.client_id, owner);
                    result
                },
            )?;
            assert_eq!(
                client.codec(),
                if force_json { "json/1" } else { CAPABILITY }
            );
            initialize(&mut client, false)?;
            if interrupt {
                let stop = client.interruption_handle();
                client.test_runtime().observe(move |event| {
                    if matches!(event, Observation::HostEnd(_)) {
                        stop.interrupt();
                    }
                    Instant::now()
                });
            }
            let load = || Op::ConfiguredLoad {
                configuration: BTreeMap::new(),
                initial_render: false,
            };
            let outcome = client.group().call(Some(Entry::Enter(actor())), load());
            if interrupt {
                assert!(outcome.is_err());
                assert!(client.test_runtime().reaped_status()().is_some());
                assert!(turn(&mut client, load()).is_err());
            } else {
                let outcome = outcome?;
                assert!(outcome.result?.loaded);
                assert!(outcome
                    .logs
                    .contains(if builtin { "bundled" } else { "external" }));
            }
            // This peer sends exactly one valid Subscribe and then only queries
            // or invalid input. The synchronous host owns all effects.
            assert_eq!(effects.load(Ordering::Relaxed), 1);
            assert_eq!(
                *subscriptions.lock().unwrap(),
                [EventType::InputReceived].into()
            );
        }
    }
    Ok(())
}
