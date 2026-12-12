use super::*;
#[cfg(test)]
use crate::plugin_process::describe_observation::Event as Report;
use crate::plugin_process::Callback;
use std::collections::BTreeMap;
impl Callback<'_> {
    fn describe(&mut self, configuration: Value) -> Result<bool> {
        #[cfg(test)]
        self.probe.describe(&configuration);
        let outcome = self.worker.steel()?.describe(configuration)?;
        self.collect(outcome)
    }

    fn describe_names(&mut self) -> Result<Vec<String>> {
        #[cfg(test)]
        self.probe.record(Report::Names);
        let outcome = self.worker.steel()?.describe_names()?;
        self.collect(outcome)
    }
}
use yinz_steel::worker::{MAX_WORKERS, MAX_WORKER_NAME_BYTES, MIN_WORKER_NAME_BYTES};

impl PluginProcess {
    pub(crate) fn worker_names(&mut self) -> Result<Vec<String>> {
        let names = self.with_runtime(false, |runtime| runtime.describe_names())?;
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
        self.with_runtime(false, |runtime| runtime.describe(configuration))
    }
}
