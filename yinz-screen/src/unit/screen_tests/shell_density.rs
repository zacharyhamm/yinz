//! A shell sized by one viewer's compact cell. Every step goes through `process_instruction`, and
//! compares the grid, the size the PTY was last given and the emulator's own CSI 18t reply.
use super::*;
use crate::host_query::HostQuery;
use crate::screen::thread_main::{process_instruction, EventLoopState};
use yinz_types::internal_ids::TabId;
use yinz_types::render_negotiation::{self as caps, Offer, Request};
use yinz_types::structured_render::{decode, PaneMetrics, PaneTextSize, ScaledCells, TextScale};

const FIRST: ClientId = ClientId::new(1);
const SECOND: ClientId = ClientId::new(2);
const THIRD: ClientId = ClientId::new(3);
const SHELL: PaneId = PaneId::Terminal(TerminalId::new(1));
const NEIGHBOUR: PaneId = PaneId::Terminal(TerminalId::new(2));
const HOME: TabId = TabId::new(0);
const ELSEWHERE: TabId = TabId::new(1);
const SIZE: Size = Size { cols: 80, rows: 24 };
const SMALL: Size = Size { cols: 60, rows: 18 };
const NORMAL: (u16, u16) = (8, 20);
/// The compact cells the first and second viewers measure.
const SIXTEEN: (u16, u16) = (6, 16);
const TEN: (u16, u16) = (4, 10);

/// The normal cell at another text size, rounded down.
fn scaled_cell(scale: TextScale) -> (u16, u16) {
    let length = |normal| normal * scale.percent() / 100;
    (length(NORMAL.0), length(NORMAL.1))
}

type PtySize = (u16, u16, Option<u16>, Option<u16>);

struct Rig {
    screen: Screen,
    state: EventLoopState,
    frames: channels::Receiver<(ServerInstruction, ErrorContext)>,
    writes: channels::Receiver<(PtyWriteInstruction, ErrorContext)>,
    /// The last size each process was given.
    sizes: HashMap<PaneId, PtySize>,
    revision: u64,
}

impl Rig {
    /// Two shells side by side in the tab `FIRST` views, and one more tab.
    fn new() -> Self {
        let mut screen = create_non_mirrored_screen(SIZE);
        let frames = screen_wired_to_server(&mut screen);
        let (tx, writes) = channels::unbounded();
        screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(tx));
        new_tab(&mut screen, 9, ELSEWHERE);
        screen
            .new_tab(HOME, (vec![], vec![]), None, Some(FIRST))
            .unwrap();
        screen
            .apply_layout(
                TiledPaneLayout {
                    children_split_direction: SplitDirection::Vertical,
                    children: vec![TiledPaneLayout::default(), TiledPaneLayout::default()],
                    ..Default::default()
                },
                vec![],
                vec![(TerminalId::new(1), None), (TerminalId::new(2), None)],
                vec![],
                HashMap::new(),
                HOME,
                true,
                FIRST,
                None,
            )
            .unwrap();
        let mut rig = Self {
            screen,
            state: EventLoopState::default(),
            frames,
            writes,
            sizes: HashMap::new(),
            revision: 0,
        };
        rig.report_cell(FIRST);
        rig
    }

    /// Runs one instruction and returns the panes whose processes it resized. The pty writer
    /// applies only the last size of a cached batch, so one batch is one resize per pane.
    fn run(&mut self, instruction: ScreenInstruction) -> Vec<PaneId> {
        self.writes.try_iter().for_each(drop);
        assert!(
            process_instruction(&mut self.screen, &mut self.state, instruction)
                .unwrap()
                .is_continue()
        );
        let mut resized = HashMap::new();
        let mut batches = 0;
        let mut open = false;
        for (write, _) in self.writes.try_iter() {
            match write {
                PtyWriteInstruction::StartCachingResizes => {
                    open = true;
                    batches += 1;
                },
                PtyWriteInstruction::ApplyCachedResizes => open = false,
                PtyWriteInstruction::ResizePty(id, cols, rows, width, height) => {
                    assert!(open, "a resize outside the instruction's batch");
                    resized.insert(PaneId::Terminal(id), (cols, rows, width, height));
                },
                _ => {},
            }
        }
        assert!(!open && batches <= 1, "one batch per instruction");
        let changed = resized
            .iter()
            .filter(|(pane, size)| self.sizes.get(pane) != Some(size))
            .map(|(pane, _)| *pane)
            .collect();
        self.sizes.extend(resized);
        changed
    }

    fn report_cell(&mut self, client: ClientId) {
        self.run(ScreenInstruction::TerminalPixelDimensions(
            client,
            PixelDimensions {
                character_cell_size: Some(SizeInPixels {
                    width: NORMAL.0.into(),
                    height: NORMAL.1.into(),
                }),
                ..Default::default()
            },
        ));
    }

    fn attach(&mut self, client: ClientId, size: Size) {
        let home = self.screen.core.tabs[&HOME].position();
        self.run(ScreenInstruction::AddClient(
            client,
            size,
            Some(yinz_types::internal_ids::TabNumber::try_from(home).unwrap()),
            None,
            None,
        ));
        assert_eq!(self.screen.core.active_tab_ids[&client], HOME);
        self.report_cell(client);
    }

    fn negotiate(&mut self, client: ClientId) {
        let mut offer = Offer::reader(None);
        offer.features |= caps::PANE_GRIDS | caps::PANE_TEXT_SCALES;
        self.run(ScreenInstruction::NativeRenderRequest(
            client,
            Request::Offer(offer),
        ));
    }

    fn measure(&mut self, client: ClientId, compact: (u16, u16)) -> Vec<PaneId> {
        self.measure_cells(client, ScaledCells::compact(compact))
    }

    fn measure_cells(&mut self, client: ClientId, scaled: ScaledCells) -> Vec<PaneId> {
        self.screen.force_client_repaint(client);
        self.screen.render_to_clients().unwrap();
        let (seq, epoch) = self
            .frames
            .try_iter()
            .filter_map(|(message, _)| match message {
                ServerInstruction::RenderFrames(frames) => {
                    let frame = decode(frames.get(&client)?).unwrap();
                    Some((frame.header().seq, frame.pane_grids?.metrics.epoch))
                },
                _ => None,
            })
            .last()
            .expect("a frame with pane grids");
        self.screen.acknowledge_native_frame(client, seq).unwrap();
        self.revision += 1;
        self.run(ScreenInstruction::PaneMetrics(
            client,
            PaneMetrics {
                epoch,
                revision: self.revision,
                normal: NORMAL,
                scaled,
            },
        ))
    }

    /// Attaches a viewer that can negotiate compact panes and has measured its cells.
    fn viewer(&mut self, client: ClientId, compact: (u16, u16)) {
        if client != FIRST {
            self.attach(client, SIZE);
        }
        self.negotiate(client);
        self.measure(client, compact);
    }

    /// Attaches a viewer that measured its cells at every text size.
    fn scaled_viewer(&mut self, client: ClientId) {
        self.viewer(client, SIXTEEN);
        self.measure_cells(client, ScaledCells::measure(scaled_cell));
    }

    /// Focuses the shell and chooses its text size, as a window's shortcut does.
    fn compact(&mut self, client: ClientId, compact: bool) -> Vec<PaneId> {
        self.choose(
            client,
            match compact {
                true => PaneTextSize::Compact,
                false => PaneTextSize::Reset,
            },
        )
    }

    fn choose(&mut self, client: ClientId, choice: PaneTextSize) -> Vec<PaneId> {
        self.run(ScreenInstruction::FocusPaneWithId(
            SHELL, false, false, client, None,
        ));
        assert_eq!(self.screen.get_active_pane_id(&client), Some(SHELL));
        self.run(ScreenInstruction::PaneTextSize(client, choice))
    }

    fn go_to(&mut self, client: ClientId, tab: TabId) {
        self.run(ScreenInstruction::GoToTab {
            tab: TabTarget::Id(tab),
            client: Some(client),
            completion: None,
        });
        assert_eq!(self.screen.core.active_tab_ids[&client], tab);
    }

    fn visible(&mut self, pane: PaneId) -> (usize, usize) {
        let pane = self.pane(pane);
        (pane.get_content_columns(), pane.get_content_rows())
    }

    fn pane(&mut self, pane: PaneId) -> &mut dyn crate::tab::Pane {
        self.screen
            .tab_containing_pane_mut(pane)
            .unwrap()
            .get_pane_with_id_mut(pane)
            .unwrap()
            .as_mut()
    }

    fn outer(&mut self, pane: PaneId) -> PaneGeom {
        self.pane(pane).position_and_size()
    }

    /// The grid, the process and the emulator's reply all have the size `cell` gives the pane.
    #[track_caller]
    fn assert_sized(&mut self, pane: PaneId, cell: (u16, u16)) {
        let (cols, rows) = self.visible(pane);
        let expected = (
            cols * usize::from(NORMAL.0) / usize::from(cell.0),
            rows * usize::from(NORMAL.1) / usize::from(cell.1),
        );
        assert_eq!(self.pane(pane).logical_size(), expected);
        let (cols, rows) = (expected.0 as u16, expected.1 as u16);
        assert_eq!(
            self.sizes[&pane],
            (cols, rows, Some(cols * cell.0), Some(rows * cell.1))
        );
        let PaneId::Terminal(id) = pane else {
            unreachable!()
        };
        self.writes.try_iter().for_each(drop);
        self.screen
            .tab_containing_pane_mut(pane)
            .unwrap()
            .handle_pty_bytes(id, b"\x1b[18t".to_vec())
            .unwrap();
        assert_eq!(self.replies(), [format!("\x1b[8;{rows};{cols}t")]);
    }

    fn replies(&mut self) -> Vec<String> {
        self.writes
            .try_iter()
            .filter_map(|(write, _)| match write {
                PtyWriteInstruction::Write(bytes, ..) => Some(String::from_utf8(bytes).unwrap()),
                _ => None,
            })
            .collect()
    }
}

#[test]
fn a_compact_shell_leaves_every_frame_and_its_neighbour_alone() {
    let mut rig = Rig::new();
    rig.viewer(FIRST, SIXTEEN);
    rig.assert_sized(SHELL, NORMAL);
    let outer = (rig.outer(SHELL), rig.outer(NEIGHBOUR));
    let neighbour = rig.visible(NEIGHBOUR);

    assert_eq!(rig.compact(FIRST, true), [SHELL]);
    rig.assert_sized(SHELL, SIXTEEN);
    assert_eq!((rig.outer(SHELL), rig.outer(NEIGHBOUR)), outer);
    assert_eq!(rig.pane(NEIGHBOUR).logical_size(), neighbour);
    // Asking again changes nothing.
    assert_eq!(rig.compact(FIRST, true), []);

    assert_eq!(rig.compact(FIRST, false), [SHELL]);
    rig.assert_sized(SHELL, NORMAL);
    assert_eq!((rig.outer(SHELL), rig.outer(NEIGHBOUR)), outer);
    assert!(rig.screen.core.shell_density.is_empty());
}

#[test]
fn a_compact_shell_follows_its_rectangle_and_its_owners_measurements() {
    let mut rig = Rig::new();
    rig.viewer(FIRST, SIXTEEN);
    rig.compact(FIRST, true);
    let full = rig.visible(SHELL);
    rig.run(ScreenInstruction::RecomputeTabSize(FIRST, SMALL));
    assert_ne!(rig.visible(SHELL), full);
    rig.assert_sized(SHELL, SIXTEEN);
    rig.run(ScreenInstruction::RecomputeTabSize(FIRST, SIZE));
    assert_eq!(rig.visible(SHELL), full);
    rig.assert_sized(SHELL, SIXTEEN);

    // A smaller viewer shrinks the frame, not the cell.
    rig.attach(THIRD, SMALL);
    assert_ne!(rig.visible(SHELL), full);
    rig.assert_sized(SHELL, SIXTEEN);
    rig.run(ScreenInstruction::RemoveClient(THIRD));
    assert_eq!(rig.visible(SHELL), full);
    rig.assert_sized(SHELL, SIXTEEN);

    assert_eq!(rig.measure(FIRST, TEN), [SHELL]);
    rig.assert_sized(SHELL, TEN);
    // Equal cells mean there is no compact text to size for.
    rig.measure(FIRST, NORMAL);
    rig.assert_sized(SHELL, NORMAL);
    rig.measure(FIRST, SIXTEEN);
    rig.assert_sized(SHELL, SIXTEEN);
}

#[test]
fn an_owner_keeps_the_shell_until_it_leaves_and_then_the_earliest_request_takes_it() {
    let mut rig = Rig::new();
    rig.viewer(FIRST, SIXTEEN);
    rig.viewer(SECOND, TEN);
    rig.compact(FIRST, true);
    // Nothing another viewer does takes the size from its owner.
    assert_eq!(rig.compact(SECOND, true), []);
    assert_eq!(rig.compact(SECOND, true), []);
    rig.report_cell(SECOND);
    rig.measure(SECOND, (5, 12));
    rig.measure(SECOND, TEN);
    rig.run(ScreenInstruction::FocusPaneWithId(
        SHELL, false, false, SECOND, None,
    ));
    rig.assert_sized(SHELL, SIXTEEN);

    // Reset hands over in the same instruction, and the old owner has to ask again.
    assert_eq!(rig.compact(FIRST, false), [SHELL]);
    rig.assert_sized(SHELL, TEN);
    assert_eq!(rig.compact(FIRST, true), []);
    rig.assert_sized(SHELL, TEN);

    // Leaving the tab gives the size up, and coming back does not reclaim it.
    rig.go_to(SECOND, ELSEWHERE);
    rig.assert_sized(SHELL, SIXTEEN);
    rig.go_to(SECOND, HOME);
    rig.assert_sized(SHELL, SIXTEEN);

    // Withdrawing the negotiation ends eligibility, not the attachment.
    rig.run(ScreenInstruction::NativeRenderRequest(
        FIRST,
        Request::Withdraw,
    ));
    rig.assert_sized(SHELL, TEN);
    rig.run(ScreenInstruction::RemoveClient(SECOND));
    rig.assert_sized(SHELL, NORMAL);
}

#[test]
fn a_shell_keeps_its_size_while_nobody_is_attached() {
    let mut rig = Rig::new();
    rig.viewer(FIRST, SIXTEEN);
    rig.compact(FIRST, true);
    assert_eq!(rig.run(ScreenInstruction::RemoveClient(FIRST)), []);
    rig.assert_sized(SHELL, SIXTEEN);

    // A client id is reused. Its new holder has asked for nothing.
    rig.attach(FIRST, SIZE);
    rig.assert_sized(SHELL, NORMAL);
    rig.negotiate(FIRST);
    rig.measure(FIRST, SIXTEEN);
    rig.assert_sized(SHELL, NORMAL);
    rig.compact(FIRST, true);
    rig.assert_sized(SHELL, SIXTEEN);

    // Viewers who never asked do not keep it once the owner has gone.
    rig.attach(THIRD, SIZE);
    rig.assert_sized(SHELL, SIXTEEN);
    rig.run(ScreenInstruction::RemoveClient(FIRST));
    rig.assert_sized(SHELL, NORMAL);
}

/// As for the size of the tab: nobody sees the shell in a window that shows another session.
#[test]
fn a_window_that_shows_another_session_sizes_the_shell_only_while_nobody_else_views_it() {
    let mut rig = Rig::new();
    rig.viewer(FIRST, SIXTEEN);
    rig.compact(FIRST, true);
    let parked = |parked| ScreenInstruction::HostTerminalParked(FIRST, parked);
    assert_eq!(rig.run(parked(true)), []);
    assert_eq!(rig.run(parked(false)), []);
    rig.assert_sized(SHELL, SIXTEEN);

    rig.attach(SECOND, SIZE);
    assert_eq!(rig.run(parked(true)), [SHELL]);
    rig.assert_sized(SHELL, NORMAL);
    assert_eq!(rig.run(parked(false)), [SHELL]);
    rig.assert_sized(SHELL, SIXTEEN);
}

#[test]
fn a_request_waits_until_its_viewer_can_be_sized_for() {
    let mut rig = Rig::new();
    // Without compact grids there is no choice to record.
    assert_eq!(rig.compact(FIRST, true), []);
    assert!(rig.screen.core.shell_density.is_empty());
    rig.negotiate(FIRST);
    assert_eq!(rig.compact(FIRST, true), []);
    rig.assert_sized(SHELL, NORMAL);
    assert_eq!(rig.measure(FIRST, SIXTEEN), [SHELL]);
    rig.assert_sized(SHELL, SIXTEEN);
}

#[test]
fn a_shell_keeps_its_size_as_it_floats_and_returns() {
    let mut rig = Rig::new();
    rig.viewer(FIRST, SIXTEEN);
    rig.compact(FIRST, true);
    let toggle = |rig: &mut Rig, floats| {
        rig.run(ScreenInstruction::TogglePaneEmbedOrFloating {
            target: PaneTarget::Focused(FIRST),
            completion: None,
        });
        let tab = rig.screen.tab_containing_pane(SHELL).unwrap();
        assert_eq!(tab.pane_id_is_floating(&SHELL), floats);
    };
    for floats in [true, false] {
        toggle(&mut rig, floats);
        rig.assert_sized(SHELL, SIXTEEN);
    }
}

#[test]
fn a_floating_shell_takes_every_size_and_leaves_its_neighbour_alone() {
    let mut rig = Rig::new();
    rig.scaled_viewer(FIRST);
    rig.choose(FIRST, PaneTextSize::Reset);
    rig.run(ScreenInstruction::TogglePaneEmbedOrFloating {
        target: PaneTarget::Focused(FIRST),
        completion: None,
    });
    let outer = rig.outer(SHELL);
    let neighbour = rig.pane(NEIGHBOUR).logical_size();
    for (choice, percent) in [
        (PaneTextSize::Smaller, 90),
        (PaneTextSize::Smaller, 80),
        (PaneTextSize::Reset, 100),
        (PaneTextSize::Larger, 110),
        (PaneTextSize::Larger, 125),
        (PaneTextSize::Reset, 100),
    ] {
        assert_eq!(rig.choose(FIRST, choice), [SHELL], "{percent}");
        rig.assert_sized(
            SHELL,
            scaled_cell(TextScale::from_percent(percent).unwrap()),
        );
        assert_eq!(rig.outer(SHELL), outer);
        assert_eq!(rig.pane(NEIGHBOUR).logical_size(), neighbour);
    }
}

#[test]
fn a_compact_shell_moved_to_another_tab_answers_to_that_tabs_viewers() {
    let mut rig = Rig::new();
    rig.viewer(FIRST, SIXTEEN);
    rig.compact(FIRST, true);
    let move_to = |rig: &mut Rig, tab, follow| {
        rig.run(ScreenInstruction::BreakPanesToTab {
            pane_ids: vec![SHELL],
            tab: TabTarget::Id(tab),
            should_change_focus_to_target_tab: follow,
            client_id: FIRST,
            completion_tx: None,
        });
        assert_eq!(rig.screen.tab_id_containing_pane(SHELL), Some(tab));
    };
    move_to(&mut rig, ELSEWHERE, true);
    rig.assert_sized(SHELL, SIXTEEN);
    // Moved out of sight, it keeps its size until somebody looks at it.
    move_to(&mut rig, HOME, false);
    rig.assert_sized(SHELL, SIXTEEN);
    rig.attach(THIRD, SIZE);
    rig.assert_sized(SHELL, NORMAL);
    rig.go_to(FIRST, HOME);
    rig.assert_sized(SHELL, SIXTEEN);
}

#[test]
fn a_compact_shell_answers_pixel_queries_with_the_size_its_process_has() {
    let mut rig = Rig::new();
    rig.viewer(FIRST, SIXTEEN);
    rig.compact(FIRST, true);
    let (cols, rows, width, height) = rig.sizes[&SHELL];
    assert_eq!((width, height), (Some(cols * 6), Some(rows * 16)));
    let queries = [
        HostQuery::TextAreaPixelSize,
        HostQuery::CharacterCellPixelSize,
    ];
    rig.replies();
    for query in queries.clone() {
        rig.screen.forward_host_query(SHELL, query);
    }
    assert_eq!(
        rig.replies(),
        [
            format!("\x1b[4;{};{}t", rows * 16, cols * 6),
            "\x1b[6;16;6t".to_owned(),
        ]
    );
    // The neighbour's host answers for it.
    for query in queries {
        rig.screen.forward_host_query(NEIGHBOUR, query);
    }
    assert_eq!(rig.replies(), Vec::<String>::new());
}

#[test]
fn a_shell_steps_through_every_text_size_and_back() {
    let mut rig = Rig::new();
    rig.scaled_viewer(FIRST);
    let outer = (rig.outer(SHELL), rig.outer(NEIGHBOUR));
    let above = TextScale::all().filter(|scale| *scale > TextScale::NORMAL);
    for scale in above {
        assert_eq!(rig.choose(FIRST, PaneTextSize::Larger), [SHELL]);
        rig.assert_sized(SHELL, scaled_cell(scale));
    }
    assert_eq!(rig.choose(FIRST, PaneTextSize::Larger), []);
    for scale in TextScale::all().rev().skip(1) {
        assert_eq!(rig.choose(FIRST, PaneTextSize::Smaller), [SHELL]);
        rig.assert_sized(SHELL, scaled_cell(scale));
        // Normal text gives the size up.
        assert_eq!(
            rig.screen.core.shell_density.is_empty(),
            scale == TextScale::NORMAL
        );
    }
    assert_eq!(rig.choose(FIRST, PaneTextSize::Smaller), []);
    assert_eq!((rig.outer(SHELL), rig.outer(NEIGHBOUR)), outer);
}

#[test]
fn a_viewer_that_changes_its_size_keeps_the_shell() {
    let scale = |percent| scaled_cell(TextScale::from_percent(percent).unwrap());
    let mut rig = Rig::new();
    rig.scaled_viewer(FIRST);
    rig.scaled_viewer(SECOND);
    rig.choose(FIRST, PaneTextSize::Larger);
    assert_eq!(rig.choose(SECOND, PaneTextSize::Smaller), []);
    rig.assert_sized(SHELL, scale(110));
    assert_eq!(rig.choose(FIRST, PaneTextSize::Larger), [SHELL]);
    rig.assert_sized(SHELL, scale(125));
    // The one waiting can change its mind as well, and gets what it asked for last.
    assert_eq!(rig.choose(SECOND, PaneTextSize::Smaller), []);
    rig.assert_sized(SHELL, scale(125));
    rig.choose(FIRST, PaneTextSize::Smaller);
    assert_eq!(rig.choose(FIRST, PaneTextSize::Smaller), [SHELL]);
    rig.assert_sized(SHELL, scale(80));
}

#[test]
fn a_viewer_without_every_text_size_cannot_step() {
    let mut rig = Rig::new();
    let mut offer = Offer::reader(None);
    offer.features |= caps::PANE_GRIDS;
    rig.run(ScreenInstruction::NativeRenderRequest(
        FIRST,
        Request::Offer(offer),
    ));
    rig.measure(FIRST, SIXTEEN);
    for step in [PaneTextSize::Smaller, PaneTextSize::Larger] {
        assert_eq!(rig.choose(FIRST, step), []);
        rig.assert_sized(SHELL, NORMAL);
        assert!(rig.screen.core.shell_density.is_empty());
    }
    assert_eq!(rig.choose(FIRST, PaneTextSize::Compact), [SHELL]);
    rig.assert_sized(SHELL, SIXTEEN);
    // A step does not take the size away either.
    assert_eq!(rig.choose(FIRST, PaneTextSize::Larger), []);
    rig.assert_sized(SHELL, SIXTEEN);
    assert_eq!(rig.choose(FIRST, PaneTextSize::Normal), [SHELL]);
    assert_eq!(rig.choose(FIRST, PaneTextSize::Compact), [SHELL]);
    assert_eq!(rig.choose(FIRST, PaneTextSize::Reset), [SHELL]);
    rig.assert_sized(SHELL, NORMAL);
}
