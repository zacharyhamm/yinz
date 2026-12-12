use crate::v1::{Actor, Call, Finished, Initialize, Operation, Status, Value, CODEC, PORTS};
use crate::{
    capture::{fail, Budget, Buffer, Display},
    protocol,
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
    pub wire: Wire<T>,
    pub init: Initialize,
    pub budget: Budget,
    state: Lifecycle,
}

impl<P: Plugin, T: Transport> Driver<P, T> {
    pub fn start(plugin: P, io: T) -> Result<Self, Error> {
        let (wire, init) = Wire::open::<P>(io)?;
        Ok(Self {
            plugin,
            wire,
            init,
            budget: Budget::full(PORTS),
            state: Lifecycle::default(),
        })
    }

    /// Process one grant. False means idle EOF.
    pub fn step(&mut self) -> Result<bool, Error> {
        let Some(call) = self.wire.next()? else {
            return Ok(false);
        };
        let mut budget = self.budget.begin(call.group, self.wire.limits);
        let mut state = self.state.clone();
        let mut f = Finished::success(call.exchange_id, Value::Unit);
        let mut log = Buffer::new(budget.log);
        let mut display = self.wire.io.capture(budget.display).map_err(Error::wire)?;
        let result = catch_unwind(AssertUnwindSafe(|| {
            self.dispatch(call, &mut state, &mut f, &mut display, &mut log)
        }));
        let entered = match result {
            Ok(Ok(())) => true,
            Ok(Err(reason)) => {
                fail(&mut f, format!("{reason:.1024}"));
                false
            },
            Err(payload) => {
                fail(&mut f, panic_message(payload));
                true
            },
        };
        f.exchange_id = self.wire.session.current();
        budget.publish(display.drain().map_err(Error::wire)?, log, &mut f);
        if self.wire.finish(f)? {
            self.state = state;
        } else if entered {
            self.state.phase = Phase::Quarantined;
        }
        self.budget = budget;
        Ok(true)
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
        let op = call.operation;
        f.loaded = state.loaded;
        match (&state.phase, &op) {
            (Quarantined, _) => return Err("plugin quarantined".into()),
            (Unloading(actor) | Finished(actor), UnloadStatus) => {
                f.value = Ok(Value::Status(Status { finished: true }));
                state.phase = Finished(actor.clone());
                return Ok(());
            },
            (Cancelled, UnloadStatus) => {
                f.value = Ok(Value::Status(Status { finished: true }));
                return Ok(());
            },
            (Finished(actor), Cancel) if Some(actor) == call.actor.as_ref() => {
                state.phase = Cancelled;
                return Ok(());
            },
            (Active, UnloadStatus | Cancel) => return Err("premature cleanup operation".into()),
            (Active, Load(_)) if state.loaded => return Err("duplicate load".into()),
            (Active, _) | (Unloading(_), Update(_)) => {},
            _ => return Err("invalid operation during cleanup".into()),
        }
        if let RetireClient(retire) = op {
            self.plugin.retire_client(retire.client);
            return Ok(());
        }
        let actor = call.actor.ok_or("missing acting client")?;
        let mut host = Host {
            actor: &actor,
            context: &self.init,
            wire: &mut self.wire,
            display,
            log,
            redraw: false,
        };
        match op {
            Load(load) => {
                if load.initial_render && !P::CAPABILITIES.render {
                    return Err(format!(
                        "plugin {} ({}): runner {} lacks render capability",
                        self.init.plugin.id,
                        self.init.plugin.location,
                        env!("CARGO_PKG_NAME")
                    ));
                }
                let config = CODEC
                    .encode_json(&load.configuration)
                    .map_err(|e| e.to_string())?;
                self.plugin.load(
                    CODEC
                        .read_json(&mut config.as_slice())
                        .map_err(|e| e.to_string())?,
                    &mut host,
                );
                state.loaded = true;
                host.redraw |= load.initial_render;
                state.redraw = host.redraw;
            },
            Update(event) => {
                let event = protocol::decode_event(event.event)
                    .map_err(|e| format!("invalid event: {e:#}"))?;
                f.render_requested = self.plugin.update(event, &mut host);
            },
            Pipe(delivery) => {
                let bytes = CODEC
                    .encode_json(&delivery.message)
                    .map_err(|e| e.to_string())?;
                let message = CODEC
                    .read_json(&mut bytes.as_slice())
                    .map_err(|e| format!("invalid pipe: {e}"))?;
                f.render_requested = self.plugin.pipe(message, &mut host);
            },
            Web(web) => self.plugin.web(web.request, &mut host),
            Palette(delivery) => self.plugin.palette(delivery.message, &mut host),
            PermissionResult(permission) => self.plugin.permission_result(permission, &mut host),
            Render(size) => {
                f.value = Ok(Value::Frame(self.plugin.render(
                    size.rows,
                    size.columns,
                    &mut host,
                )))
            },
            Tick => f.render_requested = std::mem::take(&mut state.redraw),
            Unload => {
                self.plugin.unload(&mut host);
                state.phase = Unloading(actor.clone());
                state.redraw = false;
            },
            _ => return Err("unsupported operation".into()),
        }
        f.render_requested |= host.redraw;
        f.loaded = state.loaded;
        Ok(())
    }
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
