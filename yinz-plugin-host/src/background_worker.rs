//! Named guest workers: one persistent worker process and OS thread per worker.
use crate::{plugin_map::PluginEnv, plugin_process::next_generation, ClientId};
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{self, Sender};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
};
use yinz_runtime::errors::prelude::*;
use yinz_types::data::Event;

pub(super) const POST_BUDGET: usize = 64 * 1024 * 1024;
// Include the inline message and room for the channel's per-slot/block bookkeeping.
pub(super) const POST_OVERHEAD: usize = size_of::<Message>() + 4 * size_of::<usize>();

pub(crate) struct PostReservation {
    queued_bytes: Arc<AtomicUsize>,
    bytes: usize,
}

impl Drop for PostReservation {
    fn drop(&mut self) {
        self.queued_bytes.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

pub(super) fn post_job(
    sender: &Sender<Message>,
    queued_bytes: &Arc<AtomicUsize>,
    client: ClientId,
    name: String,
    payload: String,
) -> Result<()> {
    let bytes = name
        .capacity()
        .checked_add(payload.capacity())
        .and_then(|bytes| bytes.checked_add(POST_OVERHEAD))
        .context("Plugin worker post exceeds the 64 MiB queue budget")?;
    queued_bytes
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
            used.checked_add(bytes)
                .filter(|total| *total <= POST_BUDGET)
        })
        .map_err(|_| anyhow!("Plugin worker post exceeds the 64 MiB queue budget"))?;
    let reservation = PostReservation {
        queued_bytes: queued_bytes.clone(),
        bytes,
    };
    sender
        .send(Message::Job(client, name, payload, reservation))
        .map_err(|_| anyhow!("Plugin worker has stopped"))
}

pub(crate) enum Message {
    #[cfg(test)]
    Probe(Box<dyn FnOnce() + Send>),
    Job(ClientId, String, String, PostReservation),
    Event(ClientId, Event, Option<yinz_bus::thread_bus::PluginReplyId>),
    Permission(super::permissions::Completion),
    Pause(crate::update_quiescence::PauseGate, Sender<()>),
    Tick,
    Exit,
}

struct Worker {
    #[cfg(test)]
    life: Option<crate::reply_verifier::Life>,
    generation: u64,
    sender: Sender<Message>,
    queued_bytes: Arc<AtomicUsize>,
    cancel: Arc<AtomicBool>,
    thread: thread::JoinHandle<()>,
}

pub(crate) struct Workers {
    pub parent_generation: u64,
    workers: Mutex<HashMap<String, Worker>>,
    closed: AtomicBool,
    pub(super) permissions: Mutex<super::permissions::Permissions>,
}

impl Workers {
    pub(crate) fn generations(&self) -> Result<Vec<u64>> {
        let mut generations: Vec<_> = self
            .workers
            .lock()
            .map_err(|_| anyhow!("plugin workers are poisoned"))?
            .values()
            .map(|worker| worker.generation)
            .collect();
        generations.sort_unstable();
        Ok(generations)
    }

    pub(crate) fn pause_for_update(
        &self,
        gate: &crate::update_quiescence::PauseGate,
    ) -> Result<Vec<mpsc::Receiver<()>>> {
        let workers = self
            .workers
            .lock()
            .map_err(|_| anyhow!("plugin workers are poisoned"))?;
        let mut arrivals = Vec::new();
        for worker in workers.values() {
            let (reply, arrival) = mpsc::channel();
            worker
                .sender
                .send(Message::Pause(gate.clone(), reply))
                .map_err(|_| anyhow!("plugin worker exited before update pause"))?;
            arrivals.push(arrival);
        }
        Ok(arrivals)
    }

    pub fn new(parent_generation: u64) -> Self {
        Self {
            parent_generation,
            workers: Mutex::default(),
            closed: AtomicBool::new(false),
            permissions: Mutex::default(),
        }
    }

    pub fn spawn(
        &self,
        name: String,
        spec: crate::plugin_process::RunnerSpec,
        env: PluginEnv,
        source_guard: Option<Arc<std::fs::File>>,
    ) -> Result<()> {
        #[cfg(test)]
        tests::observe(&spec.path, tests::Step::Spawn);
        let generation = next_generation()?;
        #[cfg(test)]
        {
            use crate::plugin_process::preparation_observation as trace;
            trace::record(&spec.path, || {
                trace::Event::Spawn(
                    trace::ProcessId::new(&env, self.parent_generation),
                    generation,
                    name.clone(),
                    trace::stamp(&spec.recipe),
                    source_guard.as_ref().map(trace::Allocation::of),
                )
            });
        }
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();

        let worker_name = name.clone();
        let identity = env.log_identity();
        #[cfg(test)]
        let producer = crate::reply_verifier::capture();
        #[cfg(test)]
        let life = producer.as_ref().map(|p| p.life.clone());
        // Guest execution and synchronous host ops stay outside Tokio, just like the UI runtime.
        let mut workers = self.workers.lock().to_anyhow()?;
        anyhow::ensure!(
            !self.closed.load(Ordering::Acquire),
            "worker registry closed"
        );
        workers.try_reserve(1).context("reserve worker handle")?;
        let std::collections::hash_map::Entry::Vacant(slot) = workers.entry(name.clone()) else {
            bail!("worker {name:?} already running")
        };
        #[cfg(test)]
        tests::check_spawn(&spec.path, &name)?;
        let thread = thread::Builder::new()
            .name(format!("plugin-worker-{generation}"))
            .spawn(move || {
                #[cfg(test)]
                let _scope =
                    crate::reply_verifier::enter(producer, format!("worker:{worker_name}"));
                let run = || -> Result<()> {
                    crate::plugin_process::workers::run(
                        &worker_name,
                        spec,
                        env,
                        worker_cancel,
                        generation,
                        receiver,
                        source_guard,
                    )
                };
                if let Err(error) =
                    run().with_context(|| format!("Plugin worker {worker_name} failed"))
                {
                    for line in format!("{error:#}").lines() {
                        log::error!("{identity} {line}");
                    }
                    #[cfg(test)]
                    crate::reply_verifier::mark("worker failure logged");
                } else {
                    #[cfg(test)]
                    crate::reply_verifier::returning("worker returned");
                }
            });
        #[cfg(test)]
        if let Some(l) = &life {
            match &thread {
                Ok(h) => l.worker(format!("worker:{name}"), h.thread()),
                Err(e) => l.error(format!("worker spawn: {e}")),
            }
        }
        let thread = thread.context("starting Plugin worker thread")?;
        slot.insert(Worker {
            #[cfg(test)]
            life,
            generation,
            sender,
            queued_bytes: Arc::default(),
            cancel,
            thread,
        });
        Ok(())
    }

    pub fn post(
        &self,
        worker_name: &str,
        client: ClientId,
        name: String,
        payload: String,
    ) -> Result<()> {
        let workers = self.workers.lock().to_anyhow()?;
        let worker = workers
            .get(worker_name)
            .with_context(|| format!("Plugin worker {worker_name:?} is not registered"))?;
        post_job(&worker.sender, &worker.queued_bytes, client, name, payload)
            .with_context(|| format!("posting to Plugin worker {worker_name:?}"))
    }

    pub fn contains(&self, generation: u64) -> bool {
        self.workers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|worker| worker.generation == generation)
    }

    pub fn send(&self, generation: u64, message: Message) {
        if let Some(worker) = self
            .workers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .find(|worker| worker.generation == generation)
        {
            // A failed or cancelled worker may already have closed its inbox.
            let _ = worker.sender.send(message);
        }
    }

    pub fn permissions(&self, client: ClientId, event: &Event) {
        for worker in self
            .workers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
        {
            let _ = worker
                .sender
                .send(Message::Event(client, event.clone(), None));
        }
    }

    pub fn stop(&self) {
        self.permissions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stop();
        let workers = {
            let mut workers = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            self.closed.store(true, Ordering::Release);
            std::mem::take(&mut *workers)
        };
        for worker in workers.values() {
            worker.cancel.store(true, Ordering::Release);
            let _sent = worker.sender.send(Message::Exit);
            #[cfg(test)]
            if let Some(l) = &worker.life {
                l.sent(worker.thread.thread().id(), "worker exit", _sent.is_ok())
            }
        }
        // Release the registry lock before joining: a running callback can post to a sibling.
        for worker in workers.into_values() {
            #[cfg(test)]
            if let Some(l) = worker.life {
                let id = worker.thread.thread().id();
                l.joining(id);
                let result = worker.thread.join();
                let failed = result.is_err();
                l.joined(id, result);
                if failed {
                    Err::<(), _>(anyhow!("Plugin worker thread panicked")).non_fatal();
                }
                continue;
            }
            worker
                .thread
                .join()
                .map_err(|_| anyhow!("Plugin worker thread panicked"))
                .non_fatal();
        }
    }
}

#[cfg(test)]
#[path = "unit/background_worker.rs"]
pub(crate) mod tests;
