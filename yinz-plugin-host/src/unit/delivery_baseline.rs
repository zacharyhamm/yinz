//! See docs/PLUGIN_DELIVERY_BASELINE.md for measurement boundaries.
use super::*;
use crate::delivery::{self, probe};
use yinz_plugin_protocol::postcard::{CAPABILITY, FORCE_JSON};
use yinz_types::{
    data::{DataRows, DataValue, ModeInfo, PaneInfo, PaneManifest, SessionInfo},
    input::actions::Action,
    internal_ids::{DataWatchId, SessionName, TabPosition, TerminalId},
    keys::{BareKey, KeyWithModifier},
};

const BURST: usize = 8;

fn bindings() -> Keybinds {
    let mut keys = Keybinds::default();
    let normal = keys.0.entry(InputMode::Normal).or_default();
    for key in 'a'..='z' {
        normal.insert(KeyWithModifier::new(BareKey::Char(key)), vec![Action::NoOp]);
    }
    keys
}

fn fixtures() -> Vec<(&'static str, Event)> {
    let panes = |count| PaneManifest {
        panes: [(
            TabPosition::new(0),
            (0..count)
                .map(|i| PaneInfo {
                    id: PaneId::Terminal(TerminalId::new(i)),
                    title: format!("terminal {i}"),
                    ..Default::default()
                })
                .collect(),
        )]
        .into(),
    };
    let bytes = |len| (0..len).map(|i| (i * 197 + 255) as u8).collect::<Vec<_>>();
    let mut cases = vec![
        ("input", Event::InputReceived),
        ("panes32", Event::PaneUpdate(panes(32))),
        (
            "sessions12",
            Event::SessionUpdate(
                (0..12)
                    .map(|i| SessionInfo {
                        name: SessionName::new(format!("session-{i}")),
                        connected_clients: 2,
                        panes: panes(4),
                        ..Default::default()
                    })
                    .collect(),
                vec![],
            ),
        ),
        (
            "rows32",
            Event::PluginDataChanged {
                watch_id: DataWatchId::new(7),
                rows: DataRows {
                    columns: vec!["id".into(), "name".into(), "payload".into()],
                    rows: (0..32)
                        .map(|i| {
                            vec![
                                DataValue::Int(i),
                                DataValue::Text(format!("row {i}")),
                                DataValue::Blob(bytes(256)),
                            ]
                        })
                        .collect(),
                    ..Default::default()
                },
                truncated: false,
            },
        ),
    ];
    for (len, pane, command) in [
        (64, "pane64", "command64"),
        (16384, "pane16k", "command16k"),
    ] {
        cases.push((
            pane,
            Event::PaneOutput {
                pane_id: 7,
                data: bytes(len),
                context: BTreeMap::new(),
            },
        ));
        cases.push((
            command,
            Event::RunCommandOutput {
                data: bytes(len),
                stderr: true,
                context: BTreeMap::new(),
            },
        ));
    }
    cases
}

struct Peer {
    id: PluginId,
    workers: Arc<Workers>,
    child: u64,
    root: PathBuf,
}

impl Peer {
    fn load(test: &mut TestBridge, separate: bool) -> Self {
        let dir = tempdir().unwrap();
        let root = yinz_test_support::stage_sdk_peer(dir.path(), "delivery",
            "workers \"probe\"\npermissions \"ReadApplicationState\" \"ReadPaneContents\" \"PluginData\" \"RunCommands\"");
        test._dirs.push(dir);
        let mut plugin = run(&root);
        if separate {
            plugin =
                plugin.with_configuration(BTreeMap::from([("separate".into(), "true".into())]));
        }
        // Observe the real handshake outside the measurement window. A
        // successful JSON fallback would otherwise look like a binary run.
        let selections = Arc::new(Mutex::new(HashMap::new()));
        let observed = selections.clone();
        let _guard = source::observe(&root.join("plugin.kdl"), move |generation, phase| {
            if let source::Phase::Ready(runtime) = phase {
                observed
                    .lock()
                    .unwrap()
                    .insert(generation, (runtime.codec(), runtime.selected_revisions()));
            }
        });
        let id = start(test, plugin);
        let (instance, subs) = test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin_and_subscriptions(id, ClientId::new(1))
            .unwrap();
        assert_eq!(
            subs.lock().unwrap().contains(&EventType::InitialKeybinds),
            separate
        );
        let workers = instance.lock().unwrap().env().workers.clone().unwrap();
        let child = workers.worker_state("probe").0;
        assert_ne!(child, workers.parent_generation);
        // Worker admission precedes the Ready observer. The worker can only
        // service this probe after recording its selection and binding.
        workers.barrier(child);
        let binary = std::env::var_os(FORCE_JSON).is_none_or(|v| v != "1");
        let expected = if binary { sdk_revisions() } else { vec![] };
        let selections = selections.lock().unwrap();
        for (role, generation) in [("parent", workers.parent_generation), ("worker", child)] {
            let (codec, revisions) = &selections[&generation];
            assert_eq!(*codec, if binary { CAPABILITY } else { "json/1" });
            assert_eq!(revisions, &expected);
            println!("delivery peer {role} generation={generation} codec={codec} revisions={revisions:?}");
        }
        Self {
            id,
            workers,
            child,
            root,
        }
    }

    fn drain(&self, test: &TestBridge) {
        // FIFO: all bridge jobs have posted their worker events before the
        // second barrier. No guest posts, timers or watches generate traffic.
        test.settle(self.id);
        self.workers.barrier(self.child);
    }

    fn control(&self, test: &mut TestBridge, name: &str) {
        let client = ClientId::new(1);
        let (tx, _) = tokio::sync::mpsc::channel(1);
        let event =
            |role| Event::CustomMessage(name.into(), self.root.join(role).to_str().unwrap().into());
        test.bridge
            .update_plugins(
                vec![(Some(self.id), Some(client), event("parent"))],
                tx.clone(),
            )
            .unwrap();
        test.bridge
            .plugin_event(self.id, self.child, vec![(client, event("worker"))], tx)
            .unwrap();
        self.drain(test);
    }
}

#[derive(serde::Deserialize)]
struct Report {
    role: String,
    generation: u64,
    event: Option<Event>,
    entries: Vec<u64>,
    allocations: u64,
    bytes: u64,
    peak: u64,
    codec_ns: u64,
    pipe_ns: u64,
}

fn measure(
    test: &mut TestBridge,
    peers: &[Peer],
    worker: bool,
    name: &str,
    input: &Event,
    expected: &Event,
) {
    let count = if name == "input" { 256 } else { 64 };
    let callbacks = (count * peers.len()) as u64;
    let role = if worker { "worker" } else { "parent" };
    for peer in peers {
        peer.control(test, "begin");
    }

    let client = ClientId::new(1);
    let (tx, _) = tokio::sync::mpsc::channel(1);
    let mut submitted: Vec<_> = peers.iter().map(|_| Vec::with_capacity(count)).collect();
    let screen = test.receiver::<ScreenInstruction>();
    screen.try_iter().for_each(drop);
    delivery::start();
    let start = probe::wall();
    for _ in 0..count / BURST {
        for _ in 0..BURST {
            if worker {
                for (peer, times) in peers.iter().zip(&mut submitted) {
                    let events = vec![(client, input.clone())];
                    times.push(probe::wall());
                    test.bridge
                        .plugin_event(peer.id, peer.child, events, tx.clone())
                        .unwrap();
                }
            } else {
                let events = vec![(None, Some(client), input.clone())];
                let time = probe::wall();
                test.bridge.update_plugins(events, tx.clone()).unwrap();
                for times in &mut submitted {
                    times.push(time);
                }
            }
        }
        for peer in peers {
            peer.drain(test);
        }
        screen.try_iter().for_each(drop);
    }
    let elapsed = probe::wall() - start;
    let (host, wire, queue) = delivery::stop(callbacks, worker);
    let mut latency = vec![];
    let mut sdk = probe::Metrics::default();
    for (peer, times) in peers.iter().zip(submitted) {
        peer.control(test, "end");
        for (which, generation) in [
            ("parent", peer.workers.parent_generation),
            ("worker", peer.child),
        ] {
            let path = peer.root.join(which);
            let report: Report = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            fs::remove_file(path).unwrap();
            assert_eq!(report.role, which);
            assert_eq!(report.generation, generation);
            if which != role {
                assert!(report.entries.is_empty() && report.event.is_none());
                continue;
            }
            assert_eq!(report.entries.len(), count, "{role} {name}");
            assert_eq!(report.event.as_ref(), Some(expected), "{role} {name}");
            latency.extend(
                report
                    .entries
                    .iter()
                    .zip(&times)
                    .map(|(end, begin)| end - begin),
            );
            sdk.allocations += report.allocations;
            sdk.bytes += report.bytes;
            sdk.peak = sdk.peak.max(report.peak);
            sdk.codec_ns += report.codec_ns;
            sdk.pipe_ns += report.pipe_ns;
        }
    }
    assert!(host.codec_ns > 0 && host.pipe_ns > 0 && wire > 0 && queue > 0);
    assert!(sdk.codec_ns > 0 && sdk.pipe_ns > 0);
    assert!(host.allocations > 0 && host.bytes >= host.peak && host.peak > 0);
    assert!(sdk.allocations > 0 && sdk.bytes >= sdk.peak && sdk.peak > 0);
    latency.sort_unstable();
    let percentile = |p: usize| latency[(latency.len() * p).div_ceil(100) - 1];
    println!("delivery,{name},{role},{},{callbacks},{wire},{},{},{},{},{},{},{},{},{},{},{queue},{},{},{}",
        peers.len(), host.allocations, host.bytes, host.peak, sdk.allocations, sdk.bytes, sdk.peak,
        host.codec_ns, sdk.codec_ns, host.pipe_ns, sdk.pipe_ns,
        callbacks * 1_000_000_000 / elapsed, percentile(50), percentile(95));
}

fn set_delivery_deadline(start: Instant) {
    // Match the unit override in .config/nextest.toml. All four bridges share
    // this deadline, while individual executor and worker waits stay capped.
    rv::set_nextest_deadline(start + Duration::from_secs(300));
}

#[test]
fn delivery_bursts_keep_their_wait_after_the_default_cutoff() {
    // Simulate a minute of earlier cases without delaying the test.
    let start = Instant::now() - Duration::from_secs(60);
    set_delivery_deadline(start);
    for _ in 0..2 {
        let owner = rv::Owner::new();
        assert_eq!(owner.deadline, start + Duration::from_secs(297));
        let wait = yinz_test_support::DEFAULT_WAIT;
        assert_eq!(rv::remaining(wait), wait);
        owner.finish();
    }
}

#[test]
#[ignore = "opt-in process-wide delivery measurements, run alone under nextest"]
fn plugin_delivery_baseline() {
    set_delivery_deadline(Instant::now());
    println!("delivery,fixture,route,recipients,callbacks,wire_B,host_allocs,host_B,host_peak_B,sdk_allocs,sdk_B,sdk_peak_B,encode_ns,decode_ns,send_ns,read_ns,queue_ns,callbacks_s,p50_ns,p95_ns");
    for recipients in [1, 2] {
        for separate in [false, true] {
            let mut test = TestBridge::new();
            let client = ClientId::new(1);
            test.bridge.senders.session.register_attachment(client);
            let keys = bindings();
            test.bridge
                .update_keybinds(client, Some(keys.clone()))
                .unwrap();
            let peers: Vec<_> = (0..recipients)
                .map(|_| Peer::load(&mut test, separate))
                .collect();

            let mut mode = ModeInfo {
                mode: InputMode::Locked,
                base_mode: Some(InputMode::Normal),
                ..Default::default()
            };
            let empty = Event::ModeUpdate(mode.clone());
            // Supply a different binding so both replacement and stripping
            // must actually happen in apply_events_to_plugin.
            mode.keybinds = keybinds_binding('0').to_keybinds_vec();
            let incoming = Event::ModeUpdate(mode.clone());
            if separate {
                measure(&mut test, &peers, false, "mode0", &incoming, &empty);
                continue;
            }
            mode.keybinds = keys.to_keybinds_vec();
            let full = Event::ModeUpdate(mode);
            measure(&mut test, &peers, false, "mode26", &incoming, &full);
            // Worker replies bypass the parent subscription rewrite.
            measure(&mut test, &peers, true, "mode26", &full, &full);
            measure(&mut test, &peers, true, "mode0", &empty, &empty);
            for (name, event) in fixtures() {
                for worker in [false, true] {
                    measure(&mut test, &peers, worker, name, &event, &event);
                }
            }
        }
    }
}
