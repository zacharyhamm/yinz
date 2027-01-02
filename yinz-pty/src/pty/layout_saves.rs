//! Layout dumps and saves. The pty thread looks up what its panes run. A worker then filters the
//! commands with the user's hook, serializes the layout and delivers it, in the order of the
//! requests, so that a slow hook or disk holds up no pane.

use super::Pty;
use crate::background_jobs::BackgroundJob;
use crate::os_input_output::ServerOsApi;
use crate::plugins::PluginInstruction;
use crate::session_layout_metadata::SessionLayoutMetadata;
use crate::thread_bus::ThreadSenders;
use crate::{ClientId, ServerInstruction};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use yinz_bus::plugins::{DumpSessionLayoutResponse, LayoutQueryTrace};
use yinz_bus::pty::get_default_shell;
use yinz_bus::route::NotificationEnd;
use yinz_runtime::channels::Sender;
use yinz_runtime::errors::prelude::*;
use yinz_session::session_serialization;
use yinz_types::data::SessionInfo;
use yinz_types::internal_ids::{PluginId, SessionName, TerminalId};

/// How long after its request a save stops waiting for the saved-command hook. It counts from
/// the request so that saves waiting for each other do not add up: the last save of a session has
/// to fit in the time the server waits for it.
const SAVED_COMMAND_HOOK_TIMEOUT: Duration = Duration::from_secs(2);

/// What runs in the terminals of a layout, and where.
pub(super) struct LayoutProcesses {
    /// The programs that were started in the panes.
    pub(super) commands: HashMap<TerminalId, Vec<String>>,
    /// The programs in the foreground of those that run another one. Only these are filtered.
    pub(super) foreground_commands: HashMap<TerminalId, Vec<String>>,
    pub(super) cwds: HashMap<TerminalId, PathBuf>,
    pub(super) default_editor: Option<PathBuf>,
}

impl LayoutProcesses {
    pub(super) fn fill(self, metadata: &mut SessionLayoutMetadata) {
        let mut commands = self.commands;
        commands.extend(self.foreground_commands);
        metadata.update_default_shell(get_default_shell());
        metadata.update_terminal_commands(commands);
        metadata.update_terminal_cwds(self.cwds);
        metadata.update_default_editor(&self.default_editor);
        metadata.detect_editor_panes();
    }
}

/// Who gets a layout.
pub(super) enum LayoutRecipient {
    Client(ClientId, Option<NotificationEnd>),
    Plugin {
        plugin_id: PluginId,
        response_channel: Sender<DumpSessionLayoutResponse>,
        trace: LayoutQueryTrace,
    },
    PeriodicSave,
    Save {
        session_name: SessionName,
        session_info: SessionInfo,
        ending: bool,
        /// Dropped at the end to signal completion.
        completion_tx: Option<NotificationEnd>,
    },
}

struct LayoutJob {
    metadata: SessionLayoutMetadata,
    processes: LayoutProcesses,
    hook: Option<String>,
    hook_deadline: Instant,
    recipient: LayoutRecipient,
}

pub(super) struct LayoutWorker {
    jobs: mpsc::Sender<LayoutJob>,
    thread: std::thread::JoinHandle<()>,
}

impl LayoutWorker {
    fn start(senders: ThreadSenders, os_input: Option<Box<dyn ServerOsApi>>) -> Result<Self> {
        let (jobs, queue) = mpsc::channel::<LayoutJob>();
        let mut worker = Worker {
            senders,
            os_input,
            layout_reported: false,
        };
        let thread = std::thread::Builder::new()
            .name("layout_saves".into())
            .spawn(move || {
                for job in queue {
                    yinz_bus::thread_bus::contain_request(
                        &mut worker,
                        "a layout dump or save",
                        |worker| worker.deliver(job),
                        |_, _| {},
                    )
                    .fatal();
                }
            })
            .context("start the layout worker")?;
        Ok(Self { jobs, thread })
    }

    /// Wait until every requested layout has been delivered.
    pub(super) fn finish(self) {
        drop(self.jobs);
        if self.thread.join().is_err() {
            Err::<(), _>(anyhow!("the layout worker panicked")).non_fatal();
        }
    }
}

impl Pty {
    /// Queue a layout for `recipient`, with what its panes run now.
    pub(super) fn deliver_layout(
        &mut self,
        metadata: SessionLayoutMetadata,
        recipient: LayoutRecipient,
    ) -> Result<()> {
        let job = LayoutJob {
            processes: self.layout_processes(&metadata),
            metadata,
            hook: self.post_command_discovery_hook.clone(),
            hook_deadline: Instant::now() + SAVED_COMMAND_HOOK_TIMEOUT,
            recipient,
        };
        let worker = match &self.layout_worker {
            Some(worker) => worker,
            None => self.layout_worker.insert(LayoutWorker::start(
                self.bus.senders.clone(),
                self.bus.os_input.clone(),
            )?),
        };
        worker
            .jobs
            .send(job)
            .map_err(|_| anyhow!("the layout worker has stopped"))
    }
}

struct Worker {
    senders: ThreadSenders,
    os_input: Option<Box<dyn ServerOsApi>>,
    /// Once a layout has been reported, a session gone clean again still has to replace it:
    /// otherwise periodic checkpoints keep rewriting the panes and agents it used to have.
    layout_reported: bool,
}

impl Worker {
    fn deliver(&mut self, job: LayoutJob) -> Result<()> {
        let LayoutJob {
            mut metadata,
            mut processes,
            hook,
            hook_deadline,
            recipient,
        } = job;
        if let (Some(hook), Some(os_input)) = (hook, &self.os_input) {
            processes.foreground_commands =
                os_input.filter_saved_commands(processes.foreground_commands, &hook, hook_deadline);
        }
        processes.fill(&mut metadata);
        match recipient {
            LayoutRecipient::Client(client_id, completion_tx) => {
                let text = match session_serialization::serialize_session_layout(metadata.into()) {
                    Ok((kdl_layout, _pane_contents)) => kdl_layout,
                    Err(error) => error,
                };
                self.senders
                    .send_to_server(ServerInstruction::Log(vec![text], client_id, completion_tx))
                    .context("Failed to dump layout")
            },
            LayoutRecipient::Plugin {
                plugin_id,
                response_channel,
                trace,
            } => {
                trace.mark("plugin queued");
                self.senders
                    .send_to_plugin(PluginInstruction::DumpLayoutToPlugin {
                        session_layout_metadata: metadata,
                        plugin_id,
                        response_channel,
                        trace,
                    })
                    .context("Failed to dump layout")
            },
            LayoutRecipient::PeriodicSave => self.report_layout(metadata),
            LayoutRecipient::Save {
                session_name,
                session_info,
                ending,
                completion_tx,
            } => {
                self.save_session(metadata, session_name, session_info, ending, completion_tx);
                Ok(())
            },
        }
    }

    fn report_layout(&mut self, metadata: SessionLayoutMetadata) -> Result<()> {
        if !metadata.is_dirty() && !self.layout_reported {
            return Ok(());
        }
        match session_serialization::serialize_session_layout(metadata.into()) {
            Ok(kdl_layout_and_pane_contents) => {
                self.layout_reported = true;
                self.senders
                    .send_to_background_jobs(BackgroundJob::ReportLayoutInfo(
                        kdl_layout_and_pane_contents,
                    ))
                    .context("Failed to dump layout")?;
            },
            Err(e) => {
                log::error!("Failed to log layout to HD: {}", e);
            },
        }
        Ok(())
    }

    fn save_session(
        &mut self,
        metadata: SessionLayoutMetadata,
        session_name: SessionName,
        session_info: SessionInfo,
        ending: bool,
        mut completion_tx: Option<NotificationEnd>,
    ) {
        // As for `report_layout`: a session that was never changed is not worth restoring.
        if ending && !metadata.is_dirty() && !self.layout_reported {
            return;
        }
        // The requester learns whether the checkpoint was published, or why not.
        let report_failure = |completion: &mut Option<NotificationEnd>, error: String| {
            if let Some(completion) = completion.as_mut() {
                completion.set_exit_status(1);
                completion.set_error_message(error);
            }
        };
        match session_serialization::serialize_session_layout(metadata.into()) {
            Ok(kdl_and_files) => {
                self.layout_reported = true;
                let checkpoint = &self.senders.session_checkpoint;
                let written = if ending {
                    checkpoint.write_last(session_name, session_info, &kdl_and_files)
                } else {
                    checkpoint.write(session_name, session_info, &kdl_and_files)
                };
                match written {
                    Ok(()) => {
                        if let Some(completion) = completion_tx.as_mut() {
                            completion.confirm();
                        }
                        let timestamp_millis = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_millis() as u64;
                        let _ =
                            self.senders
                                .send_to_plugin(PluginInstruction::UpdateSessionSaveTime(
                                    timestamp_millis,
                                ));
                    },
                    Err(error) => {
                        report_failure(
                            &mut completion_tx,
                            format!("Failed to save session: {error:#}"),
                        );
                        Err::<(), _>(error).non_fatal();
                    },
                }

                let _ = self
                    .senders
                    .send_to_background_jobs(BackgroundJob::ReportLayoutInfo(kdl_and_files));
            },
            Err(e) => {
                log::error!("Failed to serialize layout: {}", e);
                report_failure(
                    &mut completion_tx,
                    format!("Failed to serialize session layout: {e}"),
                );
            },
        }
    }
}
