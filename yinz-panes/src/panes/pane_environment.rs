//! What a new pane receives from the tab it is created in.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use yinz_types::pane_size::SizeInPixels;
use yinz_types::style::Palette;

use super::{KittyImageStore, LinkHandler, SixelImageStore};

/// The shared handles and render flags every new terminal or plugin pane is built with.
///
/// The `Rc<RefCell<..>>` handles are shared by identity: cloning an environment clones the
/// `Rc`s, so every pane built from it sees the same link handler, image stores and colors. A
/// caller that wants a pane isolated from those, such as a geometry dry run, overrides the
/// fields it needs with a struct update. `Default` gives fresh handles and every flag off,
/// which is what tests, benches and the integration harness build panes with.
#[derive(Clone, Default)]
pub struct PaneEnvironment {
    pub link_handler: Rc<RefCell<LinkHandler>>,
    pub character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
    pub sixel_image_store: Rc<RefCell<SixelImageStore>>,
    pub kitty_image_store: Rc<RefCell<KittyImageStore>>,
    pub terminal_emulator_colors: Rc<RefCell<Palette>>,
    pub terminal_emulator_color_codes: Rc<RefCell<HashMap<usize, String>>>,
    pub debug: bool,
    pub arrow_fonts: bool,
    pub styled_underlines: bool,
    /// Terminal panes only; plugin panes ignore it.
    pub osc8_hyperlinks: bool,
    /// Terminal panes only; plugin panes ignore it.
    pub explicitly_disable_kitty_keyboard_protocol: bool,
}
