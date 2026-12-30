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
    let sdk = mode == "manifest-sdk";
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
    if mode == "postcard-force" {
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
        move |scope, permission, command| {
            assert!(sdk, "unexpected callback");
            assert_eq!(scope, Some(actor()));
            assert_eq!(permission, None);
            assert!(command.is_object());
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(Value::Null)
        },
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
