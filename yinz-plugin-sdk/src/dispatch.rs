use crate::v1::{
    Actor, Call, Finished, Initialize, Operation, Status, Value, BUILTIN_PERMISSION_CANCELLATION,
    CODEC, PORTS,
};
use crate::{
    capture::{fail, Budget, Buffer, Display},
    deferred::{Rendered, Tasks},
    wire::{Transport, Wire},
    Error, Host, Plugin,
};
use std::{
    any::Any,
    io::Write,
    panic::{catch_unwind, AssertUnwindSafe},
};

#[derive(Clone, Default)]
enum Phase {
    #[default]
    Active,
    Unloading(Actor),
    Finished(Actor),
    Cancelled,
    Quarantined,
}
#[derive(Clone, Default)]
struct Lifecycle {
    phase: Phase,
    loaded: bool,
    redraw: bool,
}

pub(crate) struct Driver<P, T> {
    pub plugin: P,
    names: Vec<String>,
    worker: Option<Box<dyn crate::Worker>>,
    pub wire: Wire<T>,
    pub init: Initialize,
    pub budget: Budget,
    state: Lifecycle,
    pub tasks: Tasks,
}

impl<P: Plugin, T: Transport> Driver<P, T> {
    pub fn start(plugin: P, io: T) -> Result<Self, Error> {
        use crate::v1::{Capture, Role, WorkerInit};
        let mut workers = crate::Workers::default();
        P::register_workers(&mut workers)?;
        let names = workers.names();
        let (mut wire, init) = Wire::open::<P>(io, !names.is_empty())?;
        let tasks = Tasks::new(&init)?;
        let mut terminal = Finished::success(init.exchange_id, Value::Unit);
        let worker = match &init.role {
            Role::Parent => None,
            Role::Worker(selection) => {
                terminal.busy = Some(false);
                terminal.worker_init = Some(WorkerInit {
                    phase: crate::v1::Phase::Bind,
                    eval: Capture {
                        output: Default::default(),
                        diagnostics: Default::default(),
                    },
                });
                let bound = catch_unwind(AssertUnwindSafe(|| workers.bind(&selection.name)))
                    .map_err(|payload| Error::local(panic_message(payload)))
                    .and_then(|result| result);
                match bound {
                    Ok(worker) => Some(worker),
                    Err(error) => {
                        fail(&mut terminal, format!("{error:.1024}"));
                        wire.finish(terminal)?;
                        return Err(error);
                    },
                }
            },
        };
        if !wire.finish(terminal)? {
            return Err(Error::wire("initialization failed"));
        }
        Ok(Self {
            plugin,
            names,
            worker,
            wire,
            tasks,
            init,
            budget: Budget::full(PORTS),
            state: Lifecycle::default(),
        })
    }

    /// Process one grant. False means idle EOF.
    pub fn step(&mut self) -> Result<bool, Error> {
        self.turn().inspect_err(|_| self.discard_tasks())
    }

    fn turn(&mut self) -> Result<bool, Error> {
        let Some(call) = self.wire.next()? else {
            return Ok(false);
        };
        let mut budget = self.budget.begin(call.group, self.wire.limits);
        let mut state = self.state.clone();
        let mut f = Finished::success(call.exchange_id, Value::Unit);
        if self.worker.is_some() {
            f.busy = Some(false);
        }
        let mut log = Buffer::new(budget.log);
        let mut display = self.wire.io.capture(budget.display).map_err(Error::wire)?;
        let result = catch_unwind(AssertUnwindSafe(|| {
            if let Some(diagnostic) = self.tasks.diagnostic.take() {
                self.tasks.skip(call.actor.as_ref(), call.operation);
                return Err(diagnostic);
            }
            self.dispatch(call, &mut state, &mut f, &mut display, &mut log)
        }));
        let quarantine_on_failure = match result {
            Ok(Ok(())) => true,
            Ok(Err(reason)) => {
                fail(&mut f, format!("{reason:.1024}"));
                self.worker.is_some()
            },
            Err(payload) => {
                fail(&mut f, panic_message(payload));
                self.discard_tasks();
                true
            },
        };
        f.exchange_id = self.wire.session.current();
        let captured = budget.publish(display.drain().map_err(Error::wire)?, log, &mut f);
        let published = self.wire.finish(f)?;
        if published {
            self.tasks.publish();
            self.state = state;
        } else if quarantine_on_failure || !captured {
            self.state.phase = Phase::Quarantined;
            self.discard_tasks();
        }
        self.budget = budget;
        Ok(true)
    }

    fn discard_tasks(&mut self) {
        // Captures can have guest destructors, including during quarantine.
        if let Err(payload) = catch_unwind(AssertUnwindSafe(|| self.tasks.clear())) {
            std::mem::forget(payload);
        }
    }

    // Semantic rejections must precede guest entry. The protocol already
    // checked the grant, actor, capability, group and entry policy.
    fn dispatch(
        &mut self,
        call: Call,
        state: &mut Lifecycle,
        f: &mut Finished,
        display: &mut dyn Write,
        log: &mut Buffer,
    ) -> Result<(), String> {
        use Operation::*;
        use Phase::*;
        let op = match call.operation {
            Load(load) => ConfiguredLoad {
                configuration: configuration(load.configuration)?,
                initial_render: load.initial_render,
            },
            Describe(config) => DescribeMap {
                configuration: configuration(config.configuration)?,
            },
            op => op,
        };
        f.loaded = state.loaded;
        match (&state.phase, &op) {
            (Quarantined, _) => return Err("plugin quarantined".into()),
            (Unloading(actor) | Finished(actor), UnloadStatus) => {
                let finished = self.tasks.finished();
                f.value = Ok(Value::Status(Status { finished }));
                if finished {
                    state.phase = Finished(actor.clone());
                }
                return Ok(());
            },
            (Cancelled, UnloadStatus) => {
                f.value = Ok(Value::Status(Status { finished: true }));
                return Ok(());
            },
            (Finished(actor), Cancel) if Some(actor) == call.actor.as_ref() => {
                state.phase = Cancelled;
            },
            (Active, UnloadStatus | Cancel) => return Err("premature cleanup operation".into()),
            (Active, ConfiguredLoad { .. }) if state.loaded => return Err("duplicate load".into()),
            (Active, _) | (Unloading(_), Update(_) | ParentUpdate { .. }) => {},
            _ => return Err("invalid operation during cleanup".into()),
        }
        match op {
            DescribeMap { configuration } => {
                f.value = Ok(Value::Pane(P::pane(&configuration).into()));
                return Ok(());
            },
            DescribeNames => {
                f.value = Ok(Value::WorkerNames(self.names.clone()));
                return Ok(());
            },
            _ => {},
        }
        if let RetireClient(retire) = op {
            self.tasks.retire(&retire.client);
            self.plugin.retire_client(retire.client);
            return Ok(());
        }
        let actor = call.actor.ok_or("missing acting client")?;
        if let PermissionResult(permission) = &op
            && self.tasks.builtin_permission_cancellation
            && matches!(&permission.outcome, Err(error) if error == BUILTIN_PERMISSION_CANCELLATION)
        {
            self.tasks.cancel_permission(&permission.id, &actor);
            return Ok(());
        }
        let loading = matches!(op, ConfiguredLoad { .. });
        let mut cached = None;
        self.tasks.begin();
        let mut host = Host {
            tasks: &mut self.tasks,
            frame: None,
            cleanup: matches!(op, Unload),
            actor: &actor,
            context: &self.init,
            wire: &mut self.wire,
            display,
            log,
            redraw: false,
        };
        if let Some(worker) = &mut self.worker {
            f.busy = Some(host.worker_turn(worker.as_mut(), op)?);
            return Ok(());
        }
        match op {
            ConfiguredLoad {
                configuration,
                initial_render,
            } => {
                if initial_render && !P::CAPABILITIES.render {
                    return Err(format!(
                        "plugin {} ({}): runner {} lacks render capability",
                        self.init.plugin.id,
                        self.init.plugin.location,
                        env!("CARGO_PKG_NAME")
                    ));
                }
                self.plugin.load(configuration, &mut host);
                state.loaded = true;
                f.render_requested = initial_render;
            },
            Update(_) | ParentUpdate { .. } => {
                let Some(event) = host.delivery(op) else {
                    return Ok(());
                };
                if matches!(event, crate::Event::BeforeClose) {
                    host.shutdown_palette();
                }
                host.tasks.event(Some(&actor), &event);
                let keymap = matches!(event, crate::Event::InitialKeybinds(_));
                host.redraw |= self.plugin.update(event, &mut host);
                if keymap {
                    // The temporary JSON tree for the keymap can dwarf a runner's live heap.
                    T::reclaim_memory();
                }
            },
            PipeMessage { message } => host.redraw |= self.plugin.pipe(message, &mut host),
            Pipe(delivery) => {
                let bytes = CODEC
                    .encode_json(&delivery.message)
                    .map_err(|e| e.to_string())?;
                let message = CODEC
                    .read_json(&mut bytes.as_slice())
                    .map_err(|e| format!("invalid pipe: {e}"))?;
                host.redraw |= self.plugin.pipe(message, &mut host);
            },
            Web(web) => self.plugin.web(web.request, &mut host),
            Palette(delivery) if host.tasks.palette.managed => {
                if let Some(message) = crate::palette::decode(delivery.message, &mut host)
                    && let Err(e) = crate::palette::dispatch(&mut host, message)
                {
                    host.drain().map_err(|error| error.to_string())?;
                    return Err(e.to_string());
                }
            },
            Palette(delivery) => self.plugin.palette(delivery.message, &mut host),
            PermissionResult(permission) => {
                host.tasks.permission(&permission);
                self.plugin.permission_result(permission, &mut host);
            },
            Render(size) => match host.render(&mut self.plugin, size.rows, size.columns) {
                Rendered::Immediate(text) => f.value = Ok(Value::Frame(text)),
                Rendered::Cached(key) => cached = Some(key),
            },
            Cancel => {
                if let Err(error) = host.final_release() {
                    // Revocation is irreversible. Never retry a failed Cancel.
                    fail(f, format!("{error:.1024}"));
                }
                return Ok(());
            },
            Tick => f.render_requested = std::mem::take(&mut state.redraw),
            Unload => {
                host.shutdown_palette();
                self.plugin.unload(&mut host);
                state.phase = Unloading(actor.clone());
                state.redraw = false;
            },
            _ => return Err("unsupported operation".into()),
        }
        let settled = match host.drain() {
            Ok(settled) => settled,
            Err(error) if loading || host.cleanup => {
                // A failed entry cannot safely replay a one-shot lifecycle hook.
                fail(f, format!("{error:.1024}"));
                return Ok(());
            },
            Err(error) => return Err(error.to_string()),
        };
        if let Some(key) = cached {
            f.value = Ok(host.tasks.select(key));
        }
        f.render_requested |= host.redraw || settled;
        if loading {
            state.redraw = f.render_requested;
        }
        f.loaded = state.loaded;
        Ok(())
    }
}

fn configuration(value: crate::Json) -> Result<std::collections::BTreeMap<String, String>, String> {
    let bytes = CODEC.encode_json(&value).map_err(|e| e.to_string())?;
    CODEC
        .read_json(&mut bytes.as_slice())
        .map_err(|e| e.to_string())
}

fn panic_message(payload: Box<dyn Any + Send>) -> String {
    let detail = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("opaque payload");
    let message = format!("plugin panic: {:.512}", detail);
    // Arbitrary panic payloads can panic again on drop.
    if let Err(second) = catch_unwind(AssertUnwindSafe(|| drop(payload))) {
        std::mem::forget(second);
    }
    message
}
