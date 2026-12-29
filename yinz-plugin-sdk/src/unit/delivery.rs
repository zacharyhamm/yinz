use std::{collections::BTreeMap, sync::atomic::Ordering::Relaxed};
use yinz_plugin_sdk::{
    delivery_probe::{self as probe, Metrics},
    json,
    types::data::EventType,
    Error, Event, Host, Job, Plugin, PluginCommand, Worker, Workers,
};

#[global_allocator]
static ALLOCATOR: probe::Counter = probe::Counter;

#[derive(Default)]
pub struct Recorder {
    first: Option<Event>,
    entries: Vec<u64>,
    totals: Metrics,
}

impl Recorder {
    fn record(&mut self, time: u64, event: Event, host: &Host<'_>, role: &str) {
        let sample = probe::stop();
        assert_eq!(host.actor().id, 1);
        match event {
            Event::CustomMessage(name, _) if name == "begin" => {
                assert!(!probe::ARMED.swap(true, Relaxed));
            },
            Event::CustomMessage(name, path) if name == "end" => {
                assert!(probe::ARMED.swap(false, Relaxed));
                let report = json!({
                    "role": role,
                    "generation": host.context().plugin.generation,
                    "event": self.first,
                    "entries": self.entries,
                    "allocations": self.totals.allocations,
                    "bytes": self.totals.bytes,
                    "peak": self.totals.peak,
                    "codec_ns": self.totals.codec_ns,
                    "pipe_ns": self.totals.pipe_ns,
                });
                std::fs::write(path, report.to_string()).unwrap();
                *self = Self::default();
            },
            _ if probe::ARMED.load(Relaxed) => {
                self.entries.push(time);
                self.totals.allocations += sample.allocations;
                self.totals.bytes += sample.bytes;
                self.totals.peak = self.totals.peak.max(sample.peak);
                self.totals.codec_ns += sample.codec_ns;
                self.totals.pipe_ns += sample.pipe_ns;
                // Every input in this window is identical. Retain just one for
                // the host's independent comparison after the drain.
                if let Some(first) = &self.first {
                    assert_eq!(first, &event);
                } else {
                    self.first = Some(event);
                }
            },
            _ => {},
        }
    }
}

impl Plugin for Recorder {
    fn register_workers(workers: &mut Workers) -> Result<(), Error> {
        workers.register("probe", Self::default)
    }

    fn load(&mut self, config: BTreeMap<String, String>, host: &mut Host<'_>) {
        use EventType::*;
        let mut events = vec![
            CustomMessage,
            InputReceived,
            PaneUpdate,
            SessionUpdate,
            ModeUpdate,
            PaneOutput,
            RunCommandOutput,
            PluginDataChanged,
        ];
        if config.contains_key("separate") {
            events.push(InitialKeybinds);
        }
        host.command(PluginCommand::Subscribe(events.into_iter().collect()))
            .unwrap();
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        self.record(probe::wall(), event, host, "parent");
        false
    }
}

impl Worker for Recorder {
    fn message(&mut self, _: &str, _: &str, _: &mut Host<'_>) -> Result<Job, Error> {
        panic!("expected a generation-targeted event")
    }

    fn event(&mut self, event: Event, host: &mut Host<'_>) {
        self.record(probe::wall(), event, host, "worker");
    }
}
