//! A shell sized by one viewer's compact cell. Every step goes through `process_instruction`, and
//! compares the grid, the size the PTY was last given and the emulator's own CSI 18t reply.
use super::*;
use crate::host_query::HostQuery;
use crate::screen::thread_main::{process_instruction, EventLoopState};
use yinz_types::data::PaneManifest;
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

    fn cap_agents(&mut self, width: usize, agents: &[PaneId]) {
        let tab = self.screen.tab_containing_pane_mut(SHELL).unwrap();
        tab.set_max_agent_width(width);
        for &id in agents {
            tab.get_terminal_mut(id).unwrap().set_detected_agent(true);
        }
        self.run(ScreenInstruction::RenderToClients);
    }

    fn pane_updates(&mut self) -> impl Fn() -> Vec<PaneManifest> + use<> {
        let (sender, plugins) = channels::unbounded();
        self.screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
        self.screen.core.cli_event_subscribers_present = true;
        move || {
            plugins
                .try_iter()
                .filter_map(|(instruction, _)| match instruction {
                    PluginInstruction::Update(events) => Some(events),
                    _ => None,
                })
                .flatten()
                .filter_map(|(_, _, event)| match event {
                    Event::PaneUpdate(manifest) => Some(manifest),
                    _ => None,
                })
                .collect::<Vec<_>>()
        }
    }

    fn wide_agent() -> Self {
        let mut rig = Self::new();
        rig.scaled_viewer(FIRST);
        rig.screen
            .core
            .tabs
            .get_mut(&HOME)
            .unwrap()
            .set_pane_frames(PaneFrameStyle::Full);
        rig.run(ScreenInstruction::RecomputeTabSize(
            FIRST,
            Size { cols: 400, ..SIZE },
        ));
        rig.cap_agents(80, &[SHELL]);
        rig.choose(FIRST, PaneTextSize::Reset);
        rig.screen.report_pane_state().unwrap();
        rig
    }

    fn assert_published(&self, manifest: &PaneManifest, panes: impl IntoIterator<Item = PaneId>) {
        let core = &self.screen.core;
        assert_eq!(
            &core.peer_sessions_cache[&core.session_name].panes,
            manifest
        );
        let published = &manifest.panes[&core.tabs[&HOME].position()];
        let live = self.screen.collect_pane_list(true).unwrap();
        for id in panes {
            let event = published.iter().find(|pane| pane.id == id).unwrap();
            let listed = live.iter().find(|entry| entry.pane_info.id == id).unwrap();
            assert_eq!(event.geometry.outer, listed.pane_info.geometry.outer);
            assert_eq!(event.geometry.content, listed.pane_info.geometry.content);
        }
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
fn disconnecting_the_compact_owner_recenters_agents_and_restores_the_pty() {
    let mut rig = Rig::new();
    rig.viewer(FIRST, SIXTEEN);
    rig.run(ScreenInstruction::RecomputeTabSize(
        FIRST,
        Size { cols: 240, ..SIZE },
    ));
    rig.attach(SECOND, Size { cols: 400, ..SIZE });
    rig.cap_agents(80, &[SHELL, NEIGHBOUR]);
    rig.compact(FIRST, true);
    rig.assert_sized(SHELL, SIXTEEN);
    let x = rig.pane(SHELL).get_content_x();

    rig.run(ScreenInstruction::RemoveClient(FIRST));
    assert_ne!(rig.pane(SHELL).get_content_x(), x);
    assert_eq!(rig.visible(SHELL), (80, 24));
    rig.assert_sized(SHELL, NORMAL);
}

#[test]
fn zoom_publishes_the_agent_and_its_neighbour_only_when_their_geometry_changes() {
    let mut rig = Rig::new();
    rig.scaled_viewer(FIRST);
    rig.run(ScreenInstruction::RecomputeTabSize(
        FIRST,
        Size { cols: 400, ..SIZE },
    ));
    rig.cap_agents(81, &[SHELL]);
    rig.choose(FIRST, PaneTextSize::Reset);
    // The fixture sets the agent flag directly. Publish its starting geometry before zooming.
    rig.screen.report_pane_state().unwrap();
    let neighbour = rig.visible(NEIGHBOUR).0;
    let updates = rig.pane_updates();
    // At 110% only the cell height changes. At 125% the agent needs 21 more columns.
    rig.run(ScreenInstruction::PaneTextSize(FIRST, PaneTextSize::Larger));
    assert_eq!(rig.visible(SHELL).0, 81);
    let core = &rig.screen.core;
    let position = core.tabs[&HOME].position();
    let published = &core.peer_sessions_cache[&core.session_name].panes.panes[&position];
    let agent = published.iter().find(|pane| pane.id == SHELL).unwrap();
    assert_eq!(agent.geometry.content.columns.get(), 81);
    assert!(updates().is_empty());
    rig.run(ScreenInstruction::PaneTextSize(FIRST, PaneTextSize::Larger));
    let manifests = updates();
    assert_eq!(manifests.len(), 1);
    let panes = &manifests[0].panes[&position];
    for (id, width) in [(SHELL, 102), (NEIGHBOUR, neighbour - 21)] {
        let content = &panes
            .iter()
            .find(|pane| pane.id == id)
            .unwrap()
            .geometry
            .content;
        assert_eq!(content.columns.get(), width);
        assert_eq!(content.x.get(), rig.pane(id).get_content_x());
    }
    let core = &rig.screen.core;
    assert_eq!(
        core.peer_sessions_cache[&core.session_name].panes,
        manifests[0]
    );
    rig.assert_sized(NEIGHBOUR, NORMAL);
    rig.run(ScreenInstruction::RenderToClients);
    assert!(updates().is_empty());
}

#[test]
fn client_resize_publishes_packed_panes_with_unchanged_density() {
    let mut rig = Rig::wide_agent();
    for _ in 0..3 {
        rig.run(ScreenInstruction::PaneTextSize(FIRST, PaneTextSize::Larger));
    }
    assert_eq!(rig.visible(SHELL).0, 120);
    let updates = rig.pane_updates();
    for (cols, width) in [(200, 98), (400, 120)] {
        rig.run(ScreenInstruction::RecomputeTabSize(
            FIRST,
            Size { cols, ..SIZE },
        ));
        let events = updates();
        assert_eq!(events.len(), 1);
        rig.assert_published(&events[0], [SHELL, NEIGHBOUR]);
        assert_eq!(rig.visible(SHELL).0, width);
        assert_eq!(rig.pane(NEIGHBOUR).render_geom().x, width + 2);
        rig.assert_sized(SHELL, (12, 30));
        rig.assert_sized(NEIGHBOUR, NORMAL);
        assert!(rig.run(ScreenInstruction::RenderToClients).is_empty());
        rig.assert_published(&events[0], [SHELL, NEIGHBOUR]);
    }
}

#[test]
fn client_resize_publishes_the_hidden_agent_with_its_floating_plugin_tab() {
    use super::pane_tab_layouts::{plugin_run, requested_slot, strip};
    use yinz_types::internal_ids::PluginId;

    let mut rig = Rig::new();
    rig.scaled_viewer(FIRST);
    rig.run(ScreenInstruction::RecomputeTabSize(
        FIRST,
        Size { cols: 240, ..SIZE },
    ));
    let agent = PaneId::Terminal(TerminalId::new(3));
    let tab = rig.screen.core.tabs.get_mut(&HOME).unwrap();
    tab.update_auto_layout(false);
    tab.set_pane_frames(PaneFrameStyle::Full);
    tab.new_pane(
        agent,
        None,
        None,
        false,
        true,
        NewPanePlacement::Floating(Some(FloatingPaneCoordinates {
            x: Some(PercentOrFixed::Fixed(0)),
            width: Some(PercentOrFixed::Fixed(240)),
            ..Default::default()
        })),
        Some(FIRST),
        None,
    )
    .unwrap();
    let tabs = tab.mount_pane_tabs(agent, strip(1), 1, FIRST).unwrap();
    rig.cap_agents(80, &[agent]);
    assert_eq!(rig.screen.get_active_pane_id(&FIRST), Some(agent));
    for _ in 0..5 {
        rig.run(ScreenInstruction::PaneTextSize(FIRST, PaneTextSize::Larger));
    }
    let tab = rig.screen.core.tabs.get_mut(&HOME).unwrap();
    let (sender, loads) = channels::unbounded();
    tab.senders_mut().to_plugin = Some(SenderWithContext::new(sender));
    tab.select_pane_tab(tabs.id, 0, FIRST).unwrap();
    let (slot, generation) = requested_slot(&loads, tabs.id);
    let plugin = PluginId::new(101);
    tab.pane_tab_loaded(tabs.id, 0, generation, Ok((plugin, plugin_run(&slot))))
        .unwrap();
    rig.run(ScreenInstruction::RenderToClients);
    assert_eq!(rig.visible(agent).0, 160);
    rig.assert_sized(agent, (16, 40));
    let updates = rig.pane_updates();
    for (cols, width) in [(120, 118), (240, 160)] {
        let resized = rig.run(ScreenInstruction::RecomputeTabSize(
            FIRST,
            Size { cols, ..SIZE },
        ));
        let events = updates();
        assert_eq!(events.len(), 1);
        let panes = &events[0].panes[&rig.screen.core.tabs[&HOME].position()];
        let hidden = panes.iter().find(|pane| pane.id == agent).unwrap();
        let owner = panes
            .iter()
            .find(|pane| pane.id == PaneId::Plugin(plugin))
            .unwrap();
        assert!(hidden.focus.is_suppressed);
        assert_eq!(owner.geometry.content.columns.get(), width);
        assert_eq!(hidden.geometry.content, owner.geometry.content);
        assert_eq!(hidden.geometry.outer, owner.geometry.outer);
        assert!(resized.contains(&agent));
        rig.assert_published(&events[0], [agent, PaneId::Plugin(plugin)]);
        rig.assert_sized(agent, (16, 40));
        assert!(rig.run(ScreenInstruction::RenderToClients).is_empty());
        rig.assert_published(&events[0], [agent, PaneId::Plugin(plugin)]);
        rig.assert_sized(agent, (16, 40));
        assert!(updates().is_empty());
    }
}

#[test]
fn failed_zoom_resizes_still_publish_and_retry_the_committed_sizes() {
    let mut rig = Rig::wide_agent();
    rig.run(ScreenInstruction::PaneTextSize(FIRST, PaneTextSize::Larger));
    let updates = rig.pane_updates();
    let (writer, receiver) = channels::unbounded();
    drop(receiver);
    let tab = rig.screen.core.tabs.get_mut(&HOME).unwrap();
    let saved = tab
        .senders_mut()
        .to_pty_writer
        .replace(SenderWithContext::new(writer));
    // The 125% step widens the agent and shrinks the other shell.
    assert!(rig
        .run(ScreenInstruction::PaneTextSize(FIRST, PaneTextSize::Larger))
        .is_empty());
    assert_eq!(rig.visible(SHELL).0, 100);
    let events = updates();
    assert_eq!(events.len(), 1);
    rig.assert_published(&events[0], [SHELL, NEIGHBOUR]);
    // The first retry still has no writer. The new layout must remain drawable.
    rig.screen.render_to_clients().unwrap();
    rig.screen
        .core
        .tabs
        .get_mut(&HOME)
        .unwrap()
        .senders_mut()
        .to_pty_writer = saved;
    let resized = rig.run(ScreenInstruction::RenderToClients);
    assert!(resized.contains(&SHELL) && resized.contains(&NEIGHBOUR));
    rig.assert_sized(SHELL, (10, 25));
    rig.assert_sized(NEIGHBOUR, NORMAL);
    assert!(updates().is_empty());
}

#[test]
fn one_measurement_widens_both_stacked_agents_without_reflowing_either_grid() {
    let mut rig = Rig::new();
    rig.scaled_viewer(FIRST);
    rig.run(ScreenInstruction::RecomputeTabSize(
        FIRST,
        Size {
            cols: 240,
            rows: 27,
        },
    ));
    rig.screen.core.stacked_pane_list.set(true);
    rig.screen.stack_panes(vec![SHELL, NEIGHBOUR]).unwrap();
    rig.screen
        .tab_containing_pane_mut(SHELL)
        .unwrap()
        .sync_stacked_pane_list_mode();
    rig.cap_agents(80, &[SHELL, NEIGHBOUR]);
    let cells = |width| {
        ScaledCells::measure(|scale| {
            if scale.percent() == 150 {
                (width, 30)
            } else {
                scaled_cell(scale)
            }
        })
    };
    for id in [SHELL, NEIGHBOUR] {
        rig.run(ScreenInstruction::FocusPaneWithId(
            id, false, false, FIRST, None,
        ));
        assert_eq!(rig.screen.get_active_pane_id(&FIRST), Some(id));
        for _ in 0..3 {
            rig.run(ScreenInstruction::PaneTextSize(FIRST, PaneTextSize::Larger));
        }
    }
    for id in [SHELL, NEIGHBOUR] {
        let pane = rig.pane(id);
        assert_eq!(pane.logical_size(), (80, 16));
        pane.terminal_mut()
            .unwrap()
            .handle_pty_bytes(b"\x1b[3g\x1b[4G\x1bHmarked".to_vec());
        pane.start_selection(&Position::new(0, 3), FIRST);
        pane.end_selection(&Position::new(0, 7), FIRST);
        assert_eq!(pane.get_selected_text(FIRST).as_deref(), Some("mark"));
    }
    for width in [14, 12] {
        rig.measure_cells(FIRST, cells(width));
        for id in [SHELL, NEIGHBOUR] {
            rig.assert_sized(id, (width, 30));
            let pane = rig.pane(id);
            assert_eq!(pane.logical_size(), (80, 16));
            assert_eq!(pane.get_selected_text(FIRST).as_deref(), Some("mark"));
            pane.terminal_mut()
                .unwrap()
                .handle_pty_bytes(b"\r\t".to_vec());
            assert_eq!(pane.cursor_coordinates(None).unwrap().0, 3);
        }
    }
}

#[test]
fn agent_width_follows_the_shells_measured_cell_width_on_compact_and_reset() {
    let mut rig = Rig::new();
    rig.scaled_viewer(FIRST);
    rig.run(ScreenInstruction::RecomputeTabSize(
        FIRST,
        Size {
            cols: 400,
            rows: 24,
        },
    ));
    rig.cap_agents(81, &[SHELL]);
    let requested = (rig.outer(SHELL), rig.outer(NEIGHBOUR));
    let neighbour = rig.visible(NEIGHBOUR).0;
    assert_eq!(rig.visible(SHELL).0, 81);
    for (choice, percent, width, columns) in [
        // At 110% only the height changes. At 125% the cap rounds up to fit all 81 cells.
        (PaneTextSize::Larger, 110, 81, 81),
        (PaneTextSize::Larger, 125, 102, 81),
        (PaneTextSize::Larger, 150, 122, 81),
        (PaneTextSize::Smaller, 125, 102, 81),
        (PaneTextSize::Reset, 100, 81, 81),
        (PaneTextSize::Compact, 80, 61, 81),
        (PaneTextSize::Reset, 100, 81, 81),
    ] {
        rig.choose(FIRST, choice);
        // The process gets the new width in the same resize batch as the new text size.
        assert_eq!(rig.visible(SHELL).0, width, "{percent}%");
        assert_eq!(rig.visible(NEIGHBOUR).0, neighbour + 81 - width);
        assert_eq!(rig.pane(SHELL).logical_size().0, columns);
        rig.assert_sized(
            SHELL,
            scaled_cell(TextScale::from_percent(percent).unwrap()),
        );
        assert_eq!((rig.outer(SHELL), rig.outer(NEIGHBOUR)), requested);
        assert!(rig.run(ScreenInstruction::RenderToClients).is_empty());
    }
}

#[test]
fn agent_width_follows_every_step_from_double_to_half_size_and_back() {
    // The eight-pixel normal cell rounds down at each step. The minimum is 57 columns.
    let steps = [
        (50, 57),
        (60, 57),
        (70, 57),
        (80, 61),
        (90, 71),
        (100, 81),
        (110, 81),
        (125, 102),
        (150, 122),
        (175, 142),
        (200, 162),
    ];
    for alone in [true, false] {
        let mut rig = Rig::new();
        rig.scaled_viewer(FIRST);
        if alone {
            rig.run(ScreenInstruction::ClosePane(NEIGHBOUR, None, None, None));
        }
        rig.run(ScreenInstruction::RecomputeTabSize(
            FIRST,
            Size { cols: 400, ..SIZE },
        ));
        rig.cap_agents(81, &[SHELL]);
        rig.choose(FIRST, PaneTextSize::Reset);
        rig.screen.report_pane_state().unwrap();
        let updates = rig.pane_updates();
        let core = &rig.screen.core;
        let mut published = core.peer_sessions_cache[&core.session_name].panes.clone();
        let mut previous = 100;
        let up = steps.into_iter().skip(1);
        let down = steps.into_iter().rev().skip(1);
        for (percent, width) in up.clone().filter(|&(p, _)| p > 100).chain(down).chain(up) {
            let choice = if percent > previous {
                PaneTextSize::Larger
            } else {
                PaneTextSize::Smaller
            };
            previous = percent;
            rig.run(ScreenInstruction::PaneTextSize(FIRST, choice));
            assert_eq!(rig.visible(SHELL).0, width, "{percent}%, alone={alone}");
            rig.assert_sized(
                SHELL,
                scaled_cell(TextScale::from_percent(percent).unwrap()),
            );
            if let Some(event) = updates().pop() {
                published = event;
            }
            if alone {
                rig.assert_published(&published, [SHELL]);
            } else {
                rig.assert_sized(NEIGHBOUR, NORMAL);
                rig.assert_published(&published, [SHELL, NEIGHBOUR]);
            }
        }
    }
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
