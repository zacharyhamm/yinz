//! Native frames after scrolls, targeted repaints and clears reconstruct what a fresh viewer
//! would see, whether or not a frame moved rows.
use super::*;
use yinz_terminal::output::NativeRenderState;
use yinz_types::render_negotiation as caps;
use yinz_types::structured_render::{decode, WireCell};

const SIZE: Size = Size { rows: 10, cols: 30 };

fn shifting() -> NativeRenderState {
    let mut state = NativeRenderState::default();
    state.agreement.features |= caps::SHIFTS;
    state
}

/// Applies frames the way a native reader does.
struct Viewer {
    cells: Vec<WireCell>,
}

struct Applied {
    shifted: bool,
    cleared: bool,
}

impl Viewer {
    fn new() -> Self {
        Self {
            cells: vec![WireCell::BLANK; SIZE.cols * SIZE.rows],
        }
    }

    fn apply(&mut self, bytes: &[u8]) -> Applied {
        let frame = decode(bytes).unwrap();
        let cleared = frame.header().full_repaint() || frame.header().clear();
        if cleared {
            self.cells.fill(WireCell::BLANK);
        }
        let shifts = frame.shifts().entries;
        assert!(
            shifts.is_empty() || !cleared,
            "a baseline frame never shifts"
        );
        for entry in &shifts {
            entry.apply(&mut self.cells, SIZE.cols, SIZE.rows);
        }
        frame.apply(&mut self.cells, SIZE.cols, SIZE.rows);
        Applied {
            shifted: !shifts.is_empty(),
            cleared,
        }
    }

    fn text(&self) -> Vec<String> {
        self.cells
            .chunks(SIZE.cols)
            .map(|row| row.iter().map(|cell| cell.character()).collect())
            .collect()
    }
}

fn pass(
    tab: &mut Tab,
    states: &mut HashMap<ClientId, NativeRenderState>,
    pane_change_client: Option<ClientId>,
) -> HashMap<ClientId, Vec<u8>> {
    let mut output = Output::default();
    output.pane_change_client = pane_change_client;
    tab.render(&mut output, None).unwrap();
    let sizes = states.keys().map(|client| (*client, SIZE)).collect();
    output.serialize_native(states, &sizes, &HashMap::new())
}

/// What a newly attached viewer of `client` would reconstruct now.
fn fresh(tab: &mut Tab, client: ClientId) -> Vec<WireCell> {
    tab.request_client_repaint(client, true);
    let mut states = HashMap::from([(client, shifting())]);
    let frames = pass(tab, &mut states, None);
    let mut viewer = Viewer::new();
    assert!(viewer.apply(&frames[&client]).cleared);
    viewer.cells
}

fn scrolling_tab() -> (Tab, crate::TerminalId) {
    let terminal = crate::TerminalId::new(1);
    let mut tab = create_new_tab(SIZE, ModeInfo::default());
    let lines: Vec<String> = (0..12).map(|n| format!("line {n}")).collect();
    tab.handle_pty_bytes(terminal, lines.join("\r\n").into_bytes())
        .unwrap();
    (tab, terminal)
}

#[test]
fn native_shift_tab_scroll_reconstructs_like_a_fresh_attach() {
    let client = ClientId::new(1);
    let (mut tab, terminal) = scrolling_tab();
    let mut states = HashMap::from([(client, shifting())]);
    let mut viewer = Viewer::new();
    tab.request_client_repaint(client, true);
    assert!(
        viewer
            .apply(&pass(&mut tab, &mut states, None)[&client])
            .cleared
    );
    for batch in [
        "\r\nmore 1",
        "\r\nmore 2\r\nmore 3",
        "\r\nmore 4\x1b[1;1Hedited",
    ] {
        tab.handle_pty_bytes(terminal, batch.as_bytes().to_vec())
            .unwrap();
        let applied = viewer.apply(&pass(&mut tab, &mut states, None)[&client]);
        assert!(applied.shifted, "{batch:?} should move rows");
    }
    let text = viewer.text().join("\n");
    assert!(text.contains("more 3") && text.contains("edited"), "{text}");
    assert_eq!(viewer.cells, fresh(&mut tab, client));
}

#[test]
fn native_shift_targeted_repaint_combines_with_the_normal_pass_shift() {
    let (a, b) = (ClientId::new(1), ClientId::new(2));
    let (mut tab, terminal) = scrolling_tab();
    tab.add_client(b, None).unwrap();
    let mut states = HashMap::from([(a, shifting()), (b, shifting())]);
    let mut viewers = HashMap::from([(a, Viewer::new()), (b, Viewer::new())]);
    tab.request_client_repaint(a, true);
    tab.request_client_repaint(b, true);
    let frames = pass(&mut tab, &mut states, None);
    for client in [a, b] {
        viewers.get_mut(&client).unwrap().apply(&frames[&client]);
    }
    // B asks for a repaint without a clear in the same pass that scrolls the pane.
    tab.handle_pty_bytes(terminal, b"\r\nafter 1\r\nafter 2".to_vec())
        .unwrap();
    tab.request_client_repaint(b, false);
    let frames = pass(&mut tab, &mut states, Some(a));
    assert!(viewers.get_mut(&a).unwrap().apply(&frames[&a]).shifted);
    let applied = viewers.get_mut(&b).unwrap().apply(&frames[&b]);
    assert!(!applied.cleared);
    let expected = fresh(&mut tab, a);
    assert_eq!(viewers[&a].cells, expected);
    assert_eq!(viewers[&b].cells, expected);
}

#[test]
fn native_shift_replay_for_the_followed_client_resends_every_row() {
    let (a, b) = (ClientId::new(1), ClientId::new(2));
    let (mut tab, terminal) = scrolling_tab();
    tab.add_client(b, None).unwrap();
    let mut states = HashMap::from([(a, shifting()), (b, shifting())]);
    tab.request_client_repaint(a, true);
    tab.request_client_repaint(b, true);
    pass(&mut tab, &mut states, Some(a));
    tab.handle_pty_bytes(terminal, b"\r\nreplayed".to_vec())
        .unwrap();
    // B's targeted pass runs after A's shifted render; A's replay metadata must survive it.
    tab.request_client_repaint(b, false);
    let frames = pass(&mut tab, &mut states, Some(a));
    assert!(decode(&frames[&a]).unwrap().shifts().entries.len() == 1);
    let pane = PaneId::Terminal(terminal);
    tab.get_pane_with_id_mut(pane)
        .unwrap()
        .prepare_content_replay(a);
    let mut output = Output::default();
    tab.render_panes(&mut output, Some(a)).unwrap();
    // A watcher never saw the shift, so the replay carries every pane row.
    let mut replay = HashMap::from([(a, NativeRenderState::default())]);
    let frame = output.serialize_native(&mut replay, &HashMap::from([(a, SIZE)]), &HashMap::new());
    let frame = decode(&frame[&a]).unwrap();
    let content = tab.get_pane_with_id(pane).unwrap();
    let (top, rows) = (content.get_content_y(), content.get_content_rows());
    let mut ys: Vec<u16> = frame.rows().map(|(row, _)| row.y).collect();
    ys.sort_unstable();
    ys.dedup();
    for y in top..top + rows {
        assert!(ys.contains(&(y as u16)), "replay misses row {y}: {ys:?}");
    }
}

#[test]
fn native_shift_clear_before_rendering_repaints_every_visible_row() {
    let client = ClientId::new(1);
    let (mut tab, terminal) = scrolling_tab();
    let mut states = HashMap::from([(client, shifting())]);
    let mut viewer = Viewer::new();
    tab.request_client_repaint(client, true);
    viewer.apply(&pass(&mut tab, &mut states, None)[&client]);
    // Only one row is dirty, so nothing but the clear handling can supply the others.
    tab.handle_pty_bytes(terminal, b" edit".to_vec()).unwrap();
    tab.set_should_clear_display_before_rendering();
    let applied = viewer.apply(&pass(&mut tab, &mut states, None)[&client]);
    assert!(applied.cleared && !applied.shifted);
    assert_eq!(viewer.cells, fresh(&mut tab, client));
}
