//! Files and scrollback editors get everything a pane has printed, also while somebody reads
//! further up and the pane holds back what its program prints.
use super::*;
use crate::pty::{ClientTabIndexOrPaneId, PtyInstruction};

const CLIENT: ClientId = TEST_TAB_CLIENT;
const TERMINAL: TerminalId = TerminalId::new(1);
const PANE: PaneId = PaneId::Terminal(TERMINAL);

type Dumps = Arc<Mutex<HashMap<String, String>>>;

/// A tab whose pane is scrolled up by 20 rows and has output queued.
fn scrolled_tab_with_queued_output() -> (Tab, Dumps) {
    let os_api = FakeInputOutput::default();
    let mut tab =
        create_new_tab_with_os_api(Size { cols: 60, rows: 12 }, ModeInfo::default(), &os_api);
    let lines: String = (0..50).map(|line| format!("line {line}\r\n")).collect();
    tab.handle_pty_bytes(TERMINAL, lines.into_bytes()).unwrap();
    tab.get_terminal_mut(PANE).unwrap().scroll_up(20);
    for output in ["queued \x1b[3", "4mlast\x1b[m\r\n"] {
        tab.handle_pty_bytes(TERMINAL, output.as_bytes().to_vec())
            .unwrap();
    }
    assert!(tab.terminal_output_paused(PANE));
    (tab, os_api.file_dumps.clone())
}

#[test]
fn a_dump_file_of_a_scrolled_pane_has_its_queued_output() {
    type Dump = fn(&mut Tab, Option<String>, bool) -> Result<()>;
    let dumps: [(Dump, &str); 4] = [
        (
            |tab, file, full| tab.dump_terminal_screen(file, PANE, full),
            "queued last\n",
        ),
        (
            |tab, file, full| tab.dump_active_terminal_screen(file, CLIENT, full),
            "queued last\n",
        ),
        (
            |tab, file, full| tab.dump_with_ansi_terminal_screen(file, PANE, full),
            "queued \x1b[34m",
        ),
        (
            |tab, file, full| tab.dump_with_ansi_active_terminal_screen(file, CLIENT, full),
            "queued \x1b[34m",
        ),
    ];
    for (dump, queued) in dumps {
        let (mut tab, files) = scrolled_tab_with_queued_output();
        for (file, full) in [("viewport", false), ("full", true)] {
            dump(&mut tab, Some(file.to_owned()), full).unwrap();
        }
        let files = files.lock().unwrap();
        assert!(files["full"].contains("line 49\n"));
        assert!(files["full"].contains(queued), "{:?}", files["full"]);
        assert!(files["viewport"].contains("line 25"));
        assert!(!files["viewport"].contains("queued"));
        assert!(tab.terminal_output_paused(PANE), "the pane stays scrolled");
    }
}

/// The editor opens at the line in view, so that reading goes on there.
#[test]
fn a_scrollback_editor_of_a_scrolled_pane_has_its_queued_output() {
    type Edit = fn(&mut Tab) -> Result<()>;
    let edits: [Edit; 4] = [
        |tab| tab.edit_scrollback(CLIENT, None),
        |tab| tab.edit_scrollback_raw(CLIENT, None),
        |tab| tab.edit_scrollback_for_pane_with_id(PANE, None),
        |tab| tab.edit_scrollback_raw_for_pane_with_id(PANE, None),
    ];
    for edit in edits {
        let (mut tab, files) = scrolled_tab_with_queued_output();
        let (to_pty, from_tab): ChannelWithContext<PtyInstruction> = channels::unbounded();
        tab.senders.replace_to_pty(SenderWithContext::new(to_pty));
        edit(&mut tab).unwrap();
        let (instruction, _) = from_tab.try_recv().unwrap();
        let PtyInstruction::OpenInPlaceEditor(file, Some(line), target, _) = instruction else {
            panic!("unexpected instruction");
        };
        assert!(matches!(
            target,
            ClientTabIndexOrPaneId::ClientId(CLIENT) | ClientTabIndexOrPaneId::PaneId(PANE)
        ));
        let files = files.lock().unwrap();
        let dump = &files[file.to_str().unwrap()];
        assert!(dump.contains("queued") && dump.contains("last"), "{dump}");
        // At the bottom the cursor is below line 49, in the last row of the pane.
        assert!(
            dump.lines().nth(line - 1).unwrap().contains("line 30"),
            "line {line} of {dump}"
        );
        assert!(tab.terminal_output_paused(PANE), "the pane stays scrolled");
    }
}

/// A pane that waits for the host to answer a query parses nothing meanwhile, wherever it is.
#[test]
fn a_dump_has_the_output_behind_a_query() {
    for up in [0, 20] {
        let mut tab = create_new_tab(Size { cols: 60, rows: 12 }, ModeInfo::default());
        let lines: String = (0..50).map(|line| format!("line {line}\r\n")).collect();
        tab.handle_pty_bytes(TERMINAL, lines.into_bytes()).unwrap();
        tab.handle_pty_bytes(TERMINAL, b"\x1b[14tbehind \x1b[14ttwo ".to_vec())
            .unwrap();
        assert!(tab.get_terminal(PANE).unwrap().is_forward_paused());
        tab.get_terminal_mut(PANE).unwrap().scroll_up(up);
        tab.handle_pty_bytes(TERMINAL, b"queries".to_vec()).unwrap();
        let expected = "line 49\nbehind two queries";
        for _ in 0..2 {
            let dump = tab.get_dump_terminal_screen(PANE, true).unwrap();
            assert!(dump.trim_end().ends_with(expected), "{up} up: {dump}");
        }

        for _ in 0..2 {
            assert!(tab.get_terminal(PANE).unwrap().is_forward_paused());
            tab.resume_pane_after_forward(TERMINAL, vec![]).unwrap();
            tab.scroll_active_terminal_to_bottom(CLIENT).unwrap();
        }
        assert!(!tab.get_terminal(PANE).unwrap().is_forward_paused());
        let dump = tab.get_dump_terminal_screen(PANE, false).unwrap();
        assert!(dump.trim_end().ends_with(expected), "{up} up: {dump}");
    }
}
