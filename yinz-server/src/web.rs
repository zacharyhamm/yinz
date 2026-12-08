//! Session-owned bridge; the web crate has no dependency on bus or plugin internals.
use crate::plugins::PluginInstruction;
use std::sync::{atomic::Ordering, Arc};
use yinz_bus::{
    thread_bus::ThreadSenders,
    web::{ReplySlot, WebInstruction, WebPluginParams},
};
use yinz_runtime::errors::prelude::*;
use yinz_storage::data_access::DataAccess;
use yinz_types::agent::control::{AgentResponse, WebTerminalInput};
use yinz_types::web::{Site, SiteHandle, WebRequest};
use yinz_web::{Backend, DispatchFuture, TerminalRefusal, TerminalSession, WebSettings};

pub(crate) struct PluginBackend {
    senders: ThreadSenders,
    site: SiteHandle,
    application: yinz_types::web::ApplicationHandle,
    data: Arc<DataAccess>,
}
impl PluginBackend {
    pub(crate) fn new(
        senders: ThreadSenders,
        site: SiteHandle,
        application: yinz_types::web::ApplicationHandle,
        data: Arc<DataAccess>,
    ) -> Self {
        Self {
            senders,
            site,
            application,
            data,
        }
    }
}

struct NativeTerminal(yinz_plugin_host::WebTerminal);
impl TerminalSession for NativeTerminal {
    fn read(&self, after: Option<String>, wait_ms: u32) -> AgentResponse {
        self.0.read(after, wait_ms)
    }
    fn input(&self, data: WebTerminalInput) -> AgentResponse {
        self.0.input(data)
    }
}
impl Backend for PluginBackend {
    fn dispatch(&self, request: WebRequest) -> DispatchFuture {
        let (reply, receiver) = ReplySlot::new();
        let sent = self
            .senders
            .send_to_plugin(PluginInstruction::Web(WebInstruction::Request {
                request: Box::new(request),
                reply,
            }))
            .is_ok();
        Box::pin(async move {
            if sent {
                receiver.await.ok()
            } else {
                None
            }
        })
    }
    fn site(&self) -> Option<Arc<Site>> {
        self.site.current()
    }
    fn application(&self) -> Option<yinz_types::web::ApplicationStatus> {
        Some(self.application.current())
    }
    fn quiesced(&self) -> bool {
        self.senders.session_update_quiesced.load(Ordering::Acquire)
    }
    fn activate(&self) {
        self.senders
            .send_to_plugin(PluginInstruction::Web(WebInstruction::Activate))
            .context("activate web plugin")
            .non_fatal();
    }
    fn session_name(&self) -> String {
        self.senders.session.current().to_string()
    }
    fn open_terminal(
        &self,
        agent: serde_json::Value,
    ) -> Result<Box<dyn TerminalSession>, TerminalRefusal> {
        yinz_plugin_host::WebTerminal::open(agent, self.senders.clone(), self.data.clone())
            .map(|terminal| Box::new(NativeTerminal(terminal)) as Box<dyn TerminalSession>)
            .map_err(|refusal| TerminalRefusal {
                code: refusal.code.into(),
                message: refusal.message,
            })
    }
}

pub(crate) fn configure(
    config: &yinz_config::config::Config,
    data_dir: &std::path::Path,
) -> Result<Option<(WebSettings, WebPluginParams)>> {
    if !config.web.enabled() {
        return Ok(None);
    }
    let settings = WebSettings::from_config(&config.web, data_dir)?;
    let plugin = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
        &config.web.plugin_or_default(),
        &None,
        Some(&config.plugins),
        None,
    )
    .map_err(|e| anyhow!(e))
    .context("resolve web plugin")?;
    let application = yinz_types::web::ApplicationHandle::default();
    application.set(yinz_types::web::ApplicationStatus {
        phase: yinz_types::web::ApplicationPhase::Loading,
        ..Default::default()
    });
    Ok(Some((
        settings,
        WebPluginParams {
            plugin,
            site: SiteHandle::default(),
            application,
        },
    )))
}

#[cfg(test)]
#[path = "unit/web.rs"]
mod tests;
