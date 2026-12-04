use super::*;
use yinz_tab::tab::Tab;
use yinz_terminal::panes::grid::ProvisionalTextBudget;
use yinz_types::{
    session_migration::SessionMigrationMap,
    structured_render::{decode, WireCell, ATTR_BOLD},
};

#[test]
fn native_update_provisional_frame_isolation() {
    let source = PaneId::Terminal(TerminalId::new(1));
    let migrated = PaneId::Terminal(TerminalId::new(2));
    let tab_id = TabId::new(1);
    let mut screen = create_fixed_size_screen();
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, tab_id);
    let saved = {
        let tab = screen.core.tabs.get_mut(&TabId::new(0)).unwrap();
        let pane = tab.get_pane_with_id_mut(source).unwrap();
        pane.terminal_mut()
            .unwrap()
            .handle_pty_bytes("\x1b[1mPRE-界-END".as_bytes().to_vec());
        pane.terminal().unwrap().migration_state().unwrap()
    };
    let tab = screen.core.tabs.get_mut(&tab_id).unwrap();
    let pane = tab.get_pane_with_id_mut(migrated).unwrap();
    let terminal = pane.terminal_mut().unwrap();
    terminal.restore_migration_state(saved).unwrap();
    terminal.set_provisional_text_budget(Some(ProvisionalTextBudget::default()));
    // No paint between restoration and the first begin. The second begin must
    // keep the completed text from the first while pending terminal work stays queued.
    pane.terminal_mut().unwrap().handle_pty_bytes(
        b"\x1b[?2026h\x1b[HUNFINISHED\x1b[?2026h\x1b]52;c;c2F2ZWQ=\x07\x1b[14t".to_vec(),
    );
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
    let pane = tab.get_pane_with_id_mut(migrated).unwrap();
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

    let pane = tab.get_pane_with_id_mut(migrated).unwrap();
    pane.terminal_mut()
        .unwrap()
        .set_provisional_text_budget(None);
    pane.terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"\x1b[?2026h".to_vec());
    pane.terminal_mut()
        .unwrap()
        .set_provisional_text_budget(Some(ProvisionalTextBudget::default()));
    let result = tab.provisional_snapshot(migrated, &mapping, size);
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("completed text is unavailable"));
}
