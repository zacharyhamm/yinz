use super::*;
use yinz_tab::tab::Tab;
use yinz_types::{
    session_migration::{
        ClientFocus, SessionMigrationInventory, SessionMigrationMap, SESSION_MIGRATION_FORMAT,
    },
    structured_render::{decode, WireCell, WireColor, ATTR_BOLD, ATTR_THEME_BACKGROUND},
    update_client::{
        NativeClaim, NativeGrant, NativeMeasurement, NativeProjectionRefusalReason,
        NativeProjectionRefusalReason::PaneTextUnavailable, NATIVE_RESUME_REVISION,
    },
};

#[test]
fn native_update_provisional_capture_budgets_uniform_palette_rows() {
    use yinz_types::agent::theme::{
        AgentThemeSnapshot, Availability, Channel, Definition, DetectedAgentTheme, Role,
        SourceColor, SNAPSHOT_VERSION,
    };
    use yinz_types::colors::PaletteColor;

    let size = Size {
        cols: 120,
        rows: 50,
    };
    let mut screen = create_new_screen(size, false, false);
    let source = PaneId::Terminal(TerminalId::new(1));
    let migrated = PaneId::Terminal(TerminalId::new(2));
    let source_tab = TabId::new(0);
    let migrated_tab = TabId::new(1);
    new_tab(&mut screen, 1, source_tab);
    new_tab(&mut screen, 2, migrated_tab);
    let tab = screen.core.tabs.get_mut(&source_tab).unwrap();
    let mut theme = yinz_types::style::Style::default().colors;
    theme.exit_code_success.base = PaletteColor::Rgb((11, 22, 33));
    tab.update_theme(theme);
    let terminal = tab.get_terminal_mut(source).unwrap();
    terminal.update_detected_agent_theme(Some(DetectedAgentTheme {
        launch_id: "detected:palette-fixture".into(),
        provider: "codex".into(),
        snapshot: Some(AgentThemeSnapshot {
            version: SNAPSHOT_VERSION,
            provider: "codex".into(),
            provider_version: "fixture".into(),
            theme: "fixture".into(),
            provenance: vec![],
            availability: Availability::Available,
            collisions: vec![],
            definitions: vec![Definition {
                token: "status".into(),
                channel: Channel::Foreground,
                color: SourceColor::Index(2),
                pair: None,
                target: Some(Role::Success.into()),
            }],
        }),
    }));
    terminal.drain_agent_theme_updates();
    terminal.handle_pty_bytes(b"\x1b[2J\x1b[H\x1b[32mBEFORE".to_vec());
    let saved = terminal.migration_state().unwrap();
    let rows = saved["grid"]["viewport"].as_array().unwrap();
    assert_eq!(rows.len(), size.rows);
    assert!(rows.iter().all(|row| {
        let spans = row["palettes"].as_array().unwrap();
        spans.len() == 1
            && spans[0][0]["start"] == 0
            && spans[0][0]["end"].as_u64().unwrap() >= size.cols as u64
    }));

    let tab = screen.core.tabs.get_mut(&migrated_tab).unwrap();
    tab.update_theme(theme);
    let terminal = tab.get_terminal_mut(migrated).unwrap();
    terminal.restore_migration_state(saved).unwrap();
    terminal.set_provisional_text_budget(Some(provisional_test_budget()));
    terminal.handle_pty_bytes(b"\x1b[?2026h\x1b[HUNFINISHED".to_vec());
    assert!(tab.get_pane_with_id(migrated).unwrap().is_mid_frame());
    let mapping = SessionMigrationMap {
        panes: vec![(source, migrated)],
        tabs: vec![(source_tab, migrated_tab)],
    };
    let measured = Size { cols: 20, rows: 10 };
    let snapshot = tab
        .provisional_snapshot(migrated, &mapping, measured)
        .unwrap();
    let frame = decode(&snapshot).unwrap();
    assert!(frame
        .geometry()
        .unwrap()
        .panes
        .iter()
        .any(|pane| pane.focused()));
    let mut cells = vec![WireCell::BLANK; measured.rows * measured.cols];
    frame.apply(&mut cells, measured.cols, measured.rows);
    let text: String = cells.iter().map(WireCell::character).collect();
    assert!(
        text.contains("BEFORE") && !text.contains("UNFINISHED"),
        "{text:?}"
    );
    let first = cells.iter().find(|cell| cell.character() == 'B').unwrap();
    assert_eq!(WireColor::unpack(first.fg), WireColor::Rgb(11, 22, 33));
}

#[test]
fn native_update_provisional_capture_expires_while_pane_is_parked() {
    let mut screen = create_fixed_size_screen();
    let tab_id = TabId::new(0);
    let pane_id = PaneId::Terminal(TerminalId::new(1));
    new_tab(&mut screen, 1, tab_id);
    let budget = provisional_test_budget();
    let tab = screen.core.tabs.get_mut(&tab_id).unwrap();
    let terminal = tab.get_terminal_mut(pane_id).unwrap();
    terminal.set_provisional_text_budget(Some(budget.clone()));
    terminal.handle_pty_bytes(b"BEFORE\x1b[?2026h\x1b[HUNFINISHED".to_vec());
    let deadline = tab.sync_output_deadline().unwrap();
    let charged_bytes = budget.used_bytes_for_test();
    assert!(charged_bytes > 0);

    tab.suppress_pane(pane_id, None);
    assert!(!tab.has_non_suppressed_pane_with_pid(&pane_id));
    let pane = tab.get_pane_with_id_mut(pane_id).unwrap();
    pane.set_should_render(false);
    assert_eq!(tab.sync_output_deadline(), Some(deadline));
    assert!(screen.sync_output_deadline().is_some());

    screen
        .expire_sync_output(deadline - std::time::Duration::from_nanos(1))
        .unwrap();
    assert_eq!(budget.used_bytes_for_test(), charged_bytes);
    screen.expire_sync_output(deadline).unwrap();
    assert_eq!(budget.used_bytes_for_test(), 0);
    assert!(screen.sync_output_deadline().is_none());
    let pane = screen.core.tabs[&tab_id].get_pane_with_id(pane_id).unwrap();
    assert_eq!(pane.sync_output_deadline(), Some(deadline));
    assert!(!pane.should_render());
}

#[test]
fn native_update_provisional_frame_isolation() {
    let source = PaneId::Terminal(TerminalId::new(1));
    let migrated = PaneId::Terminal(TerminalId::new(2));
    let tab_id = TabId::new(1);
    let mut screen = create_fixed_size_screen();
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, tab_id);
    let (saved, inherited, locked_without_completed_text) = {
        let tab = screen.core.tabs.get_mut(&TabId::new(0)).unwrap();
        let pane = tab.get_pane_with_id_mut(source).unwrap();
        let terminal = pane.terminal_mut().unwrap();
        terminal.handle_pty_bytes(
            "\x1b]10;#123456\x07\x1b]11;#abcdef\x07\x1b[1mPRE-界-END\x1b[2;1HQ🇺🇸!\x1b[H"
                .as_bytes()
                .to_vec(),
        );
        let saved = terminal.migration_state().unwrap();
        assert!(pane.render(Some(ClientId::new(1))).unwrap().is_some());
        let terminal = pane.terminal_mut().unwrap();
        terminal.handle_pty_bytes(b"\x1b[?2026h\x1b[HINHERITED".to_vec());
        let locked = terminal.migration_state().unwrap();
        assert_eq!(locked["grid"]["lock_renders"].as_bool(), Some(true));
        let mut missing_text = locked.clone();
        missing_text["grid"]
            .as_object_mut()
            .unwrap()
            .remove("completed_text")
            .unwrap();
        (saved, locked, missing_text)
    };
    let assert_text_unavailable = |result: Result<Vec<u8>>| {
        assert_eq!(
            result.unwrap_err().downcast_ref(),
            Some(&PaneTextUnavailable)
        );
    };
    let assert_defaults = |cell: &WireCell| {
        assert_eq!(WireColor::unpack(cell.fg), WireColor::Rgb(0x12, 0x34, 0x56));
        assert_eq!(WireColor::unpack(cell.bg), WireColor::Rgb(0xab, 0xcd, 0xef));
    };
    let tab = screen.core.tabs.get_mut(&tab_id).unwrap();
    let pane = tab.get_pane_with_id_mut(migrated).unwrap();
    let terminal = pane.terminal_mut().unwrap();
    terminal.restore_migration_state(saved).unwrap();
    terminal.set_provisional_text_budget(Some(provisional_test_budget()));
    let mapping = SessionMigrationMap {
        panes: vec![(source, migrated)],
        tabs: vec![(TabId::new(0), tab_id)],
    };
    let size = Size { cols: 9, rows: 6 };
    let inspect = |tab: &Tab, size| {
        let frame = tab.provisional_snapshot(migrated, &mapping, size).unwrap();
        let frame = decode(&frame).unwrap();
        assert!(frame.header().full_repaint() && frame.header().clear());
        assert!(frame.sideband().is_empty());
        assert!(frame
            .geometry()
            .unwrap()
            .panes
            .iter()
            .any(|pane| pane.focused()));
        assert!(!frame.cursor().visible);
        let mut cells = vec![WireCell::BLANK; size.rows * size.cols];
        frame.apply(&mut cells, size.cols, size.rows);
        cells
    };
    let assert_flag_crop = |tab: &Tab| {
        let pane = tab.get_pane_with_id(migrated).unwrap();
        let geom = pane.render_geom();
        let inset = pane.get_content_offset();
        let x = geom.x + inset.left + 1;
        let y = geom.y + inset.top + 1;
        let full = Size {
            cols: x + 2,
            rows: y + 1,
        };
        let cells = inspect(tab, full);
        assert_eq!(cells[y * full.cols + x].character(), '🇺');
        assert_eq!(cells[y * full.cols + x + 1].character(), '🇸');
        assert!(cells[y * full.cols + x + 1].is_group_continuation());

        let cropped = Size {
            cols: x + 1,
            rows: y + 1,
        };
        let cells = inspect(tab, cropped);
        assert_eq!(cells[y * cropped.cols + x - 1].character(), 'Q');
        assert_eq!(cells[y * cropped.cols + x].character(), ' ');
        assert!(!cells[y * cropped.cols + x].is_group_continuation());
    };
    assert_flag_crop(tab);

    // No paint between restoration and the first begin. The second begin must
    // keep the completed text from the first while pending terminal work stays queued.
    let pane = tab.get_pane_with_id_mut(migrated).unwrap();
    pane.terminal_mut().unwrap().handle_pty_bytes(
        b"\x1b[?2026h\x1b[HUNFINISHED\x1b[?2026h\x1b]52;c;c2F2ZWQ=\x07\x1b[14t".to_vec(),
    );
    assert!(pane.should_render());
    assert_flag_crop(tab);
    let cells = inspect(tab, size);
    let text: String = cells
        .iter()
        .filter_map(|cell| char::from_u32(cell.ch))
        .collect();
    assert!(text.contains("PRE-界"), "{text:?}");
    assert!(!text.contains("UNFINISHED"), "{text:?}");
    assert!(cells
        .iter()
        .any(|cell| cell.ch == '界' as u32 && cell.width == 2 && cell.attrs & ATTR_BOLD != 0));
    assert_defaults(cells.iter().find(|cell| cell.character() == '界').unwrap());
    let pane = tab.get_pane_with_id_mut(migrated).unwrap();
    assert!(
        pane.should_render(),
        "projection must preserve the pending paint"
    );
    let terminal = pane.terminal_mut().unwrap();
    assert_eq!(terminal.drain_clipboard_updates(), vec!["saved".to_owned()]);
    assert_eq!(terminal.drain_forwarded_queries().len(), 1);
    pane.terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"\x1b[?2026l".to_vec());
    let cells = inspect(tab, Size { cols: 20, rows: 8 });
    let text: String = cells
        .iter()
        .filter_map(|cell| char::from_u32(cell.ch))
        .collect();
    assert!(text.contains("UNFINISHED"), "{text:?}");
    assert_defaults(cells.iter().find(|cell| cell.character() == 'U').unwrap());

    let pane = tab.get_pane_with_id_mut(migrated).unwrap();
    pane.terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"\x1b[?2026h\x1bcRESET-TEXT".to_vec());
    assert!(!pane.is_mid_frame());
    pane.terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"\x1b[?2026h\x1b[HREWRITING".to_vec());
    assert!(pane.is_mid_frame());
    let cells = inspect(tab, Size { cols: 20, rows: 8 });
    let text: String = cells.iter().map(WireCell::character).collect();
    assert!(text.contains("RESET-TEXT"), "{text:?}");
    assert!(!text.contains("REWRITING"), "{text:?}");
    assert!(!text.contains("UNFINISHED"), "{text:?}");

    // Finish repair rearms capture during a lock that started while disarmed.
    let pane = tab.get_pane_with_id_mut(migrated).unwrap();
    pane.terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"\x1b[?2026l".to_vec());
    pane.terminal_mut()
        .unwrap()
        .set_provisional_text_budget(None);
    pane.terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"\x1b[?2026h".to_vec());
    pane.terminal_mut()
        .unwrap()
        .set_provisional_text_budget(Some(provisional_test_budget()));
    assert_text_unavailable(tab.provisional_snapshot(migrated, &mapping, size));

    let pane = tab.get_pane_with_id_mut(migrated).unwrap();
    let terminal = pane.terminal_mut().unwrap();
    terminal.restore_migration_state(inherited).unwrap();
    terminal.set_provisional_text_budget(Some(provisional_test_budget()));
    assert!(pane.is_mid_frame());
    assert_flag_crop(tab);
    let cells = inspect(tab, size);
    let text: String = cells.iter().map(WireCell::character).collect();
    assert!(text.contains("PRE-界"), "{text:?}");
    assert!(!text.contains("INHERITED"), "{text:?}");

    // A genuinely inherited lock must also refuse projection when the saved
    // snapshot omitted its completed text.
    let pane = tab.get_pane_with_id_mut(migrated).unwrap();
    let terminal = pane.terminal_mut().unwrap();
    terminal
        .restore_migration_state(locked_without_completed_text)
        .unwrap();
    terminal.set_provisional_text_budget(Some(provisional_test_budget()));
    assert!(pane.is_mid_frame());
    assert_text_unavailable(tab.provisional_snapshot(migrated, &mapping, size));

    use super::super::thread_main::{process_instruction, EventLoopState};
    use yinz_bus::migration::ScreenRequest;
    use yinz_bus::native_update::{
        Completion, ProjectionFailure, ReceiptEpoch, ScreenWork, Transport, WritePermit,
    };

    let operation = uuid::Uuid::new_v4().to_string();
    let owner = ClientId::new(3);
    let original = ClientId::new(1);
    let epoch = ReceiptEpoch::new();
    screen.transfer.native_epoch = Some(epoch.clone());
    screen.transfer.completed_migration = Some((
        operation.clone(),
        SessionMigrationInventory {
            format: SESSION_MIGRATION_FORMAT,
            session_name: "source".into(),
            instance_id: "source-instance".into(),
            tabs: vec![],
            clients: vec![ClientFocus {
                client_id: original,
                source_generation: None,
                tab_id: Some(TabId::new(0)),
                pane_id: Some(source),
                tab_history: vec![],
                pane_history: vec![],
                mode_info: Default::default(),
                marked_panes: vec![],
            }],
            remote_hosts: vec![],
            global_last_active_tab: TabId::new(0),
            tab_group_preferences: vec![],
            paneless_plugins: vec![],
            display_size: None,
        },
        mapping.clone(),
    ));
    let (wake, _) = yinz_runtime::channels::bounded(1);
    let mut state = EventLoopState::default();
    let receipt = Completion::new(&wake);
    let _ = process_instruction(
        &mut screen,
        &mut state,
        ScreenInstruction::SessionMigration(ScreenRequest::NativeUpdate(ScreenWork::Receipt {
            operation: operation.clone(),
            source: original,
            result: receipt.clone(),
        })),
    )
    .unwrap();
    let permit = WritePermit::new(
        epoch,
        owner,
        std::time::Instant::now() + std::time::Duration::from_secs(30),
        Some(NativeGrant {
            revision: NATIVE_RESUME_REVISION,
            operation,
            source_client: original,
            claim: NativeClaim {
                attempt: uuid::Uuid::new_v4(),
                generation: 1,
                destination: yinz_types::session_update::ServerIdentity {
                    server_pid: std::process::id(),
                    server_instance: "test-destination".into(),
                },
            },
        }),
        Transport::new(|| {}),
    )
    .unwrap();
    let measurement = NativeMeasurement {
        revision: 1,
        cols: size.cols as u32,
        rows: size.rows as u32,
        window_pixels: None,
        cell_pixels: None,
    };
    assert!(permit.measure(measurement.revision));
    state
        .pending_for_test()
        .waiting_for_client
        .push(ScreenInstruction::Render);
    let result = Completion::new(&wake);
    let _ = process_instruction(
        &mut screen,
        &mut state,
        ScreenInstruction::SessionMigration(ScreenRequest::NativeUpdate(ScreenWork::Project {
            receipt: receipt.take().unwrap().unwrap(),
            permit,
            measurement,
            result: result.clone(),
        })),
    )
    .unwrap();
    assert!(matches!(
        result.take(),
        Some(Err(ProjectionFailure::Refused(PaneTextUnavailable)))
    ));
    let pending = state.pending_for_test();
    assert!(matches!(
        pending.waiting_for_client.as_slice(),
        [ScreenInstruction::Render]
    ));
    screen
        .attach_client(
            ClientId::new(2),
            Size {
                cols: 121,
                rows: 20,
            },
            None,
            None,
            None,
            &mut HashMap::new(),
            pending,
        )
        .unwrap();
    assert!(pending.waiting_for_client.is_empty());

    // Complete occlusion still causes a hard focus failure. Focusing the pane
    // above it succeeds even though the covered terminal still has no safe text.
    use yinz_types::geometry::{FloatingPaneCoordinates, PercentOrFixed::Fixed};
    let floating = PaneId::Terminal(TerminalId::new(1));
    let pane = screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .extract_warp_panes(&[floating])
        .pop()
        .unwrap();
    let tab = screen.core.tabs.get_mut(&tab_id).unwrap();
    let covered = tab.get_pane_with_id(migrated).unwrap().render_geom();
    tab.add_floating_pane(
        pane,
        floating,
        Some(FloatingPaneCoordinates {
            x: Some(Fixed(covered.x)),
            y: Some(Fixed(covered.y)),
            width: Some(Fixed(covered.cols.as_usize())),
            height: Some(Fixed(covered.rows.as_usize())),
            borderless: Some(true),
            ..Default::default()
        }),
        true,
        Some(ClientId::new(1)),
    )
    .unwrap();
    tab.show_floating_panes();
    tab.get_terminal_mut(floating)
        .unwrap()
        .handle_pty_bytes(b"\x1b[?2026l\x1b[2J\x1b[HUPPER".to_vec());
    let mut mapping = mapping;
    mapping.panes.push((floating, floating));
    let error = tab
        .provisional_snapshot(migrated, &mapping, size)
        .unwrap_err();
    assert!(error
        .downcast_ref::<NativeProjectionRefusalReason>()
        .is_none());
    assert!(error.to_string().contains("mapped focus is occluded"));
    assert!(tab.get_pane_with_id(migrated).unwrap().is_mid_frame());
    let snapshot = tab.provisional_snapshot(floating, &mapping, size).unwrap();
    let frame = decode(&snapshot).unwrap();
    assert!(frame.geometry().unwrap().panes.last().unwrap().focused());
    let mut cells = vec![WireCell::BLANK; size.rows * size.cols];
    frame.apply(&mut cells, size.cols, size.rows);
    let text: String = cells.iter().map(WireCell::character).collect();
    assert!(text.contains("UPPER"), "{text:?}");
}

#[test]
fn native_update_provisional_frame_crops_to_exposed_focus() {
    use yinz_types::geometry::{FloatingPaneCoordinates, PercentOrFixed::Fixed};

    let mut screen = create_fixed_size_screen();
    let tab_id = TabId::new(0);
    let float_tab = TabId::new(1);
    let lower = PaneId::Terminal(TerminalId::new(1));
    let pinned = PaneId::Terminal(TerminalId::new(2));
    new_tab(&mut screen, 1, tab_id);
    new_tab(&mut screen, 2, float_tab);
    let pane = screen
        .core
        .tabs
        .get_mut(&float_tab)
        .unwrap()
        .extract_warp_panes(&[pinned])
        .pop()
        .unwrap();
    let tab = screen.core.tabs.get_mut(&tab_id).unwrap();
    let client = ClientId::new(1);
    tab.add_floating_pane(
        pane,
        pinned,
        Some(FloatingPaneCoordinates {
            x: Some(Fixed(0)),
            y: Some(Fixed(0)),
            width: Some(Fixed(40)),
            height: Some(Fixed(12)),
            borderless: Some(true),
            pinned: Some(true),
        }),
        false,
        Some(client),
    )
    .unwrap();
    tab.show_floating_panes();
    tab.hide_floating_panes();
    let geometry = tab.native_geometry(client);
    let [lower_rect, pinned_rect] = geometry.panes.as_slice() else {
        panic!("expected a tile with a visible pinned float: {geometry:?}");
    };
    let size = Size { cols: 32, rows: 10 };
    assert!(pinned_rect.floating());
    assert!(pinned_rect.contains(size.cols as u16 - 1, size.rows as u16 - 1));
    let exposed_x = pinned_rect.x + pinned_rect.cols;
    let y = lower_rect.content_y();
    assert_eq!(
        geometry.pane_at(lower_rect.content_x(), y),
        Some(pinned_rect)
    );
    assert_eq!(geometry.pane_at(exposed_x, y), Some(lower_rect));
    let col = exposed_x - lower_rect.content_x() + 1;
    tab.get_terminal_mut(lower)
        .unwrap()
        .handle_pty_bytes(format!("\x1b[1;{col}HEXPOSED\x1b[2;{}H🇺🇸!", col - 1).into_bytes());

    let mapping = SessionMigrationMap {
        panes: vec![(lower, lower), (pinned, pinned)],
        tabs: vec![(tab_id, tab_id)],
    };
    let snapshot = tab.provisional_snapshot(lower, &mapping, size).unwrap();
    let frame = decode(&snapshot).unwrap();
    assert!(frame.geometry().unwrap().pane_at(0, y).unwrap().focused());
    let mut cells = vec![WireCell::BLANK; size.rows * size.cols];
    frame.apply(&mut cells, size.cols, size.rows);
    let start = usize::from(y) * size.cols;
    let text: String = cells[start..start + 7]
        .iter()
        .map(WireCell::character)
        .collect();
    assert_eq!(text, "EXPOSED");
    let cropped = &cells[start + size.cols..][..2];
    assert_eq!((cropped[0].character(), cropped[1].character()), (' ', '!'));
    assert!(!cropped[0].is_group_continuation());
}

#[test]
fn native_update_provisional_frame_preserves_theme_background() {
    let mut screen = create_fixed_size_screen();
    let tab_id = TabId::new(0);
    let pane = PaneId::Terminal(TerminalId::new(1));
    new_tab(&mut screen, 1, tab_id);
    let tab = screen.core.tabs.get_mut(&tab_id).unwrap();
    let theme = terminal_block(30);
    let (r, g, b) = theme.background;
    tab.update_terminal_theme(Some(theme), None);
    let terminal = tab.get_terminal_mut(pane).unwrap();
    terminal.handle_pty_bytes(format!("D\x1b[48;2;{r};{g};{b}mE").into_bytes());
    terminal.set_provisional_text_budget(Some(provisional_test_budget()));

    let mapping = SessionMigrationMap {
        panes: vec![(pane, pane)],
        tabs: vec![(tab_id, tab_id)],
    };
    let size = Size { cols: 10, rows: 6 };
    let default_background = WireColor::Rgb(r, g, b);
    let assert_backgrounds = |tab: &Tab| {
        let snapshot = tab.provisional_snapshot(pane, &mapping, size).unwrap();
        let frame = decode(&snapshot).unwrap();
        let mut cells = vec![WireCell::BLANK; size.rows * size.cols];
        frame.apply(&mut cells, size.cols, size.rows);
        let default = cells.iter().find(|cell| cell.character() == 'D').unwrap();
        let explicit = cells.iter().find(|cell| cell.character() == 'E').unwrap();
        assert_eq!(WireColor::unpack(default.bg), WireColor::Rgb(r, g, b));
        assert_eq!(explicit.bg, default.bg);
        assert_ne!(default.attrs & ATTR_THEME_BACKGROUND, 0);
        assert_eq!(explicit.attrs & ATTR_THEME_BACKGROUND, 0);
        // The pane's frame and any region without saved text have the theme's color too.
        assert!(cells
            .iter()
            .all(|cell| WireColor::unpack(cell.bg) == WireColor::Rgb(r, g, b)));
    };
    assert_backgrounds(tab);
    tab.get_terminal_mut(pane)
        .unwrap()
        .handle_pty_bytes(b"\x1b[?2026h\x1b[HUNFINISHED".to_vec());
    assert!(tab.get_pane_with_id(pane).unwrap().is_mid_frame());
    assert_backgrounds(tab);

    // A plugin pane's blank rows have the color that its own frame will have.
    let plugin = PaneId::Plugin(crate::PluginId::new(70));
    let plugin_theme = terminal_block(200);
    tab.update_terminal_theme(Some(theme), Some(plugin_theme));
    add_pane_to_tab(&mut screen, tab_id, plugin, false);
    let tab = &screen.core.tabs[&tab_id];
    let mapping = SessionMigrationMap {
        panes: vec![(pane, pane), (plugin, plugin)],
        tabs: vec![(tab_id, tab_id)],
    };
    let size = tab.get_display_area();
    let snapshot = tab.provisional_snapshot(pane, &mapping, size).unwrap();
    let mut cells = vec![WireCell::BLANK; size.rows * size.cols];
    decode(&snapshot)
        .unwrap()
        .apply(&mut cells, size.cols, size.rows);
    let (r, g, b) = plugin_theme.background;
    for (id, expected) in [
        (pane, default_background),
        (plugin, WireColor::Rgb(r, g, b)),
    ] {
        let geom = tab.get_pane_with_id(id).unwrap().position_and_size();
        let cell = cells[(geom.y + 2) * size.cols + geom.x + 2];
        assert_eq!(WireColor::unpack(cell.bg), expected, "{id:?}");
    }
}

#[test]
fn native_update_provisional_frame_clips_wide_cells_under_borderless_panes() {
    use yinz_types::geometry::{FloatingPaneCoordinates, PercentOrFixed::Fixed};

    let mut screen = create_fixed_size_screen();
    let tab_id = TabId::new(0);
    let lower = PaneId::Terminal(TerminalId::new(1));
    let upper = PaneId::Terminal(TerminalId::new(2));
    new_tab(&mut screen, 1, tab_id);
    new_tab(&mut screen, 2, TabId::new(1));
    let pane = screen
        .core
        .tabs
        .get_mut(&TabId::new(1))
        .unwrap()
        .extract_warp_panes(&[upper])
        .pop()
        .unwrap();
    let tab = screen.core.tabs.get_mut(&tab_id).unwrap();
    let pane_below = tab.get_pane_with_id_mut(lower).unwrap();
    let geom = pane_below.render_geom();
    let inset = pane_below.get_content_offset();
    let (x, y) = (geom.x + inset.left, geom.y + inset.top);
    pane_below
        .terminal_mut()
        .unwrap()
        .handle_pty_bytes("界LOWER".as_bytes().to_vec());
    let mut mapping = SessionMigrationMap {
        panes: vec![(lower, lower)],
        tabs: vec![(tab_id, tab_id)],
    };
    let size = Size { cols: 30, rows: 12 };
    let cells = |tab: &Tab, mapping: &SessionMigrationMap| {
        let frame = tab.provisional_snapshot(lower, mapping, size).unwrap();
        let mut cells = vec![WireCell::BLANK; size.rows * size.cols];
        decode(&frame)
            .unwrap()
            .apply(&mut cells, size.cols, size.rows);
        cells
    };
    let head = y * size.cols + x;
    let before = cells(tab, &mapping);
    assert_eq!((before[head].character(), before[head].width), ('界', 2));
    tab.add_floating_pane(
        pane,
        upper,
        Some(FloatingPaneCoordinates {
            x: Some(Fixed(x + 1)),
            y: Some(Fixed(y)),
            width: Some(Fixed(10)),
            height: Some(Fixed(5)),
            borderless: Some(true),
            ..Default::default()
        }),
        true,
        Some(ClientId::new(1)),
    )
    .unwrap();
    tab.show_floating_panes();
    tab.get_pane_with_id_mut(upper)
        .unwrap()
        .terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"UPPER".to_vec());
    mapping.panes.push((upper, upper));
    let after = cells(tab, &mapping);
    assert_eq!((after[head].character(), after[head].width), (' ', 1));
    assert_eq!(
        (after[head + 1].character(), after[head + 1].width),
        ('U', 1)
    );
}
