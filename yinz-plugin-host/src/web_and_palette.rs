use super::PluginThread;
use crate::{web_agent_tasks, yinz_exports};
use yinz_bus::command_palette::{AgentLabelsRequest, AgentRequest};
use yinz_bus::screen::ScreenInstruction;
use yinz_bus::web::WebInstruction;
use yinz_runtime::errors::prelude::*;

impl PluginThread<'_> {
    pub(super) fn palette_agent(&self, request: Box<AgentRequest>) {
        if self.update_pause.is_some() {
            self.bus
                .senders
                .send_to_screen(ScreenInstruction::CommandPalette(
                    yinz_bus::command_palette::Instruction::AgentReply {
                        client: request.client,
                        opening: request.opening,
                        step: request.step,
                        reply: Err(
                            "session update has paused agent actions; retry after reconnect".into(),
                        ),
                    },
                ))
                .non_fatal();
            return;
        }
        let native_task = self.native_tasks.start();
        let senders = self.bus.senders.clone();
        let data = self.palette_data.clone();
        let shutdown = self.shutdown_send.clone();
        yinz_bus::global_async_runtime::get_tokio_runtime().spawn_blocking(move || {
            let _shutdown = shutdown;
            let _native_task = native_task;
            yinz_exports::palette_agents::handle(*request, &senders, &data);
        });
    }

    pub(super) fn web(&mut self, instruction: WebInstruction) {
        match instruction {
            WebInstruction::Activate => {
                // Paused clocks and starts resume once through ResumeAfterUpdate.
                if self.update_pause.is_none() {
                    self.web_requests
                        .activate(&mut self.plugin_bridge, self.initiating_client_id);
                }
            },
            WebInstruction::Request { request, reply } => {
                if self.update_pause.is_some() {
                    reply.send(yinz_types::web::WebReply::Unavailable {
                        reason: "session update in progress".into(),
                        retry_after_s: 5,
                    });
                    return;
                }
                self.web_requests.request(
                    &mut self.plugin_bridge,
                    request,
                    reply,
                    self.initiating_client_id,
                    self.shutdown_send.clone(),
                );
            },
            WebInstruction::AgentView(call) => {
                web_agent_tasks::dispatch(
                    *call,
                    self.web_host.clone(),
                    self.update_pause.is_some(),
                    &self.native_tasks,
                    self.bus.senders.clone(),
                    self.palette_data.clone(),
                    self.shutdown_send.clone(),
                );
            },
        }
    }

    pub(super) fn palette_agent_labels(&self, request: AgentLabelsRequest) {
        let senders = self.bus.senders.clone();
        let data = self.palette_data.clone();
        let shutdown = self.shutdown_send.clone();
        yinz_bus::global_async_runtime::get_tokio_runtime().spawn_blocking(move || {
            let _shutdown = shutdown;
            yinz_exports::palette_agents::labels(request, &senders, &data);
        });
    }
}
