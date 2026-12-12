use super::*;
#[cfg(test)]
use crate::background_worker::tests::{observe, Step};
use crate::background_worker::Message;
use std::collections::VecDeque;
use std::sync::mpsc::Receiver;
use yinz_steel::worker::{MAX_WORKERS, MAX_WORKER_NAME_BYTES, MIN_WORKER_NAME_BYTES};

impl SteelPlugin {
    pub(crate) fn worker_names(&mut self) -> Result<Vec<String>> {
        let names = self.with_runtime(false, |runtime| {
            serde_json::from_value::<Vec<String>>(runtime.invoke("yinz-worker-names", vec![])?)
                .context("reading Steel worker names")
        })?;
        if names.len() > MAX_WORKERS
            || names
                .iter()
                .any(|name| !(MIN_WORKER_NAME_BYTES..=MAX_WORKER_NAME_BYTES).contains(&name.len()))
        {
            bail!("a Steel plugin supports up to 16 workers with names of 1–128 bytes");
        }
        Ok(names)
    }

    /// The evaluated module's pane declaration for this load configuration. Seals it.
    pub(crate) fn pane_declared(
        &mut self,
        configuration: &BTreeMap<String, String>,
    ) -> Result<bool> {
        let configuration =
            serde_json::to_value(configuration).context("encoding pane configuration")?;
        self.with_runtime(false, |runtime| {
            serde_json::from_value::<bool>(
                runtime.invoke("yinz-pane-declared?", vec![configuration])?,
            )
            .context("reading the Steel pane declaration")
        })
    }
}

pub(crate) fn run(
    name: &str,
    source: &str,
    path: &Path,
    env: PluginEnv,
    cancel: Arc<AtomicBool>,
    generation: u64,
    receiver: Receiver<Message>,
    source_guard: Option<Arc<std::fs::File>>,
) -> Result<()> {
    let mut plugin =
        SteelPlugin::with_generation(source, path, env, cancel, generation, Some(name))?;
    // Finished(Eval) confirms graph loading and the worker now retains its own root.
    drop(source_guard);
    #[cfg(test)]
    source_observation::report(path, generation, source_observation::Phase::Released);
    #[cfg(test)]
    observe(path, Step::Bind);
    let Some(binding) = plugin.with_runtime(false, |runtime| {
        runtime.bind_worker(name.to_owned()).map(Some)
    })?
    else {
        return Ok(());
    };
    let mut busy = binding.busy;
    #[cfg(test)]
    observe(path, Step::Bound(busy));
    let mut jobs = VecDeque::new();
    let mut active_reservation = None;
    let mut pause = None;
    while let Ok(message) = receiver.recv() {
        if plugin.is_disposed() || plugin.env().cancel.load(Ordering::Acquire) {
            break;
        }
        match message {
            Message::Job(client, name, payload, reservation) => {
                jobs.push_back((client, name, payload, reservation));
            },
            Message::Event(client, event, reply) => {
                if reply.is_some_and(|reply| reply.claim().is_none()) {
                    continue;
                }
                if matches!(
                    event,
                    Event::PermissionRequestResult(_) | Event::ModifiersHeld { .. }
                ) && !plugin.env().senders.session.owns_attachment(client)
                {
                    continue;
                }
                if crate::plugin_bridge::check_event_permission(plugin.env(), &event).0
                    == PermissionStatus::Granted
                {
                    plugin.env_mut().client_id = client;
                    if let Event::HostFolderChanged(path) = &event {
                        plugin.env_mut().set_host_folder(path.clone());
                    }
                    #[cfg(test)]
                    let _event = crate::reply_verifier::callback(format!(
                        "Event({:?})",
                        yinz_types::data::EventType::from(&event)
                    ));
                    let event = crate::event::event_to_json(&event)?;
                    let Some(state) =
                        plugin.try_lifecycle(|runtime| runtime.worker_event(event))?
                    else {
                        break;
                    };
                    busy = state.busy;
                }
            },
            Message::Exit => break,
            Message::Pause(gate, reply) => pause = Some((gate, reply)),
            Message::Tick => {
                let Some(state) = plugin.tick_result()? else {
                    break;
                };
                busy = state.busy;
            },
            Message::Permission(completion) => {
                match plugin.permission_completion(completion)? {
                    Some(state) => busy = state.busy,
                    None if plugin.is_disposed() => break,
                    None => {}, // A stale generation did not enter the runtime.
                }
            },
        }
        while !busy {
            if plugin.is_disposed() || plugin.env().cancel.load(Ordering::Acquire) {
                return Ok(());
            }
            let _settled = active_reservation.take().is_some();
            #[cfg(test)]
            if _settled && jobs.is_empty() {
                crate::reply_verifier::mark("idle");
            }
            let Some((client, name, payload, reservation)) = jobs.pop_front() else {
                if let Some((gate, reply)) = pause.take() {
                    gate.arrive(reply);
                    if gate.retired() {
                        plugin.dispose_with_cleanup(false);
                        return Ok(());
                    }
                }
                break;
            };
            active_reservation = Some(reservation);
            #[cfg(test)]
            let _job = crate::reply_verifier::callback("Job");
            #[cfg(test)]
            observe(path, Step::Job(name.clone()));
            plugin.env_mut().client_id = client;
            let Some(state) =
                plugin.try_lifecycle(|runtime| runtime.worker_message(name, payload))?
            else {
                return Ok(());
            };
            busy = state.busy;
        }
        #[cfg(test)]
        observe(
            path,
            Step::Turn {
                busy,
                waiting: jobs.len(),
            },
        );
    }
    Ok(())
}
