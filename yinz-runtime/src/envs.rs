//! Uniformly operates YINZ* environment variables and those a child must not inherit.
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env::var;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, RwLock};
use yinz_types::data::SessionIncarnation;
use yinz_types::data::StatusTarget;
use yinz_types::internal_ids::{ClientId, SessionName};

pub const YINZ_ENV_KEY: &str = "YINZ";
pub use yinz_types::envs::SESSION_NAME_ENV_KEY;

pub fn get_session_name() -> Result<SessionName> {
    Ok(SessionName::new(var(SESSION_NAME_ENV_KEY)?))
}

/// Overrides for a child of a server: inside Yinz, in the session's current name.
///
/// The process environment keeps its startup name after a rename, so every spawn applies these.
pub fn child_session_env(session_name: &SessionName) -> [(String, String); 2] {
    [
        (YINZ_ENV_KEY.to_owned(), "0".to_owned()),
        (SESSION_NAME_ENV_KEY.to_owned(), session_name.to_string()),
    ]
}

/// Variables that make Git use a repository other than the one around its working directory.
///
/// A server started from a Git hook or a bare-dotfiles shell inherits them. Settings such as
/// `GIT_CONFIG_*` and `GIT_SSH*` are not listed because they do not select a repository.
pub const GIT_REPOSITORY_ENV_KEYS: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

/// Git in the repository that contains `directory`, whatever repository this process inherited.
pub fn git_command(directory: &Path) -> Command {
    let mut command = Command::new("git");
    for key in GIT_REPOSITORY_ENV_KEYS {
        command.env_remove(key);
    }
    command.arg("-C").arg(directory);
    command
}

/// The absolute data directory of the server that spawned this pane.
///
/// Read only to find that server's live update journal, which a hook installed without
/// `--data-dir` could not otherwise locate. Never a general `--data-dir` default: a yinz
/// started inside a pane would then silently share the outer session's database.
pub use yinz_types::envs::SESSION_DATA_DIR_ENV_KEY;

pub use yinz_types::envs::SOCKET_DIR_ENV_KEY;
/// Each client sees one active tab. Its numeric ID can be reused after close.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusViewport {
    pub targets: BTreeSet<StatusTarget>,
    pub tab_incarnation: String,
}

/// Screen publishes the current targets directly so a queued callback can check
/// visibility even when the plugin thread has yet to process the change notification.
#[derive(Clone, Debug, Default)]
pub struct StatusTargets {
    visible: Arc<RwLock<BTreeMap<ClientId, StatusViewport>>>,
    watched: Arc<std::sync::atomic::AtomicBool>,
}

impl StatusTargets {
    /// Only scoped rows need a feed wakeup for a change of viewport.
    pub fn set_watched(&self, watched: bool) {
        self.watched
            .store(watched, std::sync::atomic::Ordering::Release);
    }

    pub fn watched(&self) -> bool {
        self.watched.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn replace(&self, targets: BTreeMap<ClientId, StatusViewport>) -> bool {
        let mut current = self
            .visible
            .write()
            .unwrap_or_else(|error| error.into_inner());
        if *current == targets {
            return false;
        }
        *current = targets;
        true
    }

    pub fn read(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<ClientId, StatusViewport>> {
        self.visible
            .read()
            .unwrap_or_else(|error| error.into_inner())
    }
}

/// Mutable identity belongs to one server, never to the process environment.
#[derive(Clone, Debug)]
pub struct SessionState {
    pub status_targets: StatusTargets,
    name: Arc<RwLock<SessionName>>,
    incarnation: Arc<RwLock<SessionIncarnation>>,
    watched_source: Arc<RwLock<Option<ClientId>>>,
    // Standalone components can run without a socket registry.
    attachments: Arc<RwLock<Option<HashMap<u32, ClientId>>>>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self::new(SessionName::default())
    }
}

impl SessionState {
    /// A session with an incarnation of its own.
    pub fn new(name: SessionName) -> Self {
        Self {
            status_targets: StatusTargets::default(),
            name: Arc::new(RwLock::new(name)),
            incarnation: Arc::new(RwLock::new(SessionIncarnation {
                id: uuid::Uuid::new_v4().to_string(),
                legacy_session: None,
            })),
            watched_source: Arc::default(),
            attachments: Arc::default(),
        }
    }

    /// Which session this is, whatever its current name.
    pub fn incarnation(&self) -> SessionIncarnation {
        self.incarnation
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Continue the session that a live update hands to this server. Call it before any session
    /// thread starts.
    pub fn adopt_incarnation(&self, incarnation: SessionIncarnation) {
        *self
            .incarnation
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = incarnation;
    }

    pub fn register_attachment(&self, owner: ClientId) -> Option<ClientId> {
        self.attachments
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(owner.get(), owner)
    }

    pub fn retire_attachment(&self, owner: ClientId) {
        if let Some(owners) = self
            .attachments
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .as_mut()
            && owners.get(&owner.get()) == Some(&owner)
        {
            owners.remove(&owner.get());
        }
    }

    /// Resolve a public numeric target once, at the originating command boundary.
    pub fn resolve_client(&self, address: ClientId) -> Option<ClientId> {
        let owners = self
            .attachments
            .read()
            .unwrap_or_else(|error| error.into_inner());
        match owners.as_ref() {
            Some(owners) => owners
                .get(&address.get())
                .copied()
                .filter(|current| address.generation().is_none() || *current == address),
            None => Some(address),
        }
    }

    pub fn owns_attachment(&self, owner: ClientId) -> bool {
        self.resolve_client(owner) == Some(owner)
    }

    /// Screen owns the followed viewport, which can outlive its socket.
    pub fn set_watched_source(&self, client: Option<ClientId>) {
        *self
            .watched_source
            .write()
            .unwrap_or_else(|e| e.into_inner()) = client;
    }

    pub fn watched_source(&self) -> Option<ClientId> {
        *self
            .watched_source
            .read()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub fn has_render_recipient(&self, client: ClientId) -> bool {
        self.owns_attachment(client) || self.watched_source() == Some(client)
    }

    /// Hold admission through an owner's commit point. The closure must not reenter this registry.
    pub fn with_attachment<T>(&self, owner: ClientId, commit: impl FnOnce() -> T) -> Option<T> {
        let owners = self
            .attachments
            .read()
            .unwrap_or_else(|error| error.into_inner());
        if owners
            .as_ref()
            .is_some_and(|owners| owners.get(&owner.get()) != Some(&owner))
        {
            return None;
        }
        Some(commit())
    }

    pub fn current(&self) -> SessionName {
        self.name
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Rename the session. It keeps its incarnation.
    pub fn set(&self, name: SessionName) {
        // Replacing a name cannot leave partially updated session data after a panic.
        *self
            .name
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = name;
    }
}

#[cfg(test)]
#[path = "unit/envs_tests.rs"]
mod tests;
