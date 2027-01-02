//! Filesystem locations, resolved once from explicit inputs.
//!
//! [`PathInputs`] is the only code that reads the process: its environment, its uid and the
//! platform's base directories. [`RuntimePaths::resolve`] turns those inputs into every directory
//! Yinz uses without reading the environment again, so two values built from different inputs
//! can coexist in one process. A server session carries its paths and host identity together in a
//! [`RuntimeContext`]; client-side processes resolve their paths once at startup and pass them
//! down.

use crate::consts::{
    CLIENT_SERVER_CONTRACT_DIR, CONFIG_OVERLAY_DIR_NAME, SYSTEM_DEFAULT_CONFIG_DIR,
    SYSTEM_DEFAULT_DATA_DIR_PREFIX, YINZ_SOCK_MAX_LENGTH,
};
use crate::errors::prelude::*;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use yinz_types::internal_ids::{HostId, SessionName};

/// The environment variable that pins the socket directory's base.
pub use crate::envs::SOCKET_DIR_ENV_KEY;

/// Where libxkbcommon finds keymaps, unless `XKB_CONFIG_ROOT` names another directory.
const KEYMAP_DIR: &str = "/usr/share/X11/xkb";

/// The config folder under the home directory.
const HOME_CONFIG_LOCATION: &str = ".config/yinz";

/// Everything path resolution depends on, captured from the process in one place.
///
/// Tests build this directly, usually through [`PathInputs::for_root`], so resolution can be
/// exercised for any environment without mutating the test process's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathInputs {
    /// `YINZ_TEST_CACHE_DIR`: the exact cache dir.
    pub test_cache_dir: Option<PathBuf>,
    /// `YINZ_TEST_CACHE_ROOT`: a root under which each process gets `<pid>/cache`.
    pub test_cache_root: Option<PathBuf>,
    pub pid: u32,
    /// `YINZ_SOCKET_DIR`: the socket directory's base, before the contract suffix.
    pub socket_dir: Option<PathBuf>,
    /// `YINZ_HOST_ID`: overrides every other source of the host id.
    pub host_id_env: Option<String>,
    pub temp_dir: PathBuf,
    pub uid: u32,
    pub home_dir: Option<PathBuf>,
    pub terminfo: Option<OsString>,
    pub terminfo_dirs: Option<OsString>,
    /// `XDG_RUNTIME_DIR` or the platform's equivalent.
    pub runtime_dir: Option<PathBuf>,
    /// The platform's per-user directories for Yinz (`directories::ProjectDirs`).
    pub project_cache_dir: PathBuf,
    pub project_config_dir: PathBuf,
    pub project_data_dir: PathBuf,
    pub project_runtime_dir: Option<PathBuf>,
    /// `/etc/yinz`.
    pub system_config_dir: PathBuf,
    /// `<PREFIX>/share/yinz`.
    pub system_data_dir: PathBuf,
    /// `XKB_CONFIG_ROOT`, which libxkbcommon reads too, or the directory that it uses without.
    pub keymap_dir: PathBuf,
    /// `WAYLAND_DISPLAY`: the socket of the Wayland desktop, or its name in `runtime_dir`.
    pub wayland_display: Option<PathBuf>,
}

impl PathInputs {
    /// Capture the inputs from this process's environment and platform directories.
    pub fn from_process() -> Result<Self> {
        let project = directories::ProjectDirs::from("org", "Yinz Contributors", "Yinz")
            .context("Could not determine the home directory for Yinz; set HOME")?;
        let base = directories::BaseDirs::new();
        Ok(Self {
            test_cache_dir: std::env::var_os("YINZ_TEST_CACHE_DIR").map(PathBuf::from),
            test_cache_root: std::env::var_os("YINZ_TEST_CACHE_ROOT").map(PathBuf::from),
            pid: std::process::id(),
            socket_dir: std::env::var(SOCKET_DIR_ENV_KEY).ok().map(PathBuf::from),
            host_id_env: std::env::var(crate::host_identity::HOST_ID_ENV).ok(),
            temp_dir: std::env::temp_dir(),
            uid: current_uid(),
            home_dir: base.as_ref().map(|dirs| dirs.home_dir().to_path_buf()),
            terminfo: std::env::var_os("TERMINFO"),
            terminfo_dirs: std::env::var_os("TERMINFO_DIRS"),
            runtime_dir: base
                .as_ref()
                .and_then(|dirs| dirs.runtime_dir())
                .map(Path::to_path_buf),
            project_cache_dir: project.cache_dir().to_path_buf(),
            project_config_dir: project.config_dir().to_path_buf(),
            project_data_dir: project.data_dir().to_path_buf(),
            project_runtime_dir: project.runtime_dir().map(Path::to_path_buf),
            system_config_dir: PathBuf::from(SYSTEM_DEFAULT_CONFIG_DIR),
            system_data_dir: Path::new(SYSTEM_DEFAULT_DATA_DIR_PREFIX).join("share/yinz"),
            keymap_dir: std::env::var_os("XKB_CONFIG_ROOT")
                .unwrap_or_else(|| KEYMAP_DIR.into())
                .into(),
            wayland_display: std::env::var_os("WAYLAND_DISPLAY").map(PathBuf::from),
        })
    }

    /// Inputs that place every directory under `root`, with no overrides and no runtime dir: the
    /// home is `root/home`, the socket base `root/run`, the temp dir `root/tmp`, and the platform
    /// and system directories hang off `root` as well, except for the system's keymaps. For tests
    /// and other isolated contexts.
    pub fn for_root(root: &Path) -> Self {
        Self {
            test_cache_dir: None,
            test_cache_root: None,
            pid: std::process::id(),
            socket_dir: Some(root.join("run")),
            host_id_env: None,
            temp_dir: root.join("tmp"),
            uid: current_uid(),
            home_dir: Some(root.join("home")),
            terminfo: None,
            terminfo_dirs: None,
            runtime_dir: None,
            project_cache_dir: root.join("cache"),
            project_config_dir: root.join("config"),
            project_data_dir: root.join("data"),
            project_runtime_dir: None,
            system_config_dir: root.join("etc/yinz"),
            system_data_dir: root.join("usr/share/yinz"),
            keymap_dir: KEYMAP_DIR.into(),
            wayland_display: None,
        }
    }
}

#[cfg(unix)]
fn current_uid() -> u32 {
    nix::unistd::Uid::current().as_raw()
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

/// Where configuration is looked for, in order: the home config dir, the platform (XDG) config
/// dir, then the system dir.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConfigSearch {
    home: Option<PathBuf>,
    xdg: Option<PathBuf>,
    system: Option<PathBuf>,
    /// The platform config dir is also the data dir, as it is on macOS. It then exists without
    /// anyone having configured Yinz.
    xdg_holds_data: bool,
}

impl ConfigSearch {
    pub fn new(home: Option<PathBuf>, xdg: PathBuf, system: PathBuf) -> Self {
        Self {
            home,
            xdg: Some(xdg),
            system: Some(system),
            xdg_holds_data: false,
        }
    }

    /// Tell the search where Yinz keeps its data, which can be the platform config dir.
    pub fn with_data_dir(mut self, data_dir: &Path) -> Self {
        self.xdg_holds_data = self.xdg.as_deref() == Some(data_dir);
        self
    }

    /// A search that looks nowhere: no config dir is ever found or created. For callers that
    /// must not depend on the machine they run on, such as tests of explicit config dirs.
    pub fn empty() -> Self {
        Self::default()
    }

    /// `~/.config/yinz`, when there is a home directory.
    pub fn home_config_dir(&self) -> Option<PathBuf> {
        self.home.clone()
    }

    /// The platform's per-user config dir.
    pub fn xdg_config_dir(&self) -> Option<PathBuf> {
        self.xdg.clone()
    }

    /// Keep a first-run file beside existing per-user layers. System layers may be
    /// read at startup, but a per-user bootstrap belongs in the preferred user directory.
    /// So does one whose platform directory holds only Yinz's data.
    pub fn user_bootstrap_dir(&self, layers: Option<&Path>) -> Option<PathBuf> {
        if layers.is_some() && layers == self.xdg.as_deref() && self.xdg_is_configured() {
            self.xdg.clone()
        } else {
            self.home.clone().or_else(|| self.xdg.clone())
        }
    }

    fn xdg_is_configured(&self) -> bool {
        !self.xdg_holds_data
            || self.xdg.as_deref().is_some_and(|dir| {
                ["config.kdl", CONFIG_OVERLAY_DIR_NAME, "layouts", "themes"]
                    .iter()
                    .any(|entry| dir.join(entry).exists())
            })
    }

    /// The per-user directory `config.kdl` belongs in: the home one when it exists, else an
    /// existing platform one, else the home one, which this does not create. A new home
    /// directory would hide a configuration kept in the platform one.
    pub fn user_config_dir(&self) -> Option<PathBuf> {
        self.user_bootstrap_dir(self.find_default_config_dir().as_deref())
    }

    /// Order in which config directories are checked.
    pub fn default_config_dirs(&self) -> Vec<Option<PathBuf>> {
        vec![self.home.clone(), self.xdg.clone(), self.system.clone()]
    }

    /// The first existing config directory, in [`Self::default_config_dirs`] order.
    pub fn find_default_config_dir(&self) -> Option<PathBuf> {
        self.default_config_dirs()
            .into_iter()
            .flatten()
            .find(|dir| dir.exists())
    }

    fn try_create_home_config_dir(&self) {
        if let Some(dir) = &self.home
            && let Err(e) = std::fs::create_dir_all(dir)
        {
            log::error!("Failed to create config dir: {:?}", e);
        }
    }

    /// The first existing conventional config dir, creating the home one only when none exists.
    ///
    /// For a save into `config.d` from a session without a config dir, such as one started with
    /// only `--config <file>`: the loader and the config watcher read `config.d` from
    /// [`Self::find_default_config_dir`], so what is written here is what they find, and an
    /// existing conventional dir is never shadowed by a new home one.
    ///
    /// [`Self::user_config_dir`], where the first start puts `config.kdl`, differs from this: it
    /// creates nothing and never answers with the system dir.
    pub fn find_or_create_default_config_dir(&self) -> Option<PathBuf> {
        self.find_default_config_dir().or_else(|| {
            self.try_create_home_config_dir();
            self.find_default_config_dir()
        })
    }

    pub fn default_layout_dir(&self) -> Option<PathBuf> {
        crate::home::get_layout_dir(self.find_default_config_dir())
    }

    pub fn default_user_plugin_dir(&self) -> Option<PathBuf> {
        crate::home::get_user_plugin_dir(self.find_default_config_dir())
    }

    /// The configured layout dir, else the `layouts` folder of `config_dir` or of the first
    /// existing conventional config dir, made absolute against the cwd.
    pub fn layout_dir_or_default(
        &self,
        configured: Option<PathBuf>,
        config_dir: Option<PathBuf>,
    ) -> Option<PathBuf> {
        crate::home::layout_dir_for(
            configured,
            config_dir.or_else(|| self.find_default_config_dir()),
        )
    }

    /// The user's plugin folder for a session: see [`crate::home::user_plugin_dir_for`].
    pub fn user_plugin_dir_or_default(
        &self,
        configured: Option<PathBuf>,
        config_dir: Option<PathBuf>,
    ) -> Option<PathBuf> {
        crate::home::user_plugin_dir_for(
            configured,
            config_dir.or_else(|| self.find_default_config_dir()),
        )
    }
}

/// Every directory Yinz uses, resolved from one [`PathInputs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimePaths {
    data_dir: PathBuf,
    xdg_data_dir: PathBuf,
    cache_dir: PathBuf,
    session_info_dir: PathBuf,
    socket_dir: PathBuf,
    tmp_dir: PathBuf,
    log_dir: PathBuf,
    log_file: PathBuf,
    plugin_tmp_dir: PathBuf,
    config: ConfigSearch,
    home_dir: Option<PathBuf>,
    terminfo: Option<OsString>,
    terminfo_dirs: Option<OsString>,
    host_id_env: Option<String>,
    keymap_dir: PathBuf,
    wayland_display: Option<PathBuf>,
}

impl RuntimePaths {
    /// Resolve every directory from `inputs`. Reads no environment; it only checks which data
    /// dir exists, as the default data dir always has.
    ///
    /// Errors when no socket directory can be determined: no `YINZ_SOCKET_DIR`, no runtime dir
    /// and no home directory.
    pub fn resolve(inputs: &PathInputs) -> Result<Self> {
        let data_dir = [&inputs.project_data_dir, &inputs.system_data_dir]
            .into_iter()
            .find(|dir| dir.exists())
            .unwrap_or(&inputs.project_data_dir)
            .clone();
        let cache_dir = inputs
            .test_cache_dir
            .clone()
            .or_else(|| {
                inputs
                    .test_cache_root
                    .as_ref()
                    .map(|root| root.join(inputs.pid.to_string()).join("cache"))
            })
            .unwrap_or_else(|| inputs.project_cache_dir.clone());
        let session_info_dir = cache_dir
            .join(CLIENT_SERVER_CONTRACT_DIR.as_str())
            .join("session_info");
        let tmp_dir = tmp_dir(inputs);
        let log_dir = tmp_dir.join("yinz-log");
        let log_file = log_dir.join("yinz.log");
        // The folder plugins see as `/tmp`. A child of the tmp dir rather than that folder
        // itself, which also holds the server log, pane dumps and agent markers.
        let plugin_tmp_dir = tmp_dir.join("plugin-tmp");
        let mut socket_dir = socket_root(inputs, &tmp_dir)?;
        socket_dir.push(CLIENT_SERVER_CONTRACT_DIR.as_str());
        Ok(Self {
            data_dir,
            xdg_data_dir: inputs.project_data_dir.clone(),
            cache_dir,
            session_info_dir,
            socket_dir,
            tmp_dir,
            log_dir,
            log_file,
            plugin_tmp_dir,
            config: ConfigSearch::new(
                inputs
                    .home_dir
                    .as_ref()
                    .map(|home| home.join(HOME_CONFIG_LOCATION)),
                inputs.project_config_dir.clone(),
                inputs.system_config_dir.clone(),
            )
            .with_data_dir(&inputs.project_data_dir),
            home_dir: inputs.home_dir.clone(),
            terminfo: inputs.terminfo.clone(),
            terminfo_dirs: inputs.terminfo_dirs.clone(),
            host_id_env: inputs.host_id_env.clone(),
            keymap_dir: inputs.keymap_dir.clone(),
            wayland_display: wayland_display(inputs),
        })
    }

    /// [`Self::resolve`] over [`PathInputs::from_process`].
    pub fn from_process() -> Result<Self> {
        Self::resolve(&PathInputs::from_process()?)
    }

    pub(crate) fn terminfo_env(&self, name: &str) -> Option<OsString> {
        match name {
            "HOME" => self.home_dir.clone().map(PathBuf::into_os_string),
            "TERMINFO" => self.terminfo.clone(),
            "TERMINFO_DIRS" => self.terminfo_dirs.clone(),
            _ => None,
        }
    }

    /// The same paths with the session data dir replaced, as `--data-dir` does. The XDG data dir
    /// is unchanged.
    pub fn with_data_dir(mut self, data_dir: PathBuf) -> Self {
        self.data_dir = data_dir;
        self
    }

    /// The session data dir: `--data-dir`, else the first existing of the XDG and system data
    /// dirs, else the XDG one.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// The platform's per-user data dir. Never the system dir and never replaced by
    /// [`Self::with_data_dir`]: the pi extension and Bubblewrap state live here.
    pub fn xdg_data_dir(&self) -> &Path {
        &self.xdg_data_dir
    }

    pub fn home_dir(&self) -> Option<&Path> {
        self.home_dir.as_deref()
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// `<cache>/cv<N>/session_info`.
    pub fn with_session_info_dir(mut self, directory: PathBuf) -> Self {
        self.session_info_dir = directory;
        self
    }

    pub fn session_info_dir(&self) -> &Path {
        &self.session_info_dir
    }

    /// Local session sockets: the socket base with `cv<CLIENT_SERVER_CONTRACT_VERSION>`
    /// appended.
    pub fn socket_dir(&self) -> &Path {
        &self.socket_dir
    }

    /// Where the graphical apps in this machine's panes wait for a window.
    pub fn app_socket_dir(&self) -> PathBuf {
        self.socket_dir.join(crate::session_socket::APP_SOCKET_DIR)
    }

    /// The keymaps of this system, for the keyboard that graphical apps get.
    pub fn keymap_dir(&self) -> &Path {
        &self.keymap_dir
    }

    /// The socket of the Wayland desktop that this process was started on, if there is one.
    pub fn wayland_display(&self) -> Option<&Path> {
        self.wayland_display.as_deref()
    }

    /// `<temp>/yinz-<uid>`: the server log, pane dumps and agent markers.
    pub fn tmp_dir(&self) -> &Path {
        &self.tmp_dir
    }

    pub fn log_dir(&self) -> &Path {
        &self.log_dir
    }

    pub fn log_file(&self) -> &Path {
        &self.log_file
    }

    /// The folder plugins see as `/tmp`.
    pub fn plugin_tmp_dir(&self) -> &Path {
        &self.plugin_tmp_dir
    }

    pub fn config(&self) -> &ConfigSearch {
        &self.config
    }

    /// The `YINZ_HOST_ID` captured with the inputs.
    pub fn host_id_env(&self) -> Option<&str> {
        self.host_id_env.as_deref()
    }

    pub fn session_info_folder(&self, session_name: &SessionName) -> PathBuf {
        self.session_info_dir.join(session_name)
    }

    /// Legacy flat metadata path. Read current metadata through `SessionCheckpoint`.
    pub fn session_info_cache_file(&self, session_name: &SessionName) -> PathBuf {
        self.session_info_folder(session_name)
            .join("session-metadata.kdl")
    }

    /// Logical resurrection path passed over IPC; the server resolves its checkpoint when
    /// loading.
    pub fn session_layout_cache_file(&self, session_name: &SessionName) -> PathBuf {
        self.session_info_folder(session_name)
            .join("session-layout.kdl")
    }

    /// A single session entry under the resolved socket directory.
    pub fn socket_path(&self, session_name: &SessionName) -> Result<PathBuf> {
        crate::session_socket::validate_session_name(session_name.as_str())
            .map_err(anyhow::Error::msg)?;
        let path = self.socket_dir.join(session_name);
        crate::session_socket::validate_socket_path(&path, 0)?;
        Ok(path)
    }

    /// The inputs the host-side agent services read, from these paths and this process.
    pub fn agent_environment(&self) -> yinz_agent_runtime::AgentEnvironment {
        yinz_agent_runtime::AgentEnvironment {
            socket_dir: self.socket_dir.clone(),
            log_dir: self.log_dir.clone(),
            log_file: self.log_file.clone(),
            xdg_data_dir: self.xdg_data_dir.clone(),
            server_binary: crate::own_binary::server_binary().cloned(),
            ensure_secure_dir: crate::shared::ensure_secure_dir,
        }
    }

    /// The longest session name whose socket still fits under this socket dir.
    pub fn max_session_name_bytes(&self) -> usize {
        max_session_name_bytes(&self.socket_dir)
    }

    /// Create the cache, config and session-info folders, then prune empty session folders.
    pub fn create_config_and_cache_folders(&self) {
        if let Err(e) = std::fs::create_dir_all(&self.cache_dir) {
            log::error!("Failed to create cache dir: {:?}", e);
        }
        if let Some(config_dir) = self.config.find_default_config_dir()
            && let Err(e) = std::fs::create_dir_all(config_dir.as_path())
        {
            log::error!("Failed to create config dir: {:?}", e);
        }
        // While session_info is a child of cache currently, it won't necessarily always be
        // this way, and so it's explicitly created here.
        if let Err(e) = std::fs::create_dir_all(&self.session_info_dir) {
            log::error!("Failed to create session_info cache dir: {:?}", e);
        }
        self.prune_empty_session_info_folders();
    }

    fn prune_empty_session_info_folders(&self) {
        let Ok(entries) = std::fs::read_dir(&self.session_info_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let is_empty = std::fs::read_dir(&path)
                .ok()
                .is_some_and(|mut iter| iter.next().is_none());
            if is_empty
                && let Err(e) = std::fs::remove_dir(&path)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                log::debug!("Failed to prune empty session folder {:?}: {:?}", path, e);
            }
        }
    }
}

/// The longest session name whose socket still fits under `socket_dir`.
pub fn max_session_name_bytes(socket_dir: &Path) -> usize {
    // Joining a one-byte name accounts for both the separator and the terminating NUL.
    YINZ_SOCK_MAX_LENGTH.saturating_sub(socket_dir.join("x").as_os_str().len())
}

#[cfg(unix)]
fn tmp_dir(inputs: &PathInputs) -> PathBuf {
    inputs.temp_dir.join(format!("yinz-{}", inputs.uid))
}

#[cfg(not(unix))]
fn tmp_dir(inputs: &PathInputs) -> PathBuf {
    inputs.temp_dir.join("yinz")
}

/// `WAYLAND_DISPLAY` as Wayland clients read it: a path, or a name in `XDG_RUNTIME_DIR`.
fn wayland_display(inputs: &PathInputs) -> Option<PathBuf> {
    let display = inputs.wayland_display.as_ref()?;
    if display.as_os_str().is_empty() {
        return None;
    }
    if display.is_absolute() {
        return Some(display.clone());
    }
    Some(inputs.runtime_dir.as_ref()?.join(display))
}

/// `YINZ_SOCKET_DIR`, else the runtime dir's `yinz`, else `~/.yinz/run`. Never the temp dir:
/// macOS gives every user a long `TMPDIR` that leaves too little room for a session name.
#[cfg(unix)]
fn socket_root(inputs: &PathInputs, _tmp_dir: &Path) -> Result<PathBuf> {
    if let Some(dir) = &inputs.socket_dir {
        return Ok(dir.clone());
    }
    // Keep the fallback short enough for Unix sockets, including on macOS.
    if let Some(runtime) = &inputs.runtime_dir {
        return Ok(runtime.join("yinz"));
    }
    inputs
        .home_dir
        .as_ref()
        .map(|home| home.join(".yinz/run"))
        .context("Could not determine the home directory for Yinz sockets; set YINZ_SOCKET_DIR")
}

#[cfg(not(unix))]
fn socket_root(inputs: &PathInputs, tmp_dir: &Path) -> Result<PathBuf> {
    Ok(inputs
        .socket_dir
        .clone()
        .or_else(|| inputs.project_runtime_dir.clone())
        .unwrap_or_else(|| tmp_dir.to_path_buf()))
}

/// A session's paths and host identity: the one value a server session carries to every thread
/// that reads either.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeContext {
    pub paths: Arc<RuntimePaths>,
    pub host_id: HostId,
}

impl RuntimeContext {
    /// Resolve the host id for `paths`' data dir: the captured `YINZ_HOST_ID`, then
    /// `configured`, then `<data_dir>/host-id`, then a newly minted id written there.
    pub fn open(paths: Arc<RuntimePaths>, configured: Option<&HostId>) -> Self {
        let host_id = crate::host_identity::resolve_host_id(
            paths.host_id_env(),
            paths.data_dir(),
            configured,
        );
        Self { paths, host_id }
    }

    /// A context for a caller that already holds the id.
    pub fn new(paths: Arc<RuntimePaths>, host_id: HostId) -> Self {
        Self { paths, host_id }
    }

    pub fn paths(&self) -> &Arc<RuntimePaths> {
        &self.paths
    }

    pub fn host_id(&self) -> &HostId {
        &self.host_id
    }
}

#[cfg(test)]
#[path = "unit/paths_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "unit/runtime_context_tests.rs"]
mod runtime_context_tests;
