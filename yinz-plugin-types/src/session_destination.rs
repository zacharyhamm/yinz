//! Client-relative session destinations. Session names alone are not machine identities.
use serde::{Deserialize, Serialize};

/// The server's reply to a session request for a client that did not advertise
/// `CliAssets::supports_session_requests`. Such a client would discard the request unread.
///
/// A client may also answer it to a request to prepare a saved session. The palette then has the
/// server switch, but that of a server up to v0.1.2 does so only for a session chosen from the list
/// of saved ones, so the clients of this build restore the session themselves. The text crosses the
/// connection between builds, which compare it, so it must not change.
pub const UNSUPPORTED_CLIENT: &str = "This Yinz client cannot switch sessions across machines. \
     Reattach with a current Yinz build to use the session switcher";

/// The status of a nameless [`Entry`] whose machine has not answered yet.
pub const LOADING: &str = "loading…";

/// The status of a nameless [`Entry`] whose machine answered that it has no sessions. Any other
/// status, except [`LOADING`], is the reason why its sessions are not known.
pub const NO_SESSIONS: &str = "no live sessions";

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "SessionDestination"))]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Destination {
    CurrentServer,
    Local,
    Remote(String),
}

impl Destination {
    pub fn label(&self) -> &str {
        match self {
            Self::CurrentServer => "Current server",
            Self::Local => "Local",
            Self::Remote(host) => host,
        }
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "SessionEntry"))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub destination: Destination,
    pub name: Option<String>,
    pub status: String,
    pub current: bool,
    pub saved: bool,
}

/// A numbered shortcut in the acting window, keyed by machine and session name.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "SessionBookmark"))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    pub destination: Destination,
    pub name: String,
    pub slot: u8,
}

/// Bare success reply for `GetSessionInventory`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Inventory {
    pub current_machine: Destination,
    pub entries: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bookmarks: Vec<Bookmark>,
    /// The stock client sends false, and the host preserves the flag from successful clients.
    /// The host sets true in its current-server-only fallback for clients without session
    /// request support. In that case use `PluginCommand::SwitchSession` for
    /// sessions on this server. Older replies that omit the flag decode to false.
    #[serde(default)]
    pub current_server_only: bool,
    /// Set by the server from the acting client's attach capabilities.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_remote_session_listing: bool,
    /// The acting client reserves bookmark 1 for a local session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_reserved_local_bookmark: bool,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwitchTarget {
    pub destination: Destination,
    pub name: String,
    /// Only a current-server saved session may be resurrected.
    pub saved: bool,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SwitchRequest {
    Prepare {
        id: String,
        target: SwitchTarget,
    },
    /// List sessions on one named SSH host without preparing a switch.
    ListRemote {
        id: String,
        host: String,
    },
    /// Prepare a fresh session on a remembered SSH host. The host may choose the name.
    NewRemote {
        id: String,
        host: String,
        name: Option<String>,
    },
    /// Include shortcuts even when the corresponding session cannot be discovered.
    ListBookmarks,
    RemoveBookmark(Bookmark),
    /// The full list plus one availability entry per bookmark. Only the opening poll
    /// requests a fresh check. Later polls read the latest results without waiting.
    ManageBookmarks {
        refresh: bool,
    },
    /// Replace the contents of `bookmark.slot`. None means the slot was empty.
    AssignBookmark {
        bookmark: Bookmark,
        expected: Option<Bookmark>,
    },
    /// Move the exact source bookmark, swapping with the expected occupant of `slot`.
    MoveBookmark {
        bookmark: Bookmark,
        slot: u8,
        expected: Option<Bookmark>,
    },
    Status(String),
    Commit(String),
    Cancel(String),
}

impl SwitchRequest {
    pub fn requires_bookmark_manager(&self) -> bool {
        matches!(
            self,
            Self::ManageBookmarks { .. } | Self::AssignBookmark { .. } | Self::MoveBookmark { .. }
        )
    }

    pub fn requires_session_management(&self) -> bool {
        self.requires_bookmark_manager()
            || matches!(
                self,
                Self::NewRemote { .. } | Self::ListBookmarks | Self::RemoveBookmark(_)
            )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClientRequest {
    Inventory(String),
    Switch(SwitchRequest),
    CancelAll,
}

/// A successful `SwitchSessionDestination` reply preserves this tag. Stock clients use
/// `Pending`, `Ready` and `Complete` for switches. A forwarded `Inventory` keeps its tag.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClientReply {
    Inventory(Inventory),
    /// Echo the listing request even when the host has no sessions.
    RemoteSessions {
        id: String,
        host: String,
        entries: Vec<Entry>,
    },
    Pending,
    Ready,
    Complete,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub token: String,
    pub request: ClientRequest,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub token: String,
    pub result: Result<ClientReply, String>,
}
