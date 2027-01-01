use crate::{data::LayoutInfo, input::options::Options, pane_size::Size};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CliAssets {
    pub config_file_path: Option<PathBuf>,
    pub config_dir: Option<PathBuf>,
    pub should_ignore_config: bool,
    pub configuration_options: Option<Options>, // merged from everywhere: there are the source of truth
    /// Only the options given on the client's command line. A live update keeps them. `None`
    /// without any, and from older clients, which do not send them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_line_options: Option<Box<Options>>,
    pub layout: Option<LayoutInfo>,
    pub terminal_window_size: Size,
    pub data_dir: Option<PathBuf>,
    pub is_debug: bool,
    pub max_panes: Option<usize>,
    pub force_run_layout_commands: bool,
    pub cwd: Option<PathBuf>,
    /// Host terminal variables captured by the client runtime.
    pub host_terminal_env: BTreeMap<String, String>,
    /// Timezone captured on the client; absent for older clients.
    #[serde(default)]
    pub timezone: Option<String>,
    /// The client handles `ServerToClientMsg::SessionRequest`. False for clients that predate
    /// it, which share the same client/server contract version.
    #[serde(default)]
    pub supports_session_requests: bool,
    /// The client understands remote creation and bookmark requests in the session palette.
    #[serde(default)]
    pub supports_session_management: bool,
    /// The native client accepts the guarded bookmark manager requests.
    #[serde(default)]
    pub supports_bookmark_manager: bool,
    /// The client can confirm and list sessions on one named SSH host.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_remote_session_listing: bool,
    /// The acting client reserves bookmark 1 for a local session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_reserved_local_bookmark: bool,
    /// The client handles `ServerToClientMsg::OpenUrl`. An older native window would end its
    /// attachment on that message.
    #[serde(default)]
    pub supports_open_url: bool,
    /// The client handles `ServerToClientMsg::SetPixelMotion`. Older clients leave it false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_pixel_motion: bool,
    /// Client update requests are sent only after this independent capability is advertised.
    #[serde(default)]
    pub supports_in_place_update: bool,
    /// Source artifact transfers and running-image identity are supported by this client.
    #[serde(default)]
    pub supports_source_update: bool,
    /// Native graphical replacement uses an independent negotiated revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_update: Option<u32>,
    /// A pending graphical successor claims an attempt issued by the destination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_resume: Option<crate::update_client::NativeClaim>,
    /// An ordinary opening that promotes an acknowledged provisional attachment.
    /// Never combined with `native_update` or `native_resume`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_promotion: Option<crate::update_client::NativePromotion>,
    /// A local graphical CLI window that participates in in-place update through the native
    /// two-phase restart, at this revision
    /// ([`crate::update_client::NATIVE_PARTICIPANT_REVISION`]). Never combined with
    /// `native_update` or `native_resume`, so an ordinary participant opening is never mistaken
    /// for an unadmitted native resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_participant: Option<u32>,
    /// The native participant is attached through an SSH forward its own process owns (#260),
    /// so its restart record carries the forward's host. Set only together with
    /// `native_participant`: on a remote window's participant openings and on its promoted
    /// successor's promotion opening, never on a provisional `native_update` or `native_resume`
    /// opening. Older clients leave it false.
    #[serde(default)]
    pub native_remote: bool,
    /// Whether this opening reaches the session over SSH: `Some(true)` over SSH, including a
    /// QUIC tunnel that SSH started, `Some(false)` over a local socket on the session's own
    /// machine. `None` is unknown: older clients do not send it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub over_ssh: Option<bool>,
    /// For an opening over SSH, whether its stream goes through a QUIC tunnel (`Some(true)`) or
    /// through SSH itself, also as the fallback of a tunnel (`Some(false)`). `None` is unknown or
    /// a local opening: older clients do not send it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub over_quic: Option<bool>,
    /// The native client resolved its layout identity with checked reads.
    #[serde(default)]
    pub checked_native_layout: bool,
    /// This graphical client detaches itself after its destination has rendered.
    #[serde(default)]
    pub retains_source_on_switch: bool,
    /// Headless captures and staged destinations cannot receive implicit CLI switches.
    #[serde(default)]
    pub defer_cli_switch: bool,
    /// The client only creates the session and exits without attaching to it, so its plugins
    /// must outlive its connection. Older clients leave it false.
    #[serde(default)]
    pub creates_detached: bool,
    /// Private replacement server bootstrap; ordinary clients must leave this absent.
    #[serde(default)]
    pub update_target: Option<String>,
    #[serde(default)]
    pub update_source_session: Option<crate::internal_ids::SessionName>,
    /// Restores server-side client configuration before the first replacement render.
    #[serde(default)]
    pub update_resume: Option<(String, crate::data::ClientId)>,
    /// Effective configuration for a private replacement without changing the user's file path.
    #[serde(default)]
    pub update_configuration: Option<String>,
    /// Serialized effective layout for private replacement bootstrap, including tab templates.
    #[serde(default)]
    pub update_layout: Option<String>,
    /// File-sourced themes for `update_configuration`, which omits them; see
    /// `yinz_config::cli_assets::file_themes_to_string`. Older sources leave this absent.
    #[serde(default)]
    pub update_themes: Option<String>,
    /// The session that `update_target` continues. A server writes its own here at startup, and
    /// ignores the value of any other client. Older sources leave this absent.
    #[serde(default)]
    pub update_incarnation: Option<crate::data::SessionIncarnation>,
}
