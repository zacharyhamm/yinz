use crate::{Error, Event, Host, TaskId};
use std::collections::BTreeMap;

/// The host releases the next queued message when this job settles.
pub enum Job {
    Complete,
    /// A live task created by this message. Returning from its callback
    /// (including with an error) or cancelling it releases the queue.
    /// Other tasks, including tasks started by the callback, are independent.
    Pending(TaskId),
}

/// One persistent instance in a separate process. There is no load or unload
/// hook. Return an error to log a rejected message and continue with the next.
/// Manage subscriptions in the parent. Workers receive generation-tagged
/// replies directly. Typed and raw Subscribe and Unsubscribe commands return
/// [Error::Local] in workers.
pub trait Worker {
    fn message(&mut self, name: &str, payload: &str, host: &mut Host<'_>) -> Result<Job, Error>;

    /// Runs after matching waits and before their callbacks. Private permission
    /// completions go directly to the corresponding wait.
    fn event(&mut self, _event: Event, _host: &mut Host<'_>) {}
}

type Factory = Box<dyn FnOnce() -> Box<dyn Worker>>;

/// Exact, case-sensitive worker roster for [crate::Plugin::register_workers].
#[derive(Default)]
pub struct Workers(BTreeMap<String, Factory>);

impl Workers {
    /// Register up to 16 distinct names of 1–128 UTF-8 bytes each. Only
    /// the selected factory runs, during initialization without host access.
    pub fn register<W: Worker + 'static>(
        &mut self,
        name: &str,
        factory: impl FnOnce() -> W + 'static,
    ) -> Result<(), Error> {
        if name.is_empty() {
            return Err(Error::local("empty worker name"));
        }
        if name.len() > 128 {
            return Err(Error::local("worker name exceeds 128 UTF-8 bytes"));
        }
        if self.0.contains_key(name) {
            return Err(Error::local(format!("duplicate worker name {name:?}")));
        }
        if self.0.len() >= 16 {
            return Err(Error::local("maximum of 16 workers"));
        }
        self.0.insert(name.into(), Box::new(|| Box::new(factory())));
        Ok(())
    }

    pub(crate) fn names(&self) -> Vec<String> {
        self.0.keys().cloned().collect()
    }

    pub(crate) fn bind(mut self, name: &str) -> Result<Box<dyn Worker>, Error> {
        let factory = self
            .0
            .remove(name)
            .ok_or_else(|| Error::local(format!("unknown worker {name:?}")))?;
        Ok(factory())
    }
}
