//! The plugin pane render report through the real tiled, floating and overlay renders.
//!
//! Lives beside the layout applier tests to share their fake OS API.
use super::*;
use crate::pane::Pane;
use crate::panes::terminal_pane::PANE_CONTENTS_READS;
use crate::panes::PaneEnvironment;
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
        None,
        None,
        None,
        &PaneEnvironment {
            arrow_fonts: true,
            styled_underlines: true,
            osc8_hyperlinks: true,
            ..PaneEnvironment::default()
        },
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
    clients: TabClientSet,
    tiled: TiledPanes,
    floating: FloatingPanes,
    overlays: OverlayPanes,
}

impl Managers {
    /// Two tiled panes, one hidden behind the other's fullscreen, one floating pane and one
    /// overlay, all seen by two clients.
    fn new() -> Self {
        let size = Size { cols: 80, rows: 20 };
        let display_area = Rc::new(Cell::new(size));
        let viewport = Rc::new(Cell::new(Viewport {
            x: 0,
            y: 0,
            rows: size.rows,
            cols: size.cols,
        }));
        let mut clients = TabClientSet::new(None);
        for client in CLIENTS {
            clients.insert(client);
        }
        let mut in_app = AttachedClients::default();
        for client in CLIENTS {
            in_app.insert(client);
        }
        let in_app = Rc::new(RefCell::new(in_app));
        let cell_size = Rc::new(RefCell::new(None));
        let covers_ui = Rc::new(Cell::new(false));
        let senders = ThreadSenders::sink();
        let terminal_io: Arc<dyn TerminalIo> = Arc::new(FakeInputOutput {});

        let context = PaneManagerContext {
            display_area,
            viewport,
            connected_clients: clients.view(),
            connected_clients_in_app: in_app,
            character_cell_size: cell_size,
            default_mode_info: ModeInfo::default(),
            style: Style::default(),
            session_is_mirrored: true,
            senders,
            dimmed_clients: HashSet::new(),
        };
        let mut tiled = TiledPanes::new(
            context.clone(),
            Rc::new(Cell::new(false)),
            covers_ui.clone(),
            PaneFrameStyle::Full,
            terminal_io.clone(),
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
            context.clone(),
            covers_ui,
            PaneFrameStyle::Full,
            terminal_io.clone(),
        );
        let (floater, floater_pane) = terminal(3, geom(10, 30));
        floating.add_pane(floater, floater_pane);

        // The overlays have their own cell-size cell and are not mirrored.
        let mut overlays = OverlayPanes::new(
            PaneManagerContext {
                character_cell_size: Rc::new(RefCell::new(None)),
                session_is_mirrored: false,
                ..context
            },
            terminal_io,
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
        let hover = crate::ui::pane_contents_and_ui::PaneHover {
            panes: &HashMap::new(),
            effects: yinz_types::input::options::Options::default().resolved_mouse_hover_effects(),
        };
        let (help, worktree) = (HashMap::new(), HashMap::new());
        self.tiled
            .render(
                output,
                true,
                hover,
                HashMap::new(),
                None,
                &help,
                false,
                &worktree,
                &HashMap::new(),
            )
            .unwrap();
        self.floating
            .render(
                output,
                hover,
                HashMap::new(),
                None,
                &help,
                false,
                &worktree,
                &HashMap::new(),
                &HashMap::new(),
            )
            .unwrap();
        self.overlays
            .render(
                output,
                hover,
                HashMap::new(),
                None,
                &help,
                false,
                0,
                &worktree,
                &HashMap::new(),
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
    for client in CLIENTS {
        managers.clients.remove(&client);
    }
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
