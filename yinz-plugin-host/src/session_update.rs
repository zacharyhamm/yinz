use super::PluginThread;
use crate::update_quiescence;
use std::ops::ControlFlow;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};
use yinz_bus::plugins::PluginInstruction;
use yinz_runtime::errors::prelude::*;

/// The plugin thread's whole budget for exiting: the wait for in-flight jobs and the unloads
/// after it. Must leave room inside `PLUGIN_THREAD_EXIT_TIMEOUT`, which is how long the server
/// waits for the thread before leaving it behind.
const EXIT_TIMEOUT: Duration = Duration::from_secs(3);
/// How long an in-flight job gets to finish on its own at exit before it is cancelled; the
/// same again is then allowed for the cancel to take. Three of these fit in `EXIT_TIMEOUT`,
/// the third being the unloads.
const EXIT_GRACE: Duration = Duration::from_secs(1);

impl PluginThread<'_> {
    pub(super) fn poll_update_readiness(&mut self) {
        if self
            .update_readiness
            .as_mut()
            .is_some_and(|readiness| readiness.poll(&self.plugin_bridge))
        {
            self.update_readiness = None;
        }
    }

    pub(super) fn quiesce_for_update(
        &mut self,
        operation: String,
        reply: Sender<Result<(), String>>,
    ) {
        if let Some(pause) = &self.update_pause {
            if pause.operation == operation {
                pause.reply_when_ready(reply);
            } else {
                let _ = reply.send(Err(format!(
                    "plugins are paused for update {}",
                    pause.operation
                )));
            }
        } else {
            match update_quiescence::Quiescence::begin(
                operation,
                &self.plugin_bridge,
                &self.clipboard_writer,
                &self.native_tasks,
            ) {
                Ok(pause) => {
                    pause.reply_when_ready(reply);
                    self.web_host.paused(true);
                    self.update_pause = Some(pause);
                },
                Err(error) => {
                    let _ = reply.send(Err(format!("{error:#}")));
                },
            }
        }
    }

    pub(super) fn resume_after_update(
        &mut self,
        operation: String,
        reply: Sender<Result<(), String>>,
    ) -> Result<()> {
        if self
            .update_pause
            .as_ref()
            .is_some_and(|pause| pause.operation != operation)
        {
            let _ = reply.send(Err("plugins are paused for a different update".into()));
        } else if let Some(readiness) = &mut self.update_readiness {
            if readiness.operation == operation {
                readiness.add_reply(reply);
            } else {
                let _ = reply.send(Err("plugins are resuming for a different update".into()));
            }
        } else {
            self.plugin_bridge
                .update_plugins(self.update_reports.take(), self.shutdown_send.clone())?;
            self.update_readiness = Some(update_quiescence::Readiness::new(
                operation,
                &self.plugin_bridge,
                reply,
            ));
            self.web_host.paused(false);
            if let Some(pause) = self.update_pause.take() {
                pause.resume();
            }
            self.web_requests
                .activate(&mut self.plugin_bridge, self.initiating_client_id);
            let senders = self.bus.senders.clone();
            yinz_bus::global_async_runtime::get_tokio_runtime().spawn(async move {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let _ = senders.send_to_plugin(PluginInstruction::UpdateReadiness);
            });
        }
        Ok(())
    }

    pub(super) fn update_readiness_wakeup(&self) {
        // The message only wakes recv. The loop polls readiness before the next receive.
    }

    pub(super) fn exit(&mut self) -> ControlFlow<()> {
        #[cfg(test)]
        crate::reply_verifier::mark("plugin exit");
        if let Some(pause) = &self.update_pause {
            // The destination has already restored persisted state.
            // Retiring source instances must not run deferred callbacks
            // or BeforeClose writes after that handoff.
            self.plugin_bridge.cancel_all_plugins();
            pause.retire(&self.plugin_bridge).non_fatal();
            self.update_pause.take();
        }
        ControlFlow::Break(())
    }

    pub(super) fn shutdown(mut self) {
        log::info!("Plugin main thread exits");

        // first drop our sender, then call recv.
        // once all senders are dropped or the timeout is reached, recv will return an error, that we ignore
        //
        // One deadline, `EXIT_TIMEOUT` from now, for this wait and the cleanup after it. The thread
        // has `PLUGIN_THREAD_EXIT_TIMEOUT` in all before its join is abandoned, and a separate
        // budget for each step used to add up to exactly that: the join gave up on a thread about
        // to exit.
        //
        // An in-flight job is what holds a `self.shutdown_send` clone. It gets `EXIT_GRACE` to finish
        // on its own — a job that is merely in progress when the exit arrives (the plugin whose
        // key sent the quit, say) has its work to complete, and must not be trapped mid-way — and
        // only one that has not finished by then is a runaway, which is cancelled and given the
        // same again to reach its next check of the token. Either way at least `EXIT_GRACE` of the
        // budget is left for `cleanup`.
        let deadline = Instant::now() + EXIT_TIMEOUT;
        self.plugin_bridge.cancel_builds();
        drop(self.clipboard_writer);
        drop(self.shutdown_send);
        let runtime = yinz_bus::global_async_runtime::get_tokio_runtime();
        runtime.block_on(async {
            if tokio::time::timeout(EXIT_GRACE, self.shutdown_receive.recv())
                .await
                .is_ok()
            {
                return;
            }
            log::warn!(
                "plugin jobs still running {EXIT_GRACE:?} after the exit was requested; cancelling \
                 them"
            );
            self.plugin_bridge.cancel_all_plugins();
            if let Err(err) = tokio::time::timeout(EXIT_GRACE, self.shutdown_receive.recv()).await {
                log::error!("timeout waiting for plugin tasks to finish: {}", err);
            }
        });

        self.plugin_bridge.cleanup(deadline);
        self.plugin_bridge.wait_for_cleanup(deadline);
        #[cfg(test)]
        crate::reply_verifier::returning("plugin cleanup");
    }
}
