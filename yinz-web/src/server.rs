//! The public API of the web server: settings, status, the plugin [`Backend`] and the
//! [`WebServer`] handle that owns the listener task.
//!
//! All state lives in one `Arc<State>` per `WebServer`; nothing is `static`.

use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use yinz_runtime::errors::prelude::*;
use yinz_types::agent::control::{AgentResponse, WebTerminalInput};
use yinz_types::input::web::WebConfig;
use yinz_types::web::{Site, WebReply, WebRequest};

pub const DEFAULT_GET_TIMEOUT: Duration = Duration::from_secs(15);
/// Above the 32 s deadline of a prompt to a peer session.
pub const DEFAULT_POST_TIMEOUT: Duration = Duration::from_secs(45);
pub const DEFAULT_HEADER_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_RETRY_INTERVAL: Duration = Duration::from_secs(3);
pub const DEFAULT_MAX_CONNECTIONS: usize = 64;

/// What [`Backend::dispatch`] returns.
pub type DispatchFuture = Pin<Box<dyn Future<Output = Option<WebReply>> + Send>>;

/// A native terminal stream over one agent, resolved once when the web plugin admits it.
/// The owning screen still checks the agent's identity on every call. Calls block, so
/// run them off the async runtime.
pub trait TerminalSession: Send + Sync + 'static {
    /// The next frame after `after`, waiting up to `wait_ms` for output.
    fn read(&self, after: Option<String>, wait_ms: u32) -> AgentResponse;
    fn input(&self, data: WebTerminalInput) -> AgentResponse;
}

/// Why [`Backend::open_terminal`] refused: an API error code and its message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalRefusal {
    pub code: String,
    pub message: String,
}

/// The session behind the server: the plugin thread, the frozen site and the update state.
pub trait Backend: Send + Sync + 'static {
    /// `None`: the reply slot was dropped (plugin thread exited or instance disposed), 503.
    fn dispatch(&self, request: WebRequest) -> DispatchFuture;
    fn site(&self) -> Option<Arc<Site>>;
    /// Private configured-app readiness. Older/custom backends can omit it.
    fn application(&self) -> Option<yinz_types::web::ApplicationStatus> {
        None
    }
    /// Whether a live update has quiesced the session (`senders.session_update_quiesced`).
    fn quiesced(&self) -> bool;
    /// Idempotent pulse at bind and on the bounded listener poll.
    fn activate(&self);
    /// Read per call; sessions can be renamed.
    fn session_name(&self) -> String;
    /// Resolves the browser's agent reference (`{id, kind, session_id}`) for a native
    /// terminal stream. Blocks. Backends without native terminals refuse.
    fn open_terminal(
        &self,
        agent: serde_json::Value,
    ) -> Result<Box<dyn TerminalSession>, TerminalRefusal> {
        let _ = agent;
        Err(TerminalRefusal {
            code: "unsupported".into(),
            message: "This server has no native terminal stream".into(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebSettings {
    /// `127.0.0.1:7419` by default.
    pub bind: SocketAddr,
    pub startup_config: Option<WebConfig>,
    /// Extra exact hosts, added to loopback and `*.ts.net`.
    pub allowed_hosts: Vec<String>,
    /// Extra exact origins, `scheme://host:port`.
    pub allowed_origins: Vec<String>,
    /// Empty turns the Tailscale identity check off.
    pub tailscale_users: Vec<String>,
    pub session_days: u32,
    pub data_dir: PathBuf,
    pub get_timeout: Duration,
    pub post_timeout: Duration,
    pub header_timeout: Duration,
    /// Plus 0-1 s of jitter; tests use 50 ms.
    pub retry_interval: Duration,
    pub max_connections: usize,
}

impl WebSettings {
    /// The effective settings of a `web { }` block, or the reason it cannot start.
    pub fn from_config(c: &WebConfig, data_dir: &Path) -> Result<Self> {
        c.validate()
            .map_err(|error| anyhow!(error))
            .context("invalid web config")?;
        let bind = c
            .bind_addr()
            .map_err(|error| anyhow!(error))
            .context("invalid web bind address")?;
        Ok(WebSettings {
            bind,
            startup_config: Some(c.clone()),
            allowed_hosts: c.allowed_hosts.clone(),
            allowed_origins: c.allowed_origins.clone(),
            tailscale_users: c.tailscale_users.clone(),
            session_days: c.session_days_or_default(),
            data_dir: data_dir.to_path_buf(),
            get_timeout: DEFAULT_GET_TIMEOUT,
            post_timeout: DEFAULT_POST_TIMEOUT,
            header_timeout: DEFAULT_HEADER_TIMEOUT,
            retry_interval: DEFAULT_RETRY_INTERVAL,
            max_connections: DEFAULT_MAX_CONNECTIONS,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebStatus {
    Disabled,
    WaitingForPassword,
    Quiesced,
    Binding { attempts: u32, last_error: String },
    Serving { addr: SocketAddr },
    Stopped,
}

/// The running server. Dropping it stops the listener without blocking.
pub struct WebServer {
    cancel: CancellationToken,
    status: watch::Receiver<WebStatus>,
}

impl WebServer {
    pub fn start(
        settings: WebSettings,
        backend: Arc<dyn Backend>,
        rt: &tokio::runtime::Handle,
    ) -> Self {
        let auth = Arc::new(crate::auth::Auth::new(
            settings.data_dir.clone(),
            crate::auth::AuthConfig {
                session_days: settings.session_days,
            },
            Arc::new(crate::auth::SystemClock),
        ));
        Self::start_with_auth(settings, backend, rt, auth)
    }
    pub(crate) fn start_with_auth(
        settings: WebSettings,
        backend: Arc<dyn Backend>,
        rt: &tokio::runtime::Handle,
        auth: Arc<crate::auth::Auth>,
    ) -> Self {
        let cancel = CancellationToken::new();
        let (status, receiver) = watch::channel(WebStatus::WaitingForPassword);
        let state = Arc::new(crate::service::State {
            auth,
            siri_commands: Default::default(),
            request_id: std::sync::atomic::AtomicU64::new(1),
            io_work: Arc::new(tokio::sync::Semaphore::new(4)),
            settings,
            backend,
            funnel_warning: std::sync::Mutex::new(None),
            terminal_sockets: Default::default(),
        });
        rt.spawn(crate::listener::run(state, cancel.clone(), status));
        WebServer {
            cancel,
            status: receiver,
        }
    }

    #[cfg(test)]
    pub(crate) fn status_receiver(&self) -> watch::Receiver<WebStatus> {
        self.status.clone()
    }

    pub fn status(&self) -> WebStatus {
        self.status.borrow().clone()
    }

    pub fn local_addr(&self) -> Option<SocketAddr> {
        match self.status() {
            WebStatus::Serving { addr } => Some(addr),
            _ => None,
        }
    }

    /// Cancel only; never blocks. The listener frees the port at once and drains in the
    /// background.
    pub fn stop(&self) {
        self.cancel.cancel();
    }
}

impl Drop for WebServer {
    fn drop(&mut self) {
        self.stop()
    }
}
