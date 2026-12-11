//! The environment `TiledPanes`, `FloatingPanes` and `OverlayPanes` share.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use yinz_types::data::ModeInfo;
use yinz_types::multiplayer::AttachedClients;
use yinz_types::pane_size::{Size, SizeInPixels, Viewport};
use yinz_types::style::Style;

use crate::{thread_bus::ThreadSenders, ClientId};

/// What every pane manager in a tab needs to know about the tab around it.
///
/// The `Rc<RefCell<..>>` handles are shared by identity with the `Tab` and with the other
/// managers: cloning a context clones the `Rc`s, never their contents, so a resize, a mode
/// change or a client joining is seen by every manager at once. `default_mode_info`, `style`,
/// `session_is_mirrored` and `dimmed_clients` are owned values: each manager keeps and updates
/// its own copy, as it did before they were gathered here.
#[derive(Clone)]
pub struct PaneManagerContext {
    pub display_area: Rc<Cell<Size>>,
    pub viewport: Rc<Cell<Viewport>>,
    pub connected_clients: Rc<RefCell<HashSet<ClientId>>>,
    pub connected_clients_in_app: Rc<RefCell<AttachedClients>>,
    pub mode_info: Rc<RefCell<HashMap<ClientId, ModeInfo>>>,
    pub character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
    pub default_mode_info: ModeInfo,
    pub style: Style,
    pub session_is_mirrored: bool,
    pub senders: ThreadSenders,
    /// Clients whose view of these panes is dimmed. Starts empty.
    pub dimmed_clients: HashSet<ClientId>,
}
