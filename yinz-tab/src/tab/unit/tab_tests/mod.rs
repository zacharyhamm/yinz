use super::test_tab::{test_tab_senders, TestTab, TEST_TAB_CLIENT};
use super::{AcceptedPane, ExtractedPanePlacement, Tab};
use crate::pty_writer::PtyWriteInstruction;
use crate::{panes::NewPaneFocus, panes::PaneId, thread_bus::ThreadSenders, ClientId};
use std::path::PathBuf;
use yinz_bus::os_input_output::{
    ClientTransport, RemotePanes, ServerEnvironment, SupervisorThemeHooks, TerminalIo,
    TerminalProcesses, TerminalSupervision,
};
use yinz_runtime::channels::{unbounded, Receiver, SenderWithContext};
use yinz_runtime::errors::prelude::*;
use yinz_types::geometry::{Direction, Resize, ResizeStrategy};
use yinz_types::geometry::{SplitDirection, SplitSize};
use yinz_types::input::layout::TiledPaneLayout;
use yinz_types::internal_ids::ProcessId;
use yinz_types::internal_ids::TerminalId;
use {yinz_types::data::NewPanePlacement, yinz_types::data::OverlayPlacement};

use crate::os_input_output::AsyncReader;
use interprocess::local_socket::Stream as LocalSocketStream;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use yinz_ipc::ipc::IpcReceiverWithContext;
use yinz_types::input::options::PaneFrameStyle;
use yinz_types::pane_size::{PaneGeom, Size, SizeInPixels, Viewport};
use yinz_types::style::Palette;
use {
    yinz_ipc::ipc::ClientToServerMsg, yinz_ipc::ipc::ServerToClientMsg, yinz_types::data::ModeInfo,
    yinz_types::input::command::RunCommand, yinz_types::input::command::TerminalAction,
};

#[derive(Clone, Default)]
struct FakeInputOutput {
    supervisor_queries: Option<std::sync::Arc<std::sync::Mutex<Vec<TerminalId>>>>,
}

impl SupervisorThemeHooks for FakeInputOutput {}

impl TerminalIo for FakeInputOutput {
    fn set_terminal_size_using_terminal_id(
        &self,
        _id: TerminalId,
        _cols: u16,
        _rows: u16,
        _width_in_pixels: Option<u16>,
        _height_in_pixels: Option<u16>,
    ) -> Result<()> {
        // noop
        Ok(())
    }
    fn write_to_tty_stdin(&self, _id: TerminalId, _buf: &[u8]) -> Result<usize> {
        panic!("unexpected call to write_to_tty_stdin in test")
    }
    fn tcdrain(&self, _id: TerminalId) -> Result<()> {
        panic!("unexpected call to tcdrain in test")
    }
}

impl TerminalProcesses for FakeInputOutput {
    fn spawn_terminal(
        &self,
        _file_to_open: TerminalAction,
        _quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
        _default_editor: Option<PathBuf>,
    ) -> Result<(TerminalId, Box<dyn AsyncReader>, Option<ProcessId>)> {
        panic!("unexpected call to spawn_terminal in test")
    }
    fn kill(&self, _pid: ProcessId) -> Result<()> {
        panic!("unexpected call to kill in test")
    }
    fn force_kill(&self, _pid: ProcessId) -> Result<()> {
        panic!("unexpected call to force_kill in test")
    }
    fn re_run_command_in_terminal(
        &self,
        _terminal_id: TerminalId,
        _run_command: RunCommand,
        _quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<(Box<dyn AsyncReader>, Option<ProcessId>)> {
        panic!("unexpected call to re_run_command_in_terminal in test")
    }
    fn clear_terminal_id(&self, _terminal_id: TerminalId) -> Result<()> {
        panic!("unexpected call to clear_terminal_id in test")
    }
    fn send_sigint(&self, _pid: ProcessId) -> Result<()> {
        panic!("unexpected call to send_sigint in test")
    }
    fn send_sigcont(&self, _pid: ProcessId) -> Result<()> {
        panic!("unexpected call to send_sigcont in test")
    }
}

impl TerminalSupervision for FakeInputOutput {
    fn question_supervisor(&self, id: TerminalId) -> Option<String> {
        self.supervisor_queries.as_ref()?.lock().unwrap().push(id);
        match id.get() {
            1 => Some("111111111111".into()),
            2 => Some("222222222222".into()),
            3 => Some("invalid".into()),
            _ => None,
        }
    }
}

impl RemotePanes for FakeInputOutput {}

impl ClientTransport for FakeInputOutput {
    fn send_to_client(&self, _client_id: ClientId, _msg: ServerToClientMsg) -> Result<()> {
        panic!("unexpected call to send_to_client in test")
    }
    fn new_client(
        &mut self,
        _client_id: ClientId,
        _stream: LocalSocketStream,
    ) -> Result<IpcReceiverWithContext<ClientToServerMsg>> {
        panic!("unexpected call to new_client in test")
    }
    fn remove_client(&mut self, _client_id: ClientId) -> Result<()> {
        panic!("unexpected call to remove_client in test")
    }
}

impl ServerEnvironment for FakeInputOutput {
    fn load_palette(&self) -> Palette {
        panic!("unexpected call to load_palette in test")
    }
    fn get_cwd(&self, _pid: ProcessId) -> Option<PathBuf> {
        panic!("unexpected call to get_cwd in test")
    }
    fn write_to_file(&mut self, _buf: String, _name: Option<String>) -> Result<()> {
        panic!("unexpected call to write_to_file in test")
    }
}

#[track_caller]
fn split_horizontally(tab: &mut Tab, pane_id: PaneId) {
    tab.horizontal_split(pane_id, None, None, TEST_TAB_CLIENT, None, None)
        .unwrap();
}

#[track_caller]
fn split_vertically(tab: &mut Tab, pane_id: PaneId) {
    tab.vertical_split(pane_id, None, None, TEST_TAB_CLIENT, None, None)
        .unwrap();
}

#[track_caller]
fn assert_tiled_bounds(
    tab: &Tab,
    pane_id: PaneId,
    (x, y): (usize, usize),
    (cols, rows): (usize, usize),
) {
    let pane = tab
        .tiled_panes
        .get_pane(pane_id)
        .unwrap_or_else(|| panic!("missing pane {pane_id:?}"));
    assert_eq!(
        Viewport::from(pane.position_and_size()),
        Viewport { x, y, cols, rows },
        "{pane_id:?}"
    );
}

fn tab_resize_increase(tab: &mut Tab, id: ClientId) {
    tab.resize(id, ResizeStrategy::new(Resize::Increase, None))
        .unwrap();
}

fn tab_resize_left(tab: &mut Tab, id: ClientId) {
    tab.resize(
        id,
        ResizeStrategy::new(Resize::Increase, Some(Direction::Left)),
    )
    .unwrap();
}

fn tab_resize_down(tab: &mut Tab, id: ClientId) {
    tab.resize(
        id,
        ResizeStrategy::new(Resize::Increase, Some(Direction::Down)),
    )
    .unwrap();
}

fn tab_resize_up(tab: &mut Tab, id: ClientId) {
    tab.resize(
        id,
        ResizeStrategy::new(Resize::Increase, Some(Direction::Up)),
    )
    .unwrap();
}

fn tab_resize_right(tab: &mut Tab, id: ClientId) {
    tab.resize(
        id,
        ResizeStrategy::new(Resize::Increase, Some(Direction::Right)),
    )
    .unwrap();
}

fn create_new_tab(size: Size, stacked_resize: bool) -> Tab {
    create_new_tab_with_senders(
        size,
        stacked_resize,
        ThreadSenders {
            context: Some(crate::test_context()),
            ..Default::default()
        }
        .or_sink(),
    )
}

/// `create_new_tab` with the given senders, which every pane container clones at construction.
fn create_new_tab_with_senders(size: Size, stacked_resize: bool, senders: ThreadSenders) -> Tab {
    let client_id = TEST_TAB_CLIENT;
    let mut test_tab = TestTab::new(
        size,
        ModeInfo::default(),
        Box::<FakeInputOutput>::default(),
        senders,
    );
    test_tab.shared.stacked_resize = Rc::new(Cell::new(stacked_resize));
    let mut tab = test_tab.build();
    tab.apply_layout(
        TiledPaneLayout::default(),
        vec![],
        vec![(crate::TerminalId::new(1), None)],
        vec![],
        HashMap::new(),
        client_id,
        None,
    )
    .unwrap();
    tab
}

fn create_new_tab_with_layout(size: Size, layout: TiledPaneLayout) -> Tab {
    let client_id = TEST_TAB_CLIENT;
    let mut tab = TestTab::new(
        size,
        ModeInfo::default(),
        Box::<FakeInputOutput>::default(),
        test_tab_senders(),
    )
    .build();
    let mut new_terminal_ids = vec![];
    for i in 0..layout.extract_run_instructions().len() {
        new_terminal_ids.push((TerminalId::new(i as u32), None));
    }
    tab.apply_layout(
        layout,
        vec![],
        new_terminal_ids,
        vec![],
        HashMap::new(),
        client_id,
        None,
    )
    .unwrap();
    tab
}

fn create_new_tab_with_cell_size(
    size: Size,
    character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
) -> Tab {
    let client_id = TEST_TAB_CLIENT;
    let mut test_tab = TestTab::new(
        size,
        ModeInfo::default(),
        Box::<FakeInputOutput>::default(),
        test_tab_senders(),
    );
    test_tab.shared.character_cell_size = character_cell_size;
    let mut tab = test_tab.build();
    tab.apply_layout(
        TiledPaneLayout::default(),
        vec![],
        vec![(crate::TerminalId::new(1), None)],
        vec![],
        HashMap::new(),
        client_id,
        None,
    )
    .unwrap();
    tab
}

fn create_tab_with_two_floating_panes() -> Tab {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = false;
    let mut tab = create_new_tab(size, stacked_resize);
    tab.new_floating_pane(
        PaneId::Terminal(crate::TerminalId::new(2)),
        None,
        None,
        false,
        true,
        None,
        None,
    )
    .unwrap();
    tab.new_floating_pane(
        PaneId::Terminal(crate::TerminalId::new(3)),
        None,
        None,
        false,
        true,
        None,
        None,
    )
    .unwrap();
    tab
}

fn floating_pane_geom(tab: &Tab, pane_id: PaneId) -> PaneGeom {
    tab.floating_panes
        .get(&pane_id)
        .expect("floating pane exists")
        .current_geom()
}

/// Fail a whole-tab resize at its `StartCachingResizes` send, then retry it once the send works.
/// `check` runs after both attempts: a failure must leave the tab as a success would.
fn resize_whole_tab_failing_once(tab: &mut Tab, new_size: Size, check: impl Fn(&Tab)) {
    let senders = tab.senders.clone();
    tab.senders.to_pty_writer = None;
    assert!(tab.resize_whole_tab(new_size).is_err());
    tab.senders = senders;
    check(tab);
    tab.resize_whole_tab(new_size).unwrap();
    check(tab);
}

fn create_tab_with_four_panes() -> Tab {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let stacked_resize = false;
    let mut tab = create_new_tab(size, stacked_resize);
    for i in 2..5 {
        let new_pane_id = PaneId::Terminal(crate::TerminalId::new(i));
        tab.new_pane(
            new_pane_id,
            None,
            None,
            false,
            true,
            NewPanePlacement::default(),
            Some(crate::ClientId::new(1)),
            None,
        )
        .unwrap();
    }
    tab
}

fn tiled_pane_geoms(tab: &Tab) -> Vec<(PaneId, PaneGeom)> {
    tab.tiled_panes
        .get_panes()
        .map(|(pane_id, pane)| (*pane_id, pane.position_and_size()))
        .collect()
}

fn open_pane_five(tab: &mut Tab) {
    tab.new_pane(
        PaneId::Terminal(crate::TerminalId::new(5)),
        None,
        None,
        false,
        true,
        NewPanePlacement::default(),
        Some(crate::ClientId::new(1)),
        None,
    )
    .unwrap();
}

fn assert_panes_tile_the_whole_display(tab: &Tab, display: Size) {
    let geoms = tiled_pane_geoms(tab);
    let mut total_pane_area = 0;
    for (pane_id, geom) in &geoms {
        let right_edge = geom.x + geom.cols.as_usize();
        let bottom_edge = geom.y + geom.rows.as_usize();
        assert!(
            right_edge <= display.cols && bottom_edge <= display.rows,
            "{pane_id:?} fits inside the display: {geom:?}"
        );
        total_pane_area += geom.rows.as_usize() * geom.cols.as_usize();
    }
    for (pane_id, geom) in &geoms {
        for (other_pane_id, other_geom) in &geoms {
            if pane_id == other_pane_id {
                continue;
            }
            let overlap_horizontally = geom.x < other_geom.x + other_geom.cols.as_usize()
                && other_geom.x < geom.x + geom.cols.as_usize();
            let overlap_vertically = geom.y < other_geom.y + other_geom.rows.as_usize()
                && other_geom.y < geom.y + geom.rows.as_usize();
            assert!(
                !(overlap_horizontally && overlap_vertically),
                "{pane_id:?} and {other_pane_id:?} do not overlap"
            );
        }
    }
    assert_eq!(
        total_pane_area,
        display.rows * display.cols,
        "Panes cover the whole display with no gaps"
    );
}

fn install_pty_writer_capture(
    tab: &mut Tab,
) -> Receiver<(PtyWriteInstruction, yinz_types::diagnostics::ErrorContext)> {
    let (tx, rx) = unbounded();
    tab.senders
        .replace_to_pty_writer(SenderWithContext::new(tx));
    rx
}

fn drain_pty_writer(
    rx: &Receiver<(PtyWriteInstruction, yinz_types::diagnostics::ErrorContext)>,
) -> Vec<PtyWriteInstruction> {
    let mut out = Vec::new();
    while let Ok((msg, _ctx)) = rx.try_recv() {
        out.push(msg);
    }
    out
}

mod clients;
mod closing;
mod closing_fixed_panes;
mod closing_replaced_panes;
mod floating_fullscreen;
mod focus_guards;
mod focus_movement;
mod fullscreen;
mod fullscreen_interaction;
mod layout_rejection;
mod migration;
mod native_geometry;
mod pane_id_api;
mod paste;
mod placing_beside_fixed_panes;
mod renaming;
mod resize_down;
mod resize_left;
mod resize_right;
mod resize_up;
mod scroll_forwarding;
mod splitting;
mod stack_hardening;
mod stack_resize;
mod tab_groups;
mod text_selection;
mod viewport_clamp;

mod agent_double_escape;
