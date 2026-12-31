use super::*;
use client::{
    runner::{with_startup_probe, CommandLaunch, Payload},
    Observation,
};
use serde_json::json;
use std::{ffi::OsString, sync::atomic::AtomicUsize};
use yinz_plugin_protocol::postcard::{self, CAPABILITY, FORCE_JSON};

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
            postcard: Default::default(),
            overlay: Default::default(),
            inherited,
        },
        Default::default(),
        host,
        |_| Ok(()),
    )
}

fn identity(worker: bool) -> Initialization {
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
    }
}

fn initialize(client: &mut Client, worker: bool) -> Result<()> {
    let mut group = client.group();
    group
        .initialize(
            identity(worker),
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
fn postcard_near_limit_command_completes_with_native_context() -> Result<()> {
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
        true,
        false,
    )?;
    assert!(turn(&mut parent, event)?.render_requested);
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
        (2, "web", 5 << 20, "received 5242880 bytes"),
        (
            3,
            "web",
            yinz_types::compact_bytes::MAX_BYTES + 1,
            "result exceeds Postcard limits",
        ),
        (4, "web", 64, "received 64 bytes"),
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
        assert!(
            turn(
                &mut parent,
                Op::ParentUpdate {
                    event: Box::new(result)
                }
            )?
            .render_requested
        );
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
    let oversized = |tag: &str| Op::ParentUpdate {
        event: Box::new(Event::CustomMessage(
            tag.into(),
            format!(
                r#"{{"id":"call","result":{{"Ok":"{}"}}}}"#,
                "x".repeat(v::MAX_FRAME)
            ),
        )),
    };
    let err = turn(&mut parent, oversized("render")).unwrap_err();
    assert!(err.is::<NotSent>());
    turn(&mut parent, oversized("command-result"))?;
    let frame = turn(&mut parent, render())?.frame.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&frame)?,
        json!({
            "id":"call", "result":{"Err":{"kind":"failed","message":"the reply is too large"}}
        })
    );
    let mut parent = deferred(true)?;
    let quotes = "\"".repeat(1 << 20);
    let reply = json!({"id":"call","result":{"Ok":quotes}}).to_string();
    turn(&mut parent, message("command-result", &reply))?;
    assert_eq!(
        turn(&mut parent, render())?.frame.as_deref(),
        Some(reply.as_str())
    );
    Ok(())
}

#[test]
fn postcard_fallback_and_fresh_selection_respects_each_peers_override() -> Result<()> {
    let sdk = std::env::var_os("YINZ_TEST_SDK_RUNNER").unwrap();
    for (host_force, sdk_force) in [("1", "0"), ("0", "1"), ("0", "0")] {
        let mut client = Client::command(
            CommandLaunch {
                program: Path::new(&sdk),
                root: Path::new("/"),
                args: &[OsString::from("manifest-sdk")],
                label: "test",
                id: "9".into(),
                postcard: Default::default(),
                inherited: BTreeMap::from([(FORCE_JSON.into(), host_force.into())]),
                overlay: BTreeMap::from([(FORCE_JSON.into(), sdk_force.into())]),
            },
            Default::default(),
            |_, _, _| panic!("unexpected callback during Initialize"),
            |_| Ok(()),
        )?;
        let ready = client.ready().unwrap();
        for cap in [CAPABILITY, postcard::MESSAGE_CAPABILITY] {
            assert_eq!(
                ready.capabilities.iter().any(|name| name == cap),
                sdk_force == "0"
            );
        }
        let binary = host_force == "0" && sdk_force == "0";
        assert_eq!(client.codec(), if binary { CAPABILITY } else { "json/1" });
        initialize(&mut client, false)?;
    }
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
        let binary = matches!(mode, "postcard-render" | "postcard-default");
        assert_eq!(client.codec(), if binary { CAPABILITY } else { "json/1" });
        initialize(&mut client, false)?;
        if mode == "postcard-render" {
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
fn postcard_mixed_release_stale_actor_and_spent_callback_grant() -> Result<()> {
    for mode in [
        "postcard-stale",
        "postcard-stale-force",
        "postcard-stale-decline",
    ] {
        for worker in [false, true] {
            let mut env = crate::test_env::test_env();
            let owner = env.client_id;
            env.generation = Some(if worker { 33 } else { 22 });
            env.issued_actors.insert(crate::ClientId::for_attachment(
                7,
                yinz_types::render_negotiation::AttachmentGeneration(
                    *uuid::Uuid::parse_str(actor().generation.as_deref().unwrap())?.as_bytes(),
                ),
            ));
            let subscriptions = env.subscriptions.clone();
            let admitted = Arc::new(AtomicUsize::new(0));
            let count = admitted.clone();
            let mut client = start_peer(
                mode,
                false,
                mode == "postcard-stale-force",
                move |scope, permission, command| {
                    let result = dispatch_scoped(
                        &mut env,
                        scope,
                        permission,
                        Some(command.action_completion()),
                        || {
                            count.fetch_add(1, Ordering::Relaxed);
                            command.decode()
                        },
                    );
                    assert_eq!(env.client_id, owner);
                    result
                },
            )?;
            let binary = mode == "postcard-stale";
            assert_eq!(client.codec(), if binary { CAPABILITY } else { "json/1" });
            let revisions = client.test_runtime().selected_revisions();
            assert_eq!(
                revisions.contains(&(2, 5)) && revisions.contains(&(3, 5)),
                binary
            );
            initialize(&mut client, worker)?;
            let error = turn(&mut client, Op::Tick).unwrap_err();
            assert!(format!("{error:#}").contains("grant"), "{mode}: {error:#}");
            assert!(client.test_runtime().reaped_status()().is_some());
            assert!(turn(&mut client, Op::Tick).is_err());
            // The peer sends a stale actor, one valid request, then the same
            // grant again, synchronously. Only the middle request may decode.
            assert_eq!(admitted.load(Ordering::Relaxed), 1);
            assert_eq!(
                subscriptions
                    .lock()
                    .unwrap()
                    .contains(&EventType::InputReceived),
                !worker
            );
            println!(
                "{mode} worker={worker} codec={} revisions={revisions:?} admitted=1 retired",
                client.codec()
            );
        }
    }
    Ok(())
}

#[test]
fn postcard_interrupted_write_never_replays_the_grant() -> Result<()> {
    for force_json in [false, true] {
        for worker in [false, true] {
            let op = encode_for(&[], &Event::ConfigWasWrittenToDisk, !force_json, worker)?;
            interrupt_call(force_json, worker, op)?;
        }
    }
    interrupt_call(
        false,
        false,
        Op::ConfiguredLoad {
            configuration: BTreeMap::new(),
            initial_render: false,
        },
    )
}

fn interrupt_call(force_json: bool, worker: bool, op: Op) -> Result<()> {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut client = start_with_policy("manifest-sdk", calls.clone(), force_json)?;
    initialize(&mut client, worker)?;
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
    let error = turn(&mut client, op.clone()).unwrap_err();
    assert!(!error.is::<NotSent>());
    assert!(client.test_runtime().reaped_status()().is_some());
    assert!(turn(&mut client, op).is_err());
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
                    let result = dispatch_scoped(
                        &mut env,
                        scope,
                        permission,
                        Some(command.action_completion()),
                        || {
                            let command = command.decode()?;
                            if matches!(command, PluginCommand::Subscribe(_)) {
                                count.fetch_add(1, Ordering::Relaxed);
                            }
                            Ok(command)
                        },
                    );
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

#[test]
fn postcard_unload_drains_actor_scoped_replies() -> Result<()> {
    drain_replies(false)
}

#[test]
fn postcard_json_unload_drains_actor_scoped_replies() -> Result<()> {
    drain_replies(true)
}

fn drain_replies(force_json: bool) -> Result<()> {
    use crate::{
        test_env::{queued, test_env},
        ClientId,
    };
    use yinz_bus::background_jobs::BackgroundJob;
    use yinz_plugin_protocol::postcard::{Codec, Handshake, MAX_ITEMS};
    use yinz_runtime::channels::{self, SenderWithContext};
    use yinz_types::{data::PermissionType, internal_ids::AttachmentGeneration};
    if yinz_test_support::reexec_test_with(|cmd| {
        cmd.env(FORCE_JSON, if force_json { "1" } else { "0" });
    }) {
        return Ok(());
    }

    let _direct = crate::reply_verifier::direct().unwrap();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("drain");
    let mut spec = peer::spec(&path, "drain");
    let Recipe::Command { program, args, .. } = &mut spec.recipe else {
        unreachable!()
    };
    *program = std::env::var_os("YINZ_TEST_SDK_RUNNER").unwrap().into();
    args.truncate(1);
    let frames = Arc::new(Mutex::new([Vec::new(), Vec::new()]));
    let captured = frames.clone();
    let _trace = source_observation::observe(&path, move |_, phase| {
        if let source_observation::Phase::Ready(runtime) = phase {
            let frames = captured.clone();
            runtime.trace_wire(move |write, bytes| {
                frames.lock().unwrap()[usize::from(write)].extend_from_slice(bytes)
            });
        }
    });
    let (tx, jobs) = channels::unbounded();
    let mut env = test_env();
    env.resolved_source_path = Some(path);
    env.senders.to_background_jobs = Some(SenderWithContext::new(tx));
    *env.permissions.lock().unwrap() = Some([PermissionType::RunCommands].into());
    let client = |n| ClientId::for_attachment(n, AttachmentGeneration([n as u8; 16]));
    let owner = client(1);
    env.owner_client_id = owner;
    env.client_id = owner;
    for id in 1..=3 {
        env.senders.session.register_attachment(client(id));
    }
    let mut plugin = PluginProcess::start(spec, env, Arc::default())?;
    assert_eq!(plugin.typed_events, !force_json);
    let generation = plugin.generation();
    plugin.load(&BTreeMap::new(), false)?;
    if !force_json {
        let completion = crate::permissions::Completion {
            request: crate::permissions::Request::new(
                generation,
                owner,
                vec![PermissionType::RunCommands],
                "read".into(),
            ),
            result: Ok(PermissionStatus::Granted),
        };
        let oversized = Event::CommandChanged(
            yinz_types::data::PaneId::default(),
            vec![String::new(); MAX_ITEMS + 1],
            false,
            vec![],
        );
        plugin.env_mut().client_id = client(2);
        plugin.with_lifecycle(|runtime| {
            let (state, unsent) = runtime.update_with_permissions(
                Op::ParentUpdate {
                    event: Box::new(oversized),
                },
                vec![completion],
            )?;
            assert!(unsent.is_some());
            Ok(state)
        })?;
        assert!(!plugin.env().issued_actors.contains(&client(2)));
    }
    let mut pending = vec![];
    for id in [2, 3] {
        let actor = client(id);
        plugin.env_mut().client_id = actor;
        plugin.update(&Event::InputReceived)?;
        let context = jobs
            .try_iter()
            .find_map(|(job, _)| match job {
                BackgroundJob::RunCommand(_, caller, _, _, _, _, context, _, _, g) => {
                    assert_eq!((caller, g), (actor, Some(generation)));
                    Some(context)
                },
                _ => None,
            })
            .expect("synchronous command registration");
        pending.push((
            actor,
            Event::RunCommandResult(Some(0), vec![id as u8, 0, 255], vec![128], context),
        ));
    }
    // Reject a stale token, then drain the two live waits in reverse
    // registration order. The closed mailbox cannot service a second claim.
    let stale = [(
        "yinz.sdk.request".into(),
        format!("yinz.sdk:{}:1", generation + 1),
    )]
    .into();
    let _stale = queued(
        generation,
        owner,
        Event::RunCommandResult(None, vec![], vec![], stale),
    );
    let claims: Vec<_> = pending
        .into_iter()
        .rev()
        .map(|(actor, e)| queued(generation, actor, e))
        .collect();
    plugin.dispose_with_cleanup(true);
    assert!(claims.into_iter().all(|c| c.claim().is_none()));

    let codec = if force_json {
        Codec::Json
    } else {
        let mut ready = v::Ready::fixture();
        ready
            .capabilities
            .extend([CAPABILITY, postcard::MESSAGE_CAPABILITY].map(String::from));
        let handshake = Handshake::after_ready(&ready).unwrap();
        Codec::Postcard(handshake.respond(&handshake.offer()?)?.1.unwrap())
    };
    let frames = frames.lock().unwrap();
    let mut writes = frames[1].as_slice();
    let mut replies = vec![];
    let mut permission = false;
    let mut unloading = false;
    let mut cancelled = false;
    while !writes.is_empty() {
        let v::HostMessage::Call(c) = codec.decode_host(&v::CODEC.read_payload(&mut writes)?)?
        else {
            continue;
        };
        assert_eq!(c.generation, generation);
        match c.operation {
            Op::PermissionResult(p) => {
                assert_eq!(c.actor, Some(actor_context(owner)));
                assert_eq!(c.entry, v::Entry::Enter);
                assert_eq!(p.id, "read");
                permission = true;
            },
            Op::Unload => {
                assert_eq!(c.actor, Some(actor_context(owner)));
                unloading = true;
            },
            Op::Update(_) | Op::ParentUpdate { .. } if unloading => {
                assert_eq!(c.entry, v::Entry::Enter);
                replies.push(c.actor.unwrap());
            },
            Op::Cancel => {
                assert_eq!(c.entry, v::Entry::Restore);
                assert_eq!(c.actor, Some(actor_context(owner)));
                cancelled = true;
            },
            _ => {},
        }
    }
    assert_eq!(permission, !force_json);
    assert_eq!(replies, [owner, client(3), client(2)].map(actor_context));
    assert!(cancelled);
    let mut reads = frames[0].as_slice();
    let mut output = String::new();
    while !reads.is_empty() {
        if let v::RunnerMessage::Finished(f) =
            codec.decode_runner(&v::CODEC.read_payload(&mut reads)?)?
        {
            assert!(f.value.is_ok(), "{:?}", f.value);
            output.push_str(&f.output.into_text(v::PORTS.display)?);
        }
    }
    assert_eq!(output, "update/1/update/3/callback/3update/2/callback/2");
    Ok(())
}

#[test]
fn postcard_and_json_sdk_guarded_conflicts_keep_the_same_guest_bindings() -> Result<()> {
    use strum::IntoEnumIterator;
    use yinz_types::input::layout::TiledPaneLayout;
    use yinz_types::{
        data::{ExpectedBindings, InputMode, ModeInfo, RebindOutcome},
        input::actions::Action,
    };

    // The SDK edits Ctrl x while echoing this unrelated layout in its
    // expectation. Each split adds both an object and an array to JSON.
    let mut layout = TiledPaneLayout::default();
    for _ in 0..14 {
        layout = TiledPaneLayout {
            children: vec![layout, TiledPaneLayout::default()],
            ..Default::default()
        };
    }
    let mut tab = Action::iter()
        .find(|a| matches!(a, Action::NewTab { .. }))
        .unwrap();
    let Action::NewTab {
        tiled_layout,
        layout_source,
        ..
    } = &mut tab
    else {
        unreachable!()
    };
    *layout_source = Some("nested.kdl".into());
    *tiled_layout = Some(layout);
    let mode = ModeInfo {
        mode: InputMode::Locked,
        session_name: Some("work".into()),
        keybinds: vec![(
            InputMode::Locked,
            vec![
                (
                    "Alt y".parse().unwrap(),
                    vec![
                        Action::Copy,
                        Action::SkipConfirm {
                            action: Box::new(Action::OpenSessions),
                        },
                        Action::Quit,
                    ],
                ),
                ("Alt z".parse().unwrap(), vec![tab]),
            ],
        )],
        ..Default::default()
    };
    let withheld = yinz_plugin_protocol::withheld_action_kinds(|introduced| introduced != "0.1.3");
    for force_json in [true, false] {
        let mut visible = mode.clone();
        visible.keybinds[0].1[0].1[1] = Action::NoOp;
        let seen = Arc::new(Mutex::new(vec![]));
        let calls = seen.clone();
        let mut parent = start_peer(
            "action-check",
            true,
            force_json,
            move |scope, permission, command| {
                assert_eq!(scope, Some(actor()));
                assert_eq!(permission, None);
                let command = command.decode()?;
                let kind = CommandType::from(&command);
                let answer = match command {
                    PluginCommand::RebindKeysGuarded {
                        expected,
                        keys_to_rebind,
                        ..
                    } => {
                        assert_eq!(*expected, ExpectedBindings::from(&visible));
                        assert_eq!(keys_to_rebind[0].2, [Action::Copy]);
                        TypedReply::Rebind(RebindOutcome::Conflict {
                            reason: "mode changed".into(),
                        })
                    },
                    PluginCommand::RunAction(Action::SearchInput { input }, _) => {
                        assert_eq!(input, [0, 255, 128]);
                        TypedReply::Unit(())
                    },
                    PluginCommand::GetLayoutDir => TypedReply::String("/layouts".into()),
                    _ => panic!("unexpected command {kind}"),
                };
                calls.lock().unwrap().push(kind);
                Granted::new(kind, answer)
            },
        )?;
        assert_eq!(
            parent.codec(),
            if force_json { "json/1" } else { CAPABILITY }
        );
        initialize(&mut parent, false)?;
        turn(
            &mut parent,
            Op::ConfiguredLoad {
                configuration: BTreeMap::new(),
                initial_render: false,
            },
        )?;
        let op = encode_for(
            &withheld,
            &Event::ModeUpdate(mode.clone()),
            !force_json,
            false,
        )?;
        let result = parent.group().call(Some(Entry::Enter(actor())), op)?;
        result.result?;
        assert!(result.logs.contains("guarded callbacks complete"));
        // The hook runs these callbacks synchronously, including a rejected
        // unknown action between the final conflict and valid byte input.
        use CommandType::*;
        assert_eq!(
            *seen.lock().unwrap(),
            [
                RebindKeysGuarded,
                RebindKeysGuarded,
                RebindKeysGuarded,
                RunAction,
                GetLayoutDir
            ]
        );
    }
    Ok(())
}

#[test]
fn postcard_action_completion_checks_populated_commands_and_resolved_tabs_before_routing(
) -> Result<()> {
    use strum::IntoEnumIterator;
    use yinz_bus::screen::ScreenInstruction;
    use yinz_plugin_protocol::{
        frame::HEADER_LEN,
        postcard::{Codec, Handshake, Request, Response, MAX_ITEMS, MAX_JSON},
    };
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    use yinz_types::{
        data::{CommandOrPlugin, LayoutInfo, PermissionType},
        input::actions::Action,
    };

    let mut env = crate::test_env::test_env();
    *env.permissions.lock().unwrap() = Some(
        [
            PermissionType::ChangeApplicationState,
            PermissionType::RunActionsAsUser,
        ]
        .into(),
    );
    let (to_screen, screen) = unbounded();
    let (to_plugin, plugin) = unbounded();
    let (to_pty, pty) = unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(to_screen));
    env.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
    env.senders.to_pty = Some(SenderWithContext::new(to_pty));

    let mut ready = v::Ready::fixture();
    ready.capabilities.push(CAPABILITY.into());
    let session = v::Session::negotiate(&v::Hello::default(), ready)?;
    let handshake = Handshake::after_ready(session.ready()).unwrap();
    let mut offer: Value = v::CODEC.read_json(&mut handshake.offer()?.as_slice())?;
    let layout = |context| {
        PluginCommand::OverrideLayout(
            LayoutInfo::Stringified("layout { pane; }".into()),
            false,
            false,
            true,
            context,
        )
    };
    let pairs = |n| {
        (0..n)
            .map(|i| (i.to_string(), String::new()))
            .collect::<BTreeMap<_, _>>()
    };
    let value = |n| BTreeMap::from([("key".into(), "x".repeat(n))]);
    let mut tab = Action::iter()
        .find(|a| matches!(a, Action::NewTab { .. }))
        .unwrap();
    let Action::NewTab { initial_panes, .. } = &mut tab else {
        unreachable!()
    };
    *initial_panes = Some(vec![CommandOrPlugin::Command(Default::default()); 4]);

    for revision in [5, 4] {
        offer["PostcardOffer"]["revisions"]
            .as_array_mut()
            .unwrap()
            .retain(|r| r["id"] != 6 || r["revision"].as_u64().unwrap() <= revision);
        let codec = Codec::Postcard(
            handshake
                .respond(&v::CODEC.encode_json(&offer)?)?
                .1
                .unwrap(),
        );
        let mut dispatch = |command: PluginCommand, raw: bool| -> Result<Granted> {
            let call = v::HostCall {
                exchange_id: 3,
                actor: Some(None),
                permission_id: None,
                command: if raw {
                    Request::Raw(yinz_plugin_protocol::encode_command(command)?)
                } else {
                    Request::from(command)
                },
            };
            let (_, frame) = codec.prepare_callback(&session, call, v::MAX_FRAME)?;
            let Response::HostCall(call) = codec.decode_response(&frame[HEADER_LEN..])? else {
                panic!()
            };
            let pending = codec.pending(&session, call.command);
            dispatch_scoped(
                &mut env,
                None,
                None,
                Some(pending.action_completion()),
                || pending.decode(),
            )
        };
        // The contexts alone fit, but the resolved tab, initial commands
        // and populated origin fields put the completion over budget.
        let mut commands = if revision == 5 {
            vec![
                layout(pairs(MAX_ITEMS)),
                PluginCommand::RunAction(tab.clone(), pairs(MAX_ITEMS / 5)),
            ]
        } else {
            vec![
                layout(value(MAX_JSON - 128)),
                PluginCommand::RunAction(tab.clone(), value(MAX_JSON / 5 - 32)),
            ]
        };
        if revision == 4 {
            commands.push(PluginCommand::RunAction(
                Action::Run {
                    command: Default::default(),
                    near_current_pane: false,
                    no_focus: false,
                },
                value(MAX_JSON / 2 - 32),
            ));
        }
        for command in commands {
            for raw in [false, true] {
                let err = dispatch(command.clone(), raw)
                    .err()
                    .expect("completion must be refused");
                assert!(
                    err.is::<crate::response::GuestError>()
                        && err.to_string().contains("ActionComplete"),
                    "{err:#}"
                );
                assert!(screen.is_empty() && pty.is_empty() && plugin.is_empty());
            }
        }
        let context = value(32);
        dispatch(layout(context.clone()), false)?;
        let (instruction, _) = screen.recv_timeout(Duration::from_secs(30))?;
        assert!(matches!(instruction, ScreenInstruction::OverrideLayout(..)));
        drop(instruction);
        // Only this action owns these channels. Releasing the screen
        // completion allows its worker to send ActionComplete.
        loop {
            let (instruction, _) = plugin.recv_timeout(Duration::from_secs(30))?;
            let PluginInstruction::Update(events) = instruction else {
                panic!()
            };
            if let [(_, _, Event::ActionComplete(Action::OverrideLayout { tabs, .. }, _, seen))] =
                events.as_slice()
            {
                assert_eq!(tabs.len(), 1);
                assert_eq!(seen, &context);
                break;
            }
            assert!(matches!(events.as_slice(), [(_, _, Event::InputReceived)]));
        }
    }
    Ok(())
}

#[test]
fn postcard_and_json_sdk_services_dispatch_once_and_deliver_the_registered_watch() -> Result<()> {
    use yinz_bus::background_jobs::BackgroundJob;
    use yinz_runtime::channels::{self, SenderWithContext};
    use yinz_storage::data_access::DataAccess;
    use yinz_types::{
        data::PermissionType::*, input::layout::RunPluginLocation,
        internal_ids::AttachmentGeneration,
    };
    for force_json in [true, false] {
        let root = tempfile::tempdir().context("service fixture")?;
        let mut env = crate::test_env::test_env();
        env.plugin_config.location = RunPluginLocation::File("plugin.kdl".into());
        env.plugin_cwd = root.path().to_owned();
        env.data_access = Arc::new(DataAccess::sqlite(root.path()));
        env.plugin_id = crate::PluginId::new(9);
        let generation = next_generation()?;
        let _mailbox = PluginReplies::new(generation);
        env.generation = Some(generation);
        env.fixed_grants = true;
        env.set_permissions([ReadFiles, WriteFiles, PluginData, RunCommands, WebAccess].into());
        let client = crate::ClientId::for_attachment(
            7,
            AttachmentGeneration(
                *uuid::Uuid::parse_str(actor().generation.as_deref().unwrap())?.as_bytes(),
            ),
        );
        env.issued_actors.insert(client);
        let (tx, jobs) = channels::unbounded();
        env.senders.to_background_jobs = Some(SenderWithContext::new(tx));
        let (tx, updates) = channels::unbounded();
        env.senders.to_plugin = Some(SenderWithContext::new(tx));
        let mut peer = start_peer(
            "service-check",
            true,
            force_json,
            move |scope, permission, pending| {
                assert_eq!(scope, Some(actor()));
                dispatch_scoped(
                    &mut env,
                    scope,
                    permission,
                    Some(pending.action_completion()),
                    || pending.decode(),
                )
            },
        )?;
        assert_eq!(peer.codec(), if force_json { "json/1" } else { CAPABILITY });
        initialize(&mut peer, false)?;
        let load = peer.group().call(
            Some(Entry::Enter(actor())),
            Op::ConfiguredLoad {
                configuration: BTreeMap::new(),
                initial_render: false,
            },
        )?;
        assert!(load.result.with_context(|| load.logs)?.loaded);

        // Load is synchronous. These channels have no job executor or other
        // writers, so any duplicate append, request or cancellation is observable.
        assert_eq!(
            std::fs::read(root.path().join("exchange")).context("read append")?,
            [0, 128, 255]
        );
        let BackgroundJob::WebRequest(_, caller, _, _, _, body, context, stream, _, g) =
            jobs.try_recv()?.0
        else {
            panic!()
        };
        assert_eq!((caller, g), (client, Some(generation)));
        assert_eq!(body, [0, 128, 255]);
        assert_eq!(context["token"], "opaque");
        assert_eq!(stream.as_deref(), Some("stream"));
        let BackgroundJob::CancelWebRequest(_, caller, id) = jobs.try_recv()?.0 else {
            panic!()
        };
        assert_eq!((caller, id.as_str()), (client, "stream"));
        assert!(jobs.is_empty());

        let PluginInstruction::PluginReply(_, caller, g, event, claim) = updates.try_recv()?.0
        else {
            panic!()
        };
        assert_eq!((caller, g), (client, generation));
        assert_eq!(claim.claim(), Some((client, event.clone())));
        assert!(claim.claim().is_none());
        let result = peer.group().call(
            Some(Entry::Enter(actor())),
            encode_for(&[], &event, !force_json, false)?,
        )?;
        result.result?;
        assert!(result.logs.contains("service callbacks complete"));
        assert!(updates.is_empty());
    }
    Ok(())
}

fn service_codec(update: u64) -> Result<(postcard::Codec, v::Session)> {
    let mut ready = v::Ready::fixture();
    ready.capabilities.push(CAPABILITY.into());
    let session = v::Session::negotiate(&v::Hello::default(), ready)?;
    let handshake = postcard::Handshake::after_ready(session.ready()).unwrap();
    let mut offer: Value = v::CODEC.read_json(&mut handshake.offer()?.as_slice())?;
    offer["PostcardOffer"]["revisions"]
        .as_array_mut()
        .unwrap()
        .retain(|r| r["id"] != 6 || r["revision"] == update);
    let (_, selection) = handshake.respond(&v::CODEC.encode_json(&offer)?)?;
    Ok((postcard::Codec::Postcard(selection.unwrap()), session))
}

fn service_call(
    session: &v::Session,
    env: &mut PluginEnv,
    codec: &postcard::Codec,
    command: PluginCommand,
    raw: bool,
) -> Result<Value> {
    use yinz_plugin_protocol::{
        frame::HEADER_LEN,
        postcard::{Request, Response},
    };
    let call = v::HostCall {
        exchange_id: 3,
        actor: Some(None),
        permission_id: None,
        command: if raw {
            Request::Raw(yinz_plugin_protocol::encode_command(command)?)
        } else {
            command.into()
        },
    };
    let (expected, frame) = codec.prepare_callback(session, call, v::MAX_FRAME)?;
    let Response::HostCall(call) = codec.decode_response(&frame[HEADER_LEN..])? else {
        panic!()
    };
    let pending = codec.pending(session, call.command);
    let reply = dispatch_scoped(env, None, None, Some(pending.action_completion()), || {
        pending.decode()
    })?;
    let frame = codec.encode_success(3, 4, reply)?;
    codec
        .decode_answer(&frame[HEADER_LEN..], &expected.command)?
        .reply
        .unwrap()
        .raw()
}

#[test]
fn postcard_spawn_aliases_fit_the_resolved_exit_budget() -> Result<()> {
    use yinz_storage::data_access::DataAccess;
    use yinz_types::data::{PermissionType, AGENT_PANE_CONTEXT};

    let root = tempfile::tempdir_in(yinz_test_support::synced_fixture_parent())
        .context("agent launch fixture")?;
    let host = crate::yinz_exports::LaunchHost::new(false, true, false);
    let mut env = crate::test_env::test_env();
    env.senders = host.senders.clone();
    env.plugin_cwd = root.path().to_owned();
    env.data_access = Arc::new(DataAccess::sqlite(root.path()));
    env.set_permissions([PermissionType::RunCommands].into());
    let (codec, session) = service_codec(2)?;
    for (alias, marker) in [("cursor-agent", "cursor"), ("antigravity", "agy")] {
        // Update 2 charges the JSON body. The widest exit fits exactly with
        // the resolved marker, while the longer alias would exceed the limit.
        let body = json!([u32::MAX, i32::MIN, {"agent_pane":marker,"x":""}]);
        let value = "x".repeat(postcard::MAX_JSON - serde_json::to_vec(&body)?.len());
        for kind in [alias, marker] {
            for raw in [false, true] {
                let command = yinz_plugin_protocol::decode_command(json!({"SpawnAgent":{
                    "spec":{"kind":kind,"allow_outside_worktree":true}, "context":{"x":value}
                }}))?;
                service_call(&session, &mut env, &codec, command, raw)
                    .with_context(|| format!("spawn {kind} with raw={raw}"))?;
                // The fake PTY records the command before acknowledging launch.
                let mut commands = host.commands.lock();
                assert_eq!(commands.len(), 1);
                let command = commands.pop().unwrap();
                let origin = command.originating_plugin.unwrap();
                assert_eq!(origin.context[AGENT_PANE_CONTEXT], marker);
                assert!(origin.context["x"] == value);
            }
        }
    }
    Ok(())
}

#[test]
fn postcard_checks_the_resolved_agent_marker_before_launch() -> Result<()> {
    use yinz_types::data::PermissionType;
    let mut env = crate::test_env::test_env();
    env.set_permissions([PermissionType::RunCommands].into());
    let (codec, session) = service_codec(2)?;
    // The key alone fits, but the resolved "codex" exceeds the limit by one byte.
    let body = json!([u32::MAX, i32::MIN, {"agent_pane":"codex","x":""}]);
    let value = "x".repeat(postcard::MAX_JSON + 1 - serde_json::to_vec(&body)?.len());
    let command = yinz_plugin_protocol::decode_command(json!({"SpawnAgent":{
        "spec":{"command":"codex"}, "context":{"x":value}
    }}))?;
    let error = service_call(&session, &mut env, &codec, command, false).unwrap_err();
    assert!(error.to_string().contains("CommandPaneExited"), "{error:#}");
    assert!(service_call(
        &session,
        &mut env,
        &codec,
        PluginCommand::GetYinzVersion,
        false
    )?
    .is_string());
    Ok(())
}

#[test]
fn postcard_watch_checks_reply_and_change_before_publishing_and_allows_retry() -> Result<()> {
    use yinz_storage::{data_access::DataAccess, plugin_data_store::private_namespace};
    use yinz_types::data::{
        AttrDef, DataValue, DataWatchHandle, EntityDef, EventType, FetchRequest, Mutation,
        PermissionType, Pred, WatchMode,
    };

    let root = tempfile::tempdir().context("watch fixture")?;
    let mut env = crate::test_env::test_env();
    env.data_access = Arc::new(DataAccess::sqlite(root.path()));
    env.set_permissions([PermissionType::PluginData].into());
    let generation = next_generation()?;
    env.generation = Some(generation);
    let store = env.data_access.plugin_data().clone();
    let namespace = private_namespace(env.data_owner.as_str());
    let names = |n| (0..n).map(|i| format!("col{i}"));
    let def = EntityDef::new("records", 1).attrs(names(65).map(AttrDef::int));
    store.define_entity(&namespace, env.data_owner.as_str(), &def, false)?;
    let insert = (0..1000)
        .map(|i| {
            Mutation::put("records")
                .uid(i.to_string())
                .set("col0", DataValue::Null)
                .expect_absent()
                .build()
        })
        .collect::<Vec<_>>();
    store.apply(&namespace, &insert)?;
    let (legacy, session) = service_codec(5)?;
    let (latest, _) = service_codec(6)?;
    let watch = |columns| PluginCommand::DataWatch {
        request: FetchRequest::entity("records")
            .select(names(columns))
            .limit(1000),
        mode: WatchMode::Rows,
    };
    // A successful initial fetch of 65,000 nulls exceeds the native item
    // budget only when column names and row vectors are counted too.
    let error = service_call(&session, &mut env, &latest, watch(65), false).unwrap_err();
    assert!(
        format!("{error:#}").contains("initial DataWatch reply"),
        "{error:#}"
    );
    assert!(env.watch_generations.lock().unwrap().is_empty());
    assert!(!env
        .subscriptions
        .lock()
        .unwrap()
        .contains(&EventType::PluginDataChanged));
    let mut update = Mutation::update("records", Pred::gt("id", 0));
    for column in names(40) {
        update = update.set(column, 1);
    }
    store.apply(&namespace, &[update.build()])?;
    let refresh = || store.refresh_watches(&namespace, &["records".into()].into());
    assert!(refresh()?.is_empty());

    // 40,000 tagged integers fit revision 6 but overflow the JSON item
    // budget on revision 5. A rejection must leave the other handle live.
    let first: DataWatchHandle =
        serde_json::from_value(service_call(&session, &mut env, &latest, watch(40), false)?)?;
    assert_eq!(first.rows.rows.len(), 1000);
    for raw in [true, false] {
        let error = service_call(&session, &mut env, &legacy, watch(40), raw).unwrap_err();
        assert!(
            format!("{error:#}").contains("initial PluginDataChanged"),
            "{error:#}"
        );
        assert!(error.to_string().contains("fewer columns"));
        assert_eq!(
            *env.watch_generations.lock().unwrap(),
            [(first.watch_id, generation)].into()
        );
        assert!(env
            .subscriptions
            .lock()
            .unwrap()
            .contains(&EventType::PluginDataChanged));
    }
    let retry: DataWatchHandle =
        serde_json::from_value(service_call(&session, &mut env, &legacy, watch(1), true)?)?;
    let change = |value| {
        store.apply(
            &namespace,
            &[Mutation::update("records", Pred::eq("uid", "0"))
                .set("col0", value)
                .build()],
        )
    };
    change(2)?;
    let mut ids = refresh()?
        .into_iter()
        .map(|c| c.watch_id)
        .collect::<Vec<_>>();
    ids.sort();
    assert_eq!(ids, [first.watch_id, retry.watch_id]);
    for watch_id in ids {
        assert_eq!(
            service_call(
                &session,
                &mut env,
                &legacy,
                PluginCommand::DataUnwatch { watch_id },
                false
            )?,
            true
        );
    }
    change(3)?;
    assert!(refresh()?.is_empty());
    assert!(env.watch_generations.lock().unwrap().is_empty());
    Ok(())
}

fn oversized_update_failure(codec: &postcard::Codec, event: &Event, typed: bool) -> Result<Event> {
    let mut message = v::HostMessage::Call(v::Call {
        exchange_id: 3,
        generation: 7,
        actor: Some(actor()),
        entry: v::Entry::Enter,
        group: v::Group::Continue,
        operation: encode_for(&[], event, typed, false)?,
    });
    assert!(codec.encode_host(&message).is_err());
    assert!(postcard::Codec::Json.encode_host(&message).is_ok());
    assert!(service_codec(6)?.0.encode_host(&message).is_ok());
    let v::HostMessage::Call(call) = &mut message else {
        panic!()
    };
    assert!(crate::event::postcard_failure(&mut call.operation)?);
    let frame = codec.encode_host(&message)?;
    let v::HostMessage::Call(call) = codec.decode_host(&frame[4..])? else {
        panic!()
    };
    assert_eq!(call.actor, Some(actor()));
    assert_eq!((call.exchange_id, call.generation), (3, 7));
    let Op::Update(update) = call.operation else {
        panic!()
    };
    yinz_plugin_protocol::decode_event(update.event)
}

#[test]
fn postcard_unbounded_picker_and_stream_errors_keep_their_ids() -> Result<()> {
    use yinz_types::pick::PickResult;
    let (codec, _) = service_codec(2)?;
    for typed in [false, true] {
        for event in [
            Event::PickResult(PickResult {
                request_id: "pick".into(),
                result: Ok(Some(format!("/{}", "x".repeat(postcard::MAX_JSON)))),
            }),
            Event::WebRequestStreamChunk {
                stream_id: "stream".into(),
                chunk: vec![],
                done: true,
                error: Some("x".repeat(postcard::MAX_JSON)),
            },
        ] {
            let failure = oversized_update_failure(&codec, &event, typed)?;
            match event {
                Event::PickResult(_) => assert!(
                    matches!(failure, Event::PickResult(PickResult {request_id, result: Err(e)}) if request_id == "pick" && e.contains("Postcard limits"))
                ),
                _ => assert!(
                    matches!(failure, Event::WebRequestStreamChunk { stream_id, done: true, error: Some(e), chunk } if stream_id == "stream" && chunk.is_empty() && e.contains("Postcard limits"))
                ),
            }
        }
    }
    Ok(())
}

#[test]
fn postcard_agent_replies_keep_the_id_after_ack_and_allow_the_next_call() -> Result<()> {
    use yinz_bus::web::WebInstruction;
    use yinz_runtime::channels::{self, SenderWithContext};
    use yinz_types::{
        agent::control::{AgentOutcome, AgentRequest, AgentResponse},
        data::PermissionType,
    };

    let (codec, session) = service_codec(2)?;
    let mut env = crate::test_env::test_env();
    let generation = next_generation()?;
    env.generation = Some(generation);
    env.client_id = crate::ClientId::new(7);
    env.set_permissions([PermissionType::RunCommands].into());
    env.subscriptions
        .lock()
        .unwrap()
        .insert(EventType::CustomMessage);
    env.web.set_target(Some(env.plugin_id));
    let (tx, replies) = channels::unbounded();
    env.senders.to_plugin = Some(SenderWithContext::new(tx));
    let receive = || {
        replies
            .recv_timeout(Duration::from_secs(30))
            .context("agent reply")
            .map(|(instruction, _)| instruction)
    };

    for raw in [false, true] {
        for (id, provider) in [
            ("x".repeat(postcard::MAX_JSON - 270), "cursor".into()),
            ("x".repeat(postcard::MAX_JSON - 280), "cursor".into()),
            ("q".into(), "a".repeat(postcard::MAX_JSON)),
        ] {
            let command = PluginCommand::AgentControl {
                id: id.clone(),
                request: serde_json::to_string(&AgentRequest::Usage { provider })?,
            };
            assert_eq!(
                service_call(&session, &mut env, &codec, command, raw)?,
                Value::Null
            );
            let PluginInstruction::PluginEvent(plugin, client, reply_generation, event) =
                receive()?
            else {
                panic!("missing usage result")
            };
            assert_eq!(
                (plugin, client, reply_generation),
                (env.plugin_id, env.client_id, generation)
            );
            let Event::CustomMessage(name, body) = oversized_update_failure(&codec, &event, !raw)?
            else {
                panic!("missing agent failure")
            };
            assert_eq!(name, "agent-response");
            let mut payload: Value = serde_json::from_str(&body)?;
            assert!(payload["id"] == id);
            let response: AgentResponse = serde_json::from_value(payload["response"].take())?;
            assert_eq!(response.outcome, AgentOutcome::Failed);
            assert!(response.message.unwrap().contains("Postcard limits"));
        }

        let command = PluginCommand::AgentView {
            id: "web:7:1".into(),
            request: r#"{"op":"prompts"}"#.into(),
        };
        assert_eq!(
            service_call(&session, &mut env, &codec, command, raw)?,
            Value::Null
        );
        let PluginInstruction::Web(WebInstruction::AgentView(call)) = receive()? else {
            panic!("missing prompt request")
        };
        assert_eq!(call.id, "web:7:1");
        assert_eq!(call.client, env.client_id);
        assert_eq!(call.generation, Some(generation));
        assert_eq!(call.request, r#"{"op":"prompts"}"#);
        // Model the web task's response at the prompt picker limit without an archive.
        let prompts = (0..500)
            .map(|i| {
                json!({
                    "text": format!("{i:0>9000}"), "description": "codex"
                })
            })
            .collect::<Vec<_>>();
        let event = Event::CustomMessage(
            "agent-view-response".into(),
            json!({"id":call.id,"reply":{"ok":{"prompts":prompts}}}).to_string(),
        );
        let Event::CustomMessage(name, body) = oversized_update_failure(&codec, &event, !raw)?
        else {
            panic!("missing view failure")
        };
        assert_eq!(name, "agent-view-response");
        let payload: Value = serde_json::from_str(&body)?;
        assert_eq!(payload["id"], call.id);
        assert_eq!(payload["reply"]["error"]["code"], "failed");
        assert!(payload["reply"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Postcard limits"));

        assert!(service_call(
            &session,
            &mut env,
            &codec,
            PluginCommand::GetYinzVersion,
            raw
        )?
        .is_string());
        // Each usage reply was received before the next call, and the view
        // and version dispatches above are synchronous.
        assert!(replies.is_empty());
    }
    Ok(())
}

#[test]
fn postcard_agent_failure_requires_the_matching_reply_envelope() -> Result<()> {
    for (name, body) in [
        ("agent-response", r#"{"id":"q","reply":{}}"#),
        ("agent-view-response", r#"{"id":"q","response":{}}"#),
        ("agent-response", r#"{"response":{}}"#),
        ("agent-view-response", "invalid"),
        ("other", r#"{"id":"q","response":{}}"#),
    ] {
        for typed in [false, true] {
            let event = Event::CustomMessage(name.into(), body.into());
            let mut op = encode_for(&[], &event, typed, false)?;
            assert!(!crate::event::postcard_failure(&mut op)?);
        }
    }
    Ok(())
}

fn individual_codec(worker: bool, omitted: &[u64]) -> Result<(postcard::Codec, v::Session)> {
    let mut ready = v::Ready::fixture();
    ready
        .capabilities
        .extend([CAPABILITY, postcard::MESSAGE_CAPABILITY].map(String::from));
    let mut session = v::Session::negotiate(&v::Hello::default(), ready)?;
    let handshake = postcard::Handshake::after_ready(session.ready()).unwrap();
    let mut offer: Value = v::CODEC.read_json(&mut handshake.offer()?.as_slice())?;
    offer["PostcardMessages"]["revisions"]
        .as_array_mut()
        .unwrap()
        .retain(|r| !omitted.contains(&r["id"].as_u64().unwrap()));
    let (_, selection) = handshake.respond(&v::CODEC.encode_json(&offer)?)?;
    let Initialization {
        plugin,
        role,
        server,
    } = identity(worker);
    session.initialize(&v::Initialize {
        exchange_id: 2,
        plugin,
        role,
        server,
        entry: None,
        root: "/".into(),
        runner: Value::Null,
    })?;
    Ok((postcard::Codec::Postcard(selection.unwrap()), session))
}

#[test]
fn postcard_worker_checks_parent_before_posting_or_intercepting() -> Result<()> {
    use crate::background_worker::Workers;
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    use yinz_types::data::{PermissionType, PluginMessage};

    // Neither parent-bound event needs to exist on the worker pipe.
    let (worker, session) = individual_codec(true, &[114, 314, 141, 341])?;
    for missing in [114, 141] {
        let (parent, _) = individual_codec(false, &[missing])?;
        let mut env = crate::test_env::test_env();
        env.generation = Some(33);
        env.workers = Some(Arc::new(Workers::for_parent(22, &parent)));
        *env.permissions.lock().unwrap() = Some([PermissionType::InterceptInput].into());
        let (tx, updates) = unbounded();
        env.senders.to_plugin = Some(SenderWithContext::new(tx));
        let _mailbox = PluginReplies::new(22);
        let post = PluginCommand::PostMessageToPlugin(PluginMessage::new_to_plugin("next", "ok"));
        let result = service_call(&session, &mut env, &worker, post, false);
        if missing == 114 {
            assert!(result.unwrap_err().to_string().contains("CustomMessage"));
            assert!(updates.is_empty());
        } else {
            result?;
            let (PluginInstruction::PluginReply(_, client, 22, event, claim), _) =
                updates.try_recv()?
            else {
                panic!("expected parent reply")
            };
            assert_eq!(event, Event::CustomMessage("next".into(), "ok".into()));
            assert_eq!(claim.claim(), Some((client, event)));
        }
        let result = service_call(
            &session,
            &mut env,
            &worker,
            PluginCommand::InterceptKeyPresses,
            true,
        );
        if missing == 141 {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("InterceptedKeyPress"));
        } else {
            result?;
        }
        assert_eq!(env.intercepting_key_presses, missing != 141);
    }
    Ok(())
}

#[test]
fn postcard_fixed_permissions_complete_privately_without_broadcasts() -> Result<()> {
    use yinz_types::data::PermissionType;
    let (codec, session) = individual_codec(false, &[119, 319])?;
    let workers = Arc::new(crate::background_worker::Workers::for_parent(22, &codec));
    let mut env = crate::test_env::test_env();
    env.generation = Some(22);
    env.fixed_grants = true;
    env.workers = Some(workers.clone());
    *env.permissions.lock().unwrap() = Some([PermissionType::ReadApplicationState].into());
    for permission in [
        PermissionType::ReadApplicationState,
        PermissionType::RunCommands,
    ] {
        service_call(
            &session,
            &mut env,
            &codec,
            PluginCommand::RequestPluginPermissions(vec![permission]),
            false,
        )?;
    }
    let results = workers.take_permission_completions(&mut env)?;
    assert_eq!(
        results.iter().map(|c| c.result.clone()).collect::<Vec<_>>(),
        [Ok(PermissionStatus::Granted), Ok(PermissionStatus::Denied)]
    );
    Ok(())
}

fn restart_agent() -> Result<PluginCommand> {
    yinz_plugin_protocol::decode_command(json!({"RestartAgentPane":{
        "pane_id":{"Terminal":7},"session":"fresh","context":{"job":"test"}
    }}))
    .context("decode agent restart")
}

#[test]
fn postcard_missing_or_forged_completions_never_reach_the_screen() -> Result<()> {
    use yinz_bus::screen::ScreenInstruction;
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    use yinz_types::data::PermissionType;

    let mut env = crate::test_env::test_env();
    *env.permissions.lock().unwrap() = Some(
        [
            PermissionType::ReadApplicationState,
            PermissionType::RunCommands,
            PermissionType::InterceptInput,
        ]
        .into(),
    );
    let (tx, screen) = unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(tx));
    let rerun = yinz_plugin_protocol::decode_command(json!({"RunCommandInPane":{
        "pane_id":{"Terminal":7},"command":{"path":"/usr/bin/true","args":[]},"context":{}
    }}))?;
    for worker in [false, true] {
        let offset = if worker { 200 } else { 0 };
        let (full, other) = individual_codec(!worker, &[])?;
        let (limited, session) =
            individual_codec(worker, &[117 + offset, 131 + offset, 133 + offset, 141])?;
        let mut commands = vec![
            PluginCommand::ListClients,
            PluginCommand::ScanHostFolder("/host".into()),
            restart_agent()?,
            rerun.clone(),
        ];
        if !worker {
            commands.push(PluginCommand::InterceptKeyPresses);
        }
        for command in commands {
            // A hostile runner declares the opposite role's selected paths
            // (an empty list for worker-initiated interception). Also try an
            // honest header against a selection missing the actual event.
            for sender in [&session, &other] {
                let (_, frame) = full.prepare_callback(
                    sender,
                    v::HostCall {
                        exchange_id: 3,
                        actor: Some(None),
                        permission_id: None,
                        command: command.clone().into(),
                    },
                    v::MAX_FRAME,
                )?;
                let mut dispatch = || -> Result<Granted> {
                    let postcard::Response::HostCall(call) =
                        limited.decode_response(&frame[4..])?
                    else {
                        panic!("expected HostCall")
                    };
                    let pending = limited.pending(&session, call.command);
                    dispatch_scoped(
                        &mut env,
                        None,
                        None,
                        Some(pending.action_completion()),
                        || pending.decode(),
                    )
                };
                assert!(dispatch().is_err());
                assert!(!env.intercepting_key_presses && screen.is_empty());
            }
        }
        let (without_open, _) = individual_codec(worker, &[126 + offset])?;
        service_call(&session, &mut env, &without_open, rerun.clone(), false)?;
        assert!(matches!(
            screen.try_recv()?.0,
            ScreenInstruction::RunCommandInPane(..)
        ));
    }
    Ok(())
}

#[test]
fn postcard_scans_and_restarts_target_the_requesting_generation() -> Result<()> {
    use yinz_bus::screen::ScreenInstruction;
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    use yinz_types::{
        agent::control::RestartedAgent, data::PermissionType, internal_ids::TerminalId,
    };

    let root = tempfile::tempdir_in(yinz_test_support::synced_fixture_parent())
        .context("create scan directory")?;
    std::fs::write(root.path().join("REPORT.txt"), b"").context("create listing entry")?;
    for worker in [false, true] {
        let generation = identity(worker).plugin.generation;
        let mut env = crate::test_env::test_env();
        env.generation = Some(generation);
        env.plugin_cwd = root.path().to_owned();
        env.set_permissions(
            [
                PermissionType::RunCommands,
                PermissionType::ChangeApplicationState,
            ]
            .into(),
        );
        let (tx, updates) = unbounded();
        env.senders.to_plugin = Some(SenderWithContext::new(tx));
        let (tx, screen) = unbounded();
        env.senders.to_screen = Some(SenderWithContext::new(tx));

        // No watch read, new-pane open, or corresponding events for the other role.
        let other = if worker { 0 } else { 200 };
        let (codec, session) = individual_codec(
            worker,
            &[116, 316, 126, 326, 117 + other, 127 + other, 131 + other],
        )?;
        service_call(
            &session,
            &mut env,
            &codec,
            PluginCommand::ScanHostFolder("/host".into()),
            false,
        )?;
        let (
            PluginInstruction::PluginEvent(plugin, client, target, Event::FileSystemUpdate(files)),
            _,
        ) = updates
            .recv_timeout(Duration::from_secs(30))
            .context("receive folder listing")?
        else {
            panic!("expected a targeted folder listing")
        };
        assert_eq!(
            (plugin, client, target),
            (env.plugin_id, env.client_id, generation)
        );
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, Path::new("/host/REPORT.txt"));

        let origin = thread::scope(|scope| -> Result<_> {
            let responder = scope.spawn(|| {
                let ScreenInstruction::RestartAgentPane {
                    pane_id,
                    originating_plugin,
                    response,
                    ..
                } = screen.recv_timeout(Duration::from_secs(30)).unwrap().0
                else {
                    panic!("expected agent restart")
                };
                response
                    .send(Ok(RestartedAgent {
                        pane_id,
                        session_id: None,
                        command: vec!["agent".into()],
                    }))
                    .unwrap();
                originating_plugin
            });
            let reply = service_call(&session, &mut env, &codec, restart_agent()?, false)?;
            assert_eq!(reply["pane_id"], json!({"Terminal":7}));
            Ok(responder.join().unwrap())
        })?;
        assert_eq!(origin.generation, Some(generation));
        assert_eq!(
            (origin.plugin_id, origin.client_id),
            (env.plugin_id, env.client_id)
        );
        assert_eq!(origin.context["job"], "test");

        // A plain rerun supplies no new origin, even on a worker.
        let (plain, _) = individual_codec(worker, &[127, 131, 327, 331])?;
        let pane = TerminalId::new(7);
        service_call(
            &session,
            &mut env,
            &plain,
            PluginCommand::RerunCommandPane(pane),
            false,
        )?;
        assert!(
            matches!(screen.try_recv()?.0, ScreenInstruction::RerunCommandPane(id, None) if id == pane)
        );
    }
    Ok(())
}

#[test]
fn provider_environment_reaches_only_json_runners_that_announce_it() -> Result<()> {
    use yinz_types::agent::provider::AgentProvider;
    let definition = json!({
        "kind": "env-agent", "executable": "env-agent",
        "launch": {
            "model_env": {"AGENT_MODEL": "{value}"},
            "effort_env": {"low": {"AGENT_EFFORT": "l"}},
            "permission_env": {"skip": {"AGENT_ASK": "0"}}
        },
        "input": {
            "slash_commands": true, "reset_command": "/new",
            "mid_turn": "joins", "clear_key_mid_turn": true
        }
    });
    let provider: AgentProvider = serde_json::from_value(definition.clone())?;
    let mut plain = provider.clone();
    plain.clear_negotiated_fields();
    for announced in [false, true] {
        let root = tempfile::tempdir()?;
        let log = root.path().join("log");
        let mut args: Vec<OsString> = [
            "python3",
            "-I",
            "-c",
            yinz_test_support::PROVIDER_PEER,
            log.to_str().unwrap(),
            &definition.to_string(),
        ]
        .map(OsString::from)
        .into();
        if announced {
            args.push(yinz_plugin_protocol::PROVIDER_FIELDS.into());
        }
        let registered = Arc::new(Mutex::new(None));
        let received = registered.clone();
        let mut client = Client::command(
            CommandLaunch {
                program: Path::new("/usr/bin/env"),
                root: Path::new("/"),
                args: &args,
                label: "test",
                id: "9".into(),
                postcard: Default::default(),
                overlay: Default::default(),
                inherited: Default::default(),
            },
            Default::default(),
            move |_, _, command| {
                let command = command.decode()?;
                let kind = CommandType::from(&command);
                let PluginCommand::RegisterAgentProvider(provider) = command else {
                    return Granted::new(kind, TypedReply::Unit(()));
                };
                *received.lock().unwrap() = Some(provider.clone());
                Granted::new(kind, TypedReply::AgentProviders(vec![provider]))
            },
            |_| Ok(()),
        )?;
        assert_eq!(client.codec(), "json/1");
        initialize(&mut client, false)?;
        let configuration = Default::default();
        turn(
            &mut client,
            Op::ConfiguredLoad {
                configuration,
                initial_render: false,
            },
        )?;
        // The definition arrives whole even from a runner that cannot list it.
        assert_eq!(registered.lock().unwrap().as_ref(), Some(&provider));
        let event = Event::AgentProvidersChanged(vec![provider.clone()]);
        turn(&mut client, encode_for(&[], &event, false, false)?)?;
        let expected = json!([if announced { &provider } else { &plain }]);
        let lines = std::fs::read_to_string(&log)?;
        let lines: Vec<Value> = lines
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        assert_eq!(
            lines,
            [
                json!(["Subscribe", {"Ok": null}]),
                json!(["RegisterAgentProvider", {"Ok": expected}]),
                json!(["AgentProvidersChanged", expected]),
            ],
            "announced: {announced}"
        );
    }
    Ok(())
}
