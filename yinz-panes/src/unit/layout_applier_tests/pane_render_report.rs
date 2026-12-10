//! The plugin pane render report through the real tiled, floating and overlay renders.
//!
//! Lives beside the layout applier tests to share their fake OS API.
use super::*;
use crate::pane::Pane;
use crate::panes::terminal_pane::PANE_CONTENTS_READS;
use crate::panes::{OverlayCarry, OverlayPanes, TerminalPane};
use yinz_terminal::output::Output;
use yinz_types::data::OverlayKind;
use yinz_types::geometry::FloatingPaneCoordinates;
use yinz_types::pane_size::{Dimension, PaneGeom};

const CLIENTS: [ClientId; 2] = [ClientId::new(1), ClientId::new(2)];

fn terminal(id: u32, geom: PaneGeom) -> (PaneId, Box<dyn Pane>) {
    let pane = TerminalPane::new(
        TerminalId::new(id),
        geom,
        Style::default(),
        0,
        String::new(),
        Rc::new(RefCell::new(LinkHandler::new())),
        Rc::new(RefCell::new(None)),
        Rc::new(RefCell::new(SixelImageStore::default())),
        Rc::new(RefCell::new(KittyImageStore::default())),
        Rc::new(RefCell::new(Palette::default())),
        Rc::new(RefCell::new(HashMap::new())),
        None,
        None,
        false,
        true,
        true,
        true,
        false,
        None,
    );
    (PaneId::Terminal(TerminalId::new(id)), Box::new(pane))
}

fn geom(x: usize, cols: usize) -> PaneGeom {
    PaneGeom {
        x,
        y: 0,
        cols: Dimension::fixed(cols),
        rows: Dimension::fixed(20),
        ..Default::default()
    }
}

struct Managers {
    clients: Rc<RefCell<HashSet<ClientId>>>,
    tiled: TiledPanes,
    floating: FloatingPanes,
    overlays: OverlayPanes,
}

impl Managers {
    /// Two tiled panes, one hidden behind the other's fullscreen, one floating pane and one
    /// overlay, all seen by two clients.
    fn new() -> Self {
        let size = Size { cols: 80, rows: 20 };
        let display_area = Rc::new(RefCell::new(size));
        let viewport = Rc::new(RefCell::new(Viewport {
            x: 0,
            y: 0,
            rows: size.rows,
            cols: size.cols,
        }));
        let clients = Rc::new(RefCell::new(HashSet::from(CLIENTS)));
        let mut in_app = AttachedClients::default();
        for client in CLIENTS {
            in_app.insert(client);
        }
        let in_app = Rc::new(RefCell::new(in_app));
        let mode_info = Rc::new(RefCell::new(HashMap::new()));
        let cell_size = Rc::new(RefCell::new(None));
        let covers_ui = Rc::new(RefCell::new(false));
        let senders = ThreadSenders::default().silently_fail_on_send();
        let os_api: Box<dyn ServerOsApi> = Box::new(FakeInputOutput {});

        let mut tiled = TiledPanes::new(
            display_area.clone(),
            viewport.clone(),
            clients.clone(),
            in_app.clone(),
            mode_info.clone(),
            cell_size.clone(),
            Rc::new(RefCell::new(false)),
            Rc::new(RefCell::new(HashMap::new())),
            covers_ui.clone(),
            true,
            PaneFrameStyle::Full,
            ModeInfo::default(),
            Style::default(),
            os_api.box_clone(),
            senders.clone(),
        );
        let (left, left_pane) = terminal(1, geom(0, 40));
        let (right, right_pane) = terminal(2, geom(40, 40));
        tiled.add_pane_with_existing_geom(left, left_pane);
        tiled.add_pane_with_existing_geom(right, right_pane);
        tiled.toggle_pane_fullscreen(left);
        assert!(
            tiled.panes_to_hide_contains(right),
            "TEST: fullscreen hides"
        );

        let mut floating = FloatingPanes::new(
            display_area.clone(),
            viewport.clone(),
            clients.clone(),
            in_app.clone(),
            mode_info,
            cell_size,
            covers_ui,
            PaneFrameStyle::Full,
            true,
            ModeInfo::default(),
            Style::default(),
            os_api.box_clone(),
            senders.clone(),
        );
        let (floater, floater_pane) = terminal(3, geom(10, 30));
        floating.add_pane(floater, floater_pane);

        let mut overlays = OverlayPanes::new(
            display_area,
            viewport,
            clients.clone(),
            in_app,
            Rc::new(RefCell::new(HashMap::new())),
            Rc::new(RefCell::new(None)),
            false,
            ModeInfo::default(),
            Style::default(),
            os_api,
            senders,
        );
        let (overlay, overlay_pane) = terminal(4, PaneGeom::default());
        overlays.add_pane(
            overlay,
            overlay_pane,
            OverlayKind::Dismissible,
            FloatingPaneCoordinates::new(
                None,
                None,
                Some("50%".to_owned()),
                Some("50%".to_owned()),
                None,
                None,
            )
            .unwrap(),
            OverlayCarry::default(),
        );

        Self {
            clients,
            tiled,
            floating,
            overlays,
        }
    }

    /// Render every manager into one frame and return how many pane contents were read.
    fn render(&mut self, output: &mut Output) -> usize {
        PANE_CONTENTS_READS.set(0);
        let (hover, help, worktree) = (HashMap::new(), HashMap::new(), HashMap::new());
        self.tiled
            .render(
                output,
                true,
                &hover,
                HashMap::new(),
                None,
                &help,
                false,
                &worktree,
            )
            .unwrap();
        self.floating
            .render(
                output,
                &hover,
                HashMap::new(),
                None,
                &help,
                false,
                &worktree,
                &HashMap::new(),
            )
            .unwrap();
        self.overlays
            .render(
                output,
                &hover,
                HashMap::new(),
                None,
                &help,
                false,
                0,
                &worktree,
            )
            .unwrap();
        PANE_CONTENTS_READS.get()
    }
}

fn output_for_clients() -> Output {
    let mut output = Output::default();
    output.add_clients(
        &HashSet::from(CLIENTS),
        Rc::new(RefCell::new(LinkHandler::new())),
        None,
    );
    output
}

#[test]
fn pane_render_report_reads_no_pane_contents_unless_collected() {
    let mut managers = Managers::new();

    let mut output = output_for_clients();
    assert_eq!(
        managers.render(&mut output),
        0,
        "no tiled, floating or overlay pane is read while nothing collects the report"
    );
    assert!(output
        .drain_pane_render_report()
        .all_pane_contents
        .is_empty());

    let mut output = output_for_clients();
    output.set_collect_pane_render_report(true);
    assert_eq!(
        managers.render(&mut output),
        4,
        "each pane is read once, however many clients see it"
    );
    let report = output.drain_pane_render_report();
    let expected: HashSet<PaneId> = (1..=4)
        .map(|id| PaneId::Terminal(TerminalId::new(id)))
        .collect();
    for client in CLIENTS {
        let reported: HashSet<PaneId> = report.all_pane_contents[&client].keys().copied().collect();
        assert_eq!(
            reported, expected,
            "the pane hidden by fullscreen stays in the report"
        );
    }
}

#[test]
fn pane_render_report_reads_no_pane_contents_on_a_tab_without_clients() {
    let mut managers = Managers::new();
    managers.clients.borrow_mut().clear();
    let mut output = output_for_clients();
    output.set_collect_pane_render_report(true);
    assert_eq!(
        managers.render(&mut output),
        0,
        "panes nobody sees are not read even while a plugin collects the report"
    );
    assert!(output
        .drain_pane_render_report()
        .all_pane_contents
        .is_empty());
}
