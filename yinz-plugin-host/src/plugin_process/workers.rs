use super::*;
#[cfg(test)]
use crate::background_worker::tests::{observe, Step};
use crate::background_worker::Message;
use std::collections::VecDeque;
use std::sync::mpsc::Receiver;

fn check_running(plugin: &PluginProcess) -> Result<()> {
    RUNTIMES.with_borrow(|runtimes| {
        runtimes
            .get(&plugin.generation())
            .context("missing worker runtime")?
            .check_running()
    })
}

pub(crate) fn run(
    name: &str,
    spec: RunnerSpec,
    env: PluginEnv,
    cancel: Arc<AtomicBool>,
    generation: u64,
    receiver: Receiver<Message>,
    startup: &mut crate::background_worker::Startup,
    source_guard: Option<Arc<std::fs::File>>,
) -> Result<()> {
    #[cfg(test)]
    let path = &spec.path.clone();
    let manifest = startup.is_some();
    let mut plugin =
        PluginProcess::start_generation(spec, env, cancel, generation, Some(name), startup)?;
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
    #[cfg(test)]
    preparation_observation::record(path, || {
        preparation_observation::Event::Bound(generation, name.to_owned())
    });
    let mut busy = binding.busy;
    #[cfg(test)]
    observe(path, Step::Bound(busy));
    let mut jobs = VecDeque::new();
    let mut active_reservation = None;
    let mut pause = None;
    let mut next_probe = Instant::now();
    loop {
        let message = if manifest {
            if plugin.is_disposed() || plugin.env().cancel.load(Ordering::Acquire) {
                break;
            }
            // Check elapsed time even on a continuously readable inbox.
            if Instant::now() >= next_probe {
                check_running(&plugin)?;
                next_probe = Instant::now() + Duration::from_millis(100);
            }
            match receiver.recv_timeout(next_probe.saturating_duration_since(Instant::now())) {
                Ok(message) => message,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else if let Ok(message) = receiver.recv() {
            message
        } else {
            break;
        };
        if plugin.is_disposed() || plugin.env().cancel.load(Ordering::Acquire) {
            break;
        }
        match message {
            #[cfg(test)]
            Message::Probe(probe) => {
                probe();
                continue;
            },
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
                    // A resumed worker may have exited while parked.
                    next_probe = Instant::now();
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
