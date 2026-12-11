//! The environment `TiledPanes`, `FloatingPanes` and `OverlayPanes` share.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use yinz_types::data::ModeInfo;
use yinz_types::multiplayer::AttachedClients;
use yinz_types::pane_size::{Size, SizeInPixels, Viewport};
use yinz_types::style::Style;

use crate::panes::TabClientsView;
use crate::{thread_bus::ThreadSenders, ClientId};

/// What every pane manager in a tab needs to know about the tab around it.
///
/// The `Rc` handles are shared by identity with the `Tab` and with the other managers: cloning
/// a context clones the `Rc`s, never their contents, so a resize or a client joining is seen by
/// every manager at once. Each handle's doc names who writes it. `default_mode_info`, `style`,
/// `session_is_mirrored` and `dimmed_clients` are owned values: each manager keeps and updates
/// its own copy, as it did before they were gathered here. Per-client modes are not here: the
/// tab owns them and passes them to each manager's `render`, the only place they are read.
#[derive(Clone)]
pub struct PaneManagerContext {
    /// Written by `TiledPanes::resize` and `LayoutApplier::offset_viewport`, read everywhere a
    /// pane is laid out or drawn. `viewport` has the same writers and readers.
    pub display_area: Rc<Cell<Size>>,
    pub viewport: Rc<Cell<Viewport>>,
    /// The tab's connected clients, read-only here; see [`TabClientsView`].
    pub connected_clients: TabClientsView,
    pub connected_clients_in_app: Rc<RefCell<AttachedClients>>,
    pub character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
    pub default_mode_info: ModeInfo,
    pub style: Style,
    pub session_is_mirrored: bool,
    pub senders: ThreadSenders,
    /// Clients whose view of these panes is dimmed. Starts empty.
    pub dimmed_clients: HashSet<ClientId>,
}
