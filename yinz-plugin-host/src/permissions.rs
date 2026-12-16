//! One permission FIFO for the parent and all of its workers.
use crate::plugin_map::{PluginEnv, CANCELLED_BY_HOST};
use crate::yinz_exports::run_plugin_command;
use crate::{background_worker, ClientId, PluginId, PluginInstruction};
use std::collections::VecDeque;
use std::sync::atomic::AtomicUsize;
use std::sync::{atomic::Ordering, Arc};
use yinz_bus::thread_bus::ThreadSenders;
use yinz_runtime::errors::prelude::*;
use yinz_types::data::PermissionType;
use yinz_types::data::{PermissionStatus, PluginCommand};

const MAX_REQUESTS: usize = 1_024;
const MAX_COMPLETION_ID_BYTES: usize = 128;

struct Reservation(Arc<AtomicUsize>);

impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Clone)]
pub(crate) struct Request {
    pub generation: u64,
    pub client: ClientId,
    pub detached_owner: bool,
    pub permissions: Vec<PermissionType>,
    pub id: String,
    // Shared by dispatch, the active request and its completion, including worker inboxes.
    reservation: Option<Arc<Reservation>>,
}

impl Request {
    pub fn new(
        generation: u64,
        client: ClientId,
        permissions: Vec<PermissionType>,
        id: String,
    ) -> Self {
        Self {
            generation,
            client,
            permissions,
            id,
            reservation: None,
            detached_owner: false,
        }
    }
}

pub(crate) struct Completion {
    pub request: Request,
    pub result: std::result::Result<PermissionStatus, String>,
}

#[derive(Default)]
pub(crate) struct Permissions {
    queue: VecDeque<Request>,
    active: Option<Request>,
    publishing_fixed: bool,
    #[cfg(test)]
    pub(crate) fixed_dispatch: Option<fn(&background_worker::Workers, &Request, bool)>,
    granted: Vec<PermissionType>,
    answer: Option<PermissionStatus>,
    completions: VecDeque<Completion>,
    outstanding: Arc<AtomicUsize>,
    stopped: bool,
}

impl Permissions {
    pub fn requested(&self) -> Option<Vec<PermissionType>> {
        self.active
            .as_ref()
            .map(|request| request.permissions.clone())
    }

    pub fn enqueue(&mut self, mut request: Request) -> Result<()> {
        if self.stopped {
            bail!(CANCELLED_BY_HOST);
        }
        if request.id.len() > MAX_COMPLETION_ID_BYTES {
            bail!("Plugin permission completion ID exceeds 128 bytes");
        }
        self.outstanding
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                (used < MAX_REQUESTS).then_some(used + 1)
            })
            .map_err(|_| {
                anyhow!("Plugin permission requests exceed the 1024 outstanding request limit")
            })?;
        request.reservation = Some(Arc::new(Reservation(self.outstanding.clone())));
        // Do not retain the input allocation: duplicate lists can have arbitrarily large capacity.
        let mut normalized = Vec::new();
        for permission in request.permissions {
            if !normalized.contains(&permission) {
                normalized.push(permission);
            }
        }
        request.permissions = normalized.into_boxed_slice().into_vec();
        request.id = request.id.into_boxed_str().into_string();
        #[cfg(test)]
        crate::reply_verifier::enqueued(&request);
        self.queue.push_back(request);
        Ok(())
    }

    pub fn next(&mut self) -> Option<Request> {
        if self.stopped || self.active.is_some() || self.publishing_fixed {
            return None;
        }
        let mut request = self.queue.pop_front()?;
        let mut permissions = self.granted.clone();
        for permission in request.permissions {
            if !permissions.contains(&permission) {
                permissions.push(permission);
            }
        }
        request.permissions = permissions;
        self.active = Some(request.clone());
        Some(request)
    }

    // The host answer is recorded before its ordinary event is broadcast/replayed. Observers
    // cannot settle a request, and a repeated broadcast cannot answer the next FIFO entry.
    pub fn answered(&mut self, permissions: &[PermissionType], status: PermissionStatus) -> bool {
        if self.stopped || self.answer.is_some() {
            return false;
        }
        if self.active.as_ref().is_some_and(|request| {
            request.permissions.len() == permissions.len()
                && request.permissions.iter().all(|p| permissions.contains(p))
        }) {
            self.answer = Some(status);
            true
        } else {
            false
        }
    }

    pub fn finish(
        &mut self,
        result: std::result::Result<PermissionStatus, String>,
    ) -> Option<Completion> {
        let request = self.active.take()?;
        if result == Ok(PermissionStatus::Granted) {
            self.granted = request.permissions.clone();
        }
        Some(Completion { request, result })
    }

    pub fn take_answer(&mut self) -> Option<Completion> {
        self.answer
            .take()
            .and_then(|status| self.finish(Ok(status)))
    }

    pub fn forget(&mut self, generation: u64) {
        self.queue
            .retain(|request| request.generation != generation);
        self.completions
            .retain(|completion| completion.request.generation != generation);
        // An already dispatched request still owns the next host answer, even if its
        // worker stopped. Keep it until answered so that no sibling consumes its reply.
    }

    pub fn stop(&mut self) {
        *self = Self {
            stopped: true,
            outstanding: self.outstanding.clone(),
            ..Self::default()
        };
    }
}

impl background_worker::Workers {
    pub(crate) fn forget_permission_requests(&self, generation: u64) {
        self.permissions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .forget(generation);
    }

    pub(crate) fn retire_permission_completions(&self, client: ClientId) {
        self.permissions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .completions
            .retain(|completion| {
                completion.request.client != client || completion.request.detached_owner
            });
    }

    pub fn request_permissions(&self, env: &mut PluginEnv, request: Request) -> Result<()> {
        let immediate = (request.generation, request.id.clone());
        self.permissions.lock().to_anyhow()?.enqueue(request)?;
        self.dispatch_permissions(env, Some(immediate))
    }

    fn dispatch_permissions(
        &self,
        env: &mut PluginEnv,
        immediate: Option<(u64, String)>,
    ) -> Result<()> {
        let mut failure = None;
        loop {
            let request = self.permissions.lock().to_anyhow()?.next();
            let Some(request) = request else { break };
            if env.fixed_grants || env.builtin_sdk {
                let granted = env.builtin_sdk
                    || env
                        .permissions
                        .lock()
                        .to_anyhow()?
                        .as_ref()
                        .is_some_and(|fixed| request.permissions.iter().all(|p| fixed.contains(p)));
                let status = if granted {
                    PermissionStatus::Granted
                } else {
                    PermissionStatus::Denied
                };
                #[cfg(test)]
                let observe = self.permissions.lock().unwrap().fixed_dispatch;
                #[cfg(test)]
                if let Some(observe) = observe {
                    observe(self, &request, false);
                }
                // Keep the FIFO reserved until publication, without holding its
                // mutex while waking the parent or acquiring the worker registry.
                let completion = {
                    let mut fifo = self.permissions.lock().to_anyhow()?;
                    let completion = fifo.finish(Ok(status));
                    fifo.publishing_fixed = completion.is_some();
                    completion
                };
                if let Some(completion) = completion {
                    #[cfg(test)]
                    if let Some(observe) = observe {
                        observe(self, &request, true);
                    }
                    self.complete_permission(env, completion);
                    self.permissions.lock().to_anyhow()?.publishing_fixed = false;
                }
                continue;
            }
            // Never hold the coordinator lock across the shared command dispatcher.
            let previous = std::mem::replace(&mut env.client_id, request.client);
            #[cfg(test)]
            let head = crate::reply_verifier::request("Head", (&request).into());
            let result = run_plugin_command(
                env,
                PluginCommand::RequestPluginPermissions(request.permissions.clone()),
            );
            #[cfg(test)]
            drop(head);
            env.client_id = previous;
            if let Err(error) = result {
                let completion = self
                    .permissions
                    .lock()
                    .to_anyhow()?
                    .finish(Err(format!("{error:#}")));
                if immediate.as_ref() == Some(&(request.generation, request.id)) {
                    failure = Some(error);
                } else if let Some(completion) = completion {
                    self.complete_permission(env, completion);
                }
            } else {
                break;
            }
        }
        failure.map_or(Ok(()), Err)
    }

    /// Answer the coordinator's queue head for the instance of `plugin` owned by `owner`.
    ///
    /// Takes the instance's identity rather than its `PluginEnv` so the plugin thread can answer
    /// without the instance's guest lock.
    pub fn permission_answer(
        &self,
        senders: &ThreadSenders,
        plugin: PluginId,
        owner: ClientId,
        permissions: &[PermissionType],
        status: PermissionStatus,
    ) {
        let accepted = self
            .permissions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .answered(permissions, status);
        if accepted {
            self.wake_permissions(senders, plugin, owner);
        }
    }

    fn wake_permissions(&self, senders: &ThreadSenders, plugin: PluginId, owner: ClientId) {
        senders
            .send_to_plugin(PluginInstruction::PluginTick(
                plugin,
                owner,
                self.parent_generation,
            ))
            .context("waking Plugin permission coordinator")
            .non_fatal();
    }

    fn complete_permission(&self, env: &PluginEnv, completion: Completion) {
        if completion.request.generation == self.parent_generation {
            self.permissions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .completions
                .push_back(completion);
            self.wake_permissions(&env.senders, env.plugin_id, env.owner_client_id);
        } else {
            self.send(
                completion.request.generation,
                background_worker::Message::Permission(completion),
            );
        }
    }

    pub fn take_permission_completions(&self, env: &mut PluginEnv) -> Result<Vec<Completion>> {
        let completion = { self.permissions.lock().to_anyhow()?.take_answer() };
        if let Some(completion) = completion {
            self.complete_permission(env, completion);
            self.dispatch_permissions(env, None)?;
        }
        Ok(self
            .permissions
            .lock()
            .to_anyhow()?
            .completions
            .drain(..)
            .collect())
    }
}

#[cfg(test)]
#[path = "unit/permissions.rs"]
mod tests;
