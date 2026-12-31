use super::*;
use yinz_types::{data::KeyWithModifier, tab_bar::TabHit};

fn remote() -> Remote {
    remote_with_prediction(None)
}

fn remote_with_prediction(setting: Option<bool>) -> Remote {
    let mut r = Remote::new(setting);
    r.panes[0].rows = 1;
    r.panes[0].flags |= yinz_types::structured_render::PANE_PLUGIN_UI;
    r.panes.push(PaneRect {
        y: 1,
        cols: COLS,
        rows: ROWS - 1,
        ..Default::default()
    });
    r.number_panes(&[7, 8]);
    r
}

fn bar(active: &str, order: &str) -> String {
    order
        .chars()
        .map(|id| {
            if active.starts_with(id) {
                "[same]"
            } else {
                " same "
            }
        })
        .collect::<String>()
        .trim_end()
        .to_owned()
}

fn frame(r: &mut Remote, active: &str, order: &str, bound: bool, ack: u64) {
    frame_with_prompt(r, active, order, bound, ack, None);
}

fn frame_with_prompt(
    r: &mut Remote,
    active: &str,
    order: &str,
    bound: bool,
    ack: u64,
    prompt: Option<&str>,
) {
    frame_with_bar(r, active, order, bound, ack, prompt, order);
}

fn frame_with_bar(
    r: &mut Remote,
    active: &str,
    order: &str,
    bound: bool,
    ack: u64,
    prompt: Option<&str>,
    painted_order: &str,
) {
    // Compact fixtures end in a server-identified status pane.
    let non_navigation_plugins = r
        .grids
        .as_ref()
        .unwrap()
        .panes
        .last()
        .filter(|grid| grid.bar)
        .map(|grid| grid.token)
        .into_iter()
        .collect();
    frame_with_metadata(
        r,
        active,
        order,
        bound,
        ack,
        prompt,
        (painted_order, non_navigation_plugins),
    );
}

fn frame_with_metadata(
    r: &mut Remote,
    active: &str,
    order: &str,
    bound: bool,
    ack: u64,
    prompt: Option<&str>,
    metadata: (&str, Vec<u64>),
) {
    frame_with_routing(r, active, order, (bound, false), ack, prompt, metadata);
}

fn frame_with_routing(
    r: &mut Remote,
    active: &str,
    order: &str,
    (bound, held_prefix): (bool, bool),
    ack: u64,
    prompt: Option<&str>,
    (painted_order, non_navigation_plugins): (&str, Vec<u64>),
) {
    let tiles = if painted_order.is_empty() {
        if r.panes.len() == 1 {
            "fullscreen output".to_owned()
        } else {
            format!("terminal {active}")
        }
    } else {
        bar(active, painted_order)
    };
    if let Some(grid) = r.grids.as_mut().and_then(|grids| grids.panes.first_mut())
        && grid.bar
    {
        let capacity = grid.cells.len();
        grid.cells = cells(&tiles, |_| {});
        grid.cells.resize(capacity, WireCell::BLANK);
    }
    let mut builder = r.build();
    if let Some(prompt) = prompt {
        builder.push_row(2, 0, &cells(prompt, |_| {}));
        builder.set_cursor(CursorState {
            x: prompt.len() as u16,
            y: 2,
            visible: true,
            ..Default::default()
        });
    }
    let row = format!("{tiles:<width$}", width = usize::from(COLS));
    builder.push_row(0, 0, &cells(&row, |_| {}));
    builder.push_row(1, 0, &cells(&format!("content {active}"), |_| {}));
    if ack > 0 {
        builder.push_input_ack(ack);
    }
    let mut bytes = builder.finish();
    let shortcuts = if held_prefix {
        vec![("n".parse().unwrap(), NavigationAction::PreviousTab)]
    } else if bound {
        vec![
            (
                KeyWithModifier::new(BareKey::Char('n')),
                NavigationAction::NextTab,
            ),
            (
                KeyWithModifier::new(BareKey::Char('p')),
                NavigationAction::PreviousTab,
            ),
        ]
    } else {
        vec![]
    };
    let mut navigation = Navigation {
        quic_tooltip: false,
        active: active.into(),
        order: order.chars().map(|c| c.to_string()).collect(),
        shortcuts,
        redirects: Some(if bound && !held_prefix {
            vec!["g".parse().unwrap()]
        } else {
            vec![]
        }),
        held_prefix,
        non_navigation_plugins,
        bars: vec![(
            r.grids.as_ref().unwrap().panes[0].token,
            order
                .chars()
                .enumerate()
                .filter(|(_, id)| bound && !active.starts_with(*id))
                .map(|(i, id)| TabHit {
                    row: 0,
                    columns: i * 6..i * 6 + 2,
                    target: id.to_string(),
                })
                .collect(),
        )],
    };
    if painted_order != order {
        navigation.bars.clear();
    }
    navigation.append(&mut bytes);
    let received = Instant::now() + prompt.map_or(Duration::ZERO, |_| r.latency);
    r.app.handle_frame(&bytes, || received).unwrap();
}

fn draw(r: &mut Remote) -> String {
    draw_at(r, PIXELS.unwrap())
}

fn draw_at(r: &mut Remote, size: (u32, u32)) -> String {
    draw_with_capture(r, size).0
}

fn draw_with_capture(r: &mut Remote, size: (u32, u32)) -> (String, bool) {
    let app = &mut r.app;
    let (id, captured) = if let Some(id) = app.tabs.prepare(&app.state, size, true) {
        let id = id.to_owned();
        let cell = app.cache.metrics();
        let captured = app.prepare_tab_capture(
            (u32::from(COLS) * cell.width, u32::from(ROWS) * cell.height),
            (0, 0),
            None,
        );
        (id, captured)
    } else {
        (app.tabs.preview().unwrap().to_owned(), false)
    };
    app.present_tab(TabDisplay::visible(app.tabs.preview()));
    (id, captured)
}

#[test]
fn same_size_fullscreen_exit_discards_warm_tab_pixels() {
    for still_fullscreen in [false, true] {
        let mut r = remote();
        r.app.set_background_visibility(true);
        for id in ["a", "b"] {
            frame(&mut r, id, "ab", true, 0);
            live(&mut r, id);
        }
        r.app.set_background_visibility(still_fullscreen);
        live(&mut r, "b");
        r.key('p');
        assert_eq!(draw(&mut r), if still_fullscreen { "a" } else { "b" });
    }
}

fn warm() -> Remote {
    let mut r = remote();
    for id in ["c", "b", "a"] {
        frame(&mut r, id, "abc", true, 0);
        assert_eq!(draw(&mut r), id);
    }
    r
}

fn live(r: &mut Remote, id: &str) {
    live_at(r, id, PIXELS.unwrap());
}

fn live_at(r: &mut Remote, id: &str, size: (u32, u32)) {
    assert_eq!(draw_at(r, size), id);
    assert_eq!(r.app.state.navigation().unwrap().active, id);
    let order = r.app.state.navigation().unwrap().order.concat();
    r.draws(0, &bar(id, &order));
    r.draws(1, &format!("content {id}"));
}

fn click(r: &mut Remote, column: u16) {
    let app = &mut r.app;
    let (x, y) = app.content_origin((0, 0));
    let grids = r.grids.as_ref().unwrap();
    let (width, height) = grids.metrics.cell(grids.panes[0].scale);
    app.pointer = (
        f64::from(x) + (f64::from(column) + 0.5) * f64::from(width),
        f64::from(y) + 0.5 * f64::from(height),
    );
    app.buttons.0 = true;
    for event in [MouseEventType::Press, MouseEventType::Release] {
        app.mouse(event, (false, false, false, false)).unwrap();
    }
    app.buttons.0 = false;
}

fn held_frame(r: &mut Remote, ack: u64) {
    frame_with_routing(r, "a", "abc", (true, true), ack, None, ("abc", vec![]));
}

#[test]
fn rapid_prefix_waits_for_routing_through_repaints_and_immediate_typing() {
    for repaint in [false, true] {
        let mut r = warm();
        r.sent();
        r.key('g');
        if repaint {
            frame(&mut r, "a", "abc", true, 0);
        }
        r.key('n');
        live(&mut r, "a");
        r.key('x');
        let mut sent = r.sent();
        sent.retain(|message| !message.starts_with("RenderFrameAck"));
        assert_eq!(sent.len(), 3, "{sent:?}");
        assert_eq!(r.app.connection_geometry.sent.get(), 3);
        for (message, byte) in sent.iter().zip(b"gnx") {
            assert!(message.contains(&format!("raw_bytes: [{byte}]")));
        }
        held_frame(&mut r, 1);
        live(&mut r, "a");
        frame(&mut r, "c", "abc", true, 3);
        live(&mut r, "c");
        r.key('p');
        assert_eq!(draw(&mut r), "b");
    }
}

#[test]
fn confirmed_prefix_is_consumed_once_even_on_mismatch() {
    for key in ['n', 'x'] {
        let mut r = warm();
        r.key('g');
        held_frame(&mut r, 1);
        r.key(key);
        let target = if key == 'n' { "c" } else { "a" };
        assert_eq!(draw(&mut r), target);
        frame(&mut r, "a", "abc", true, 1);
        r.key('n');
        live(&mut r, "a");
        let last = if key == 'n' { "a" } else { "b" };
        frame(&mut r, last, "abc", true, 3);
        live(&mut r, last);
        r.key('p');
        assert_eq!(draw(&mut r), if last == "a" { "c" } else { "a" });
    }
}

#[test]
fn cancelled_prefix_restores_direct_routing_only_after_covering_ack() {
    let mut r = warm();
    r.type_text("gx");
    frame(&mut r, "a", "abc", true, 1);
    r.key('n');
    live(&mut r, "a");
    frame(&mut r, "b", "abc", true, 3);
    live(&mut r, "b");
    r.key('n');
    assert_eq!(draw(&mut r), "c");
}

#[test]
fn dropped_prefix_does_not_block_shortcuts() {
    let mut r = warm();
    let sender = r.app.sender.take();
    r.key('g');
    r.app.sender = sender;
    r.key('n');
    assert_eq!(draw(&mut r), "b");
}

#[test]
fn rapid_shortcuts_ignore_background_output_and_late_acknowledgements() {
    for (second, last) in [('n', "c"), ('p', "a")] {
        let mut r = warm();
        r.key('n');
        assert_eq!(draw(&mut r), "b");
        frame(&mut r, "a", "abc", true, 0);
        assert_eq!(draw(&mut r), "b");
        r.key(second);
        assert_eq!(draw(&mut r), last);
        frame(&mut r, "b", "abc", true, 1);
        assert_eq!(draw(&mut r), last);
        frame(&mut r, last, "abc", true, 2);
        live(&mut r, last);
        r.key('n');
        frame(&mut r, last, "abc", true, 3);
        live(&mut r, last);
    }
}

#[test]
fn late_cold_tab_cannot_evict_the_pending_warm_destination() {
    // Fill the cache by tab count and by texture bytes respectively.
    for (size, visits) in [
        ((800, 600), &["c", "d", "a"][..]),
        ((4096, 3072), &["c", "a"]),
    ] {
        for draw_before_ack in [false, true] {
            let mut r = remote();
            for &id in visits {
                frame(&mut r, id, "abcd", true, 0);
                live_at(&mut r, id, size);
            }
            r.key('n');
            assert_eq!(r.app.tabs.preview(), None);
            r.key('n');
            if draw_before_ack {
                assert_eq!(draw_at(&mut r, size), "c");
            }
            frame(&mut r, "b", "abcd", true, 1);
            assert_eq!(draw_at(&mut r, size), "c");
            r.draws(1, "content b");
            frame(&mut r, "c", "abcd", true, 2);
            assert_eq!(r.app.tabs.preview(), None);
            live_at(&mut r, "c", size);
        }
    }
}

#[test]
fn reorder_and_closure_replace_the_old_third_tile_with_a_second_position_indicator() {
    for order in ["acb", "ac"] {
        check_reordered_preview(warm(), order);
        check_reordered_preview(warm_with_status_bar(), order);
    }
}

fn compact_with_status_bar() -> Remote {
    let mut r = Remote::open(None, forwarded(), caps::PANE_GRIDS | caps::COMPACT_TAB_BAR);
    r.panes[0].rows = 1;
    r.panes.push(PaneRect { y: 1, ..r.panes[0] });
    r.panes.push(PaneRect {
        y: ROWS - 1,
        ..r.panes[0]
    });
    r.number_panes(&[7, 8, 9]);
    let grids = r.grids.as_mut().unwrap();
    for i in [0, 2] {
        let grid = &mut grids.panes[i];
        grid.bar = true;
        grid.scale = TextScale::COMPACT;
        grid.size = grids.metrics.capacity(&r.panes[i], grid.scale).unwrap();
        grid.cells = cells(if i == 0 { "tabs" } else { "status" }, |_| {});
        grid.cells.resize(
            usize::from(grid.size.0) * usize::from(grid.size.1),
            WireCell::BLANK,
        );
    }
    r
}

fn warm_with_status_bar() -> Remote {
    let mut r = compact_with_status_bar();
    frame(&mut r, "c", "abc", true, 0);
    live(&mut r, "c");
    frame(&mut r, "a", "abc", true, 0);
    live(&mut r, "a");
    r
}

#[test]
fn strider_beside_a_terminal_allows_warm_shortcuts_and_clicks_only_when_identified() {
    for by_click in [false, true] {
        let mut r = compact_with_status_bar();
        r.panes[1].cols = 6;
        r.panes[1].flags |= yinz_types::structured_render::PANE_PLUGIN_UI;
        r.panes.push(PaneRect {
            x: 6,
            y: 1,
            cols: COLS - 6,
            rows: 1,
            ..Default::default()
        });
        r.grids.as_mut().unwrap().panes.push(PaneGrid {
            token: 10,
            ..Default::default()
        });

        // Status alone leaves the browser ambiguous on an older peer.
        frame(&mut r, "b", "ab", true, 0);
        assert!(!draw_with_capture(&mut r, PIXELS.unwrap()).1);
        frame_with_metadata(&mut r, "b", "ab", true, 0, None, ("ab", vec![8, 9]));
        assert!(draw_with_capture(&mut r, PIXELS.unwrap()).1);

        r.panes.pop();
        r.grids.as_mut().unwrap().panes.pop();
        r.panes[1] = PaneRect { y: 1, ..r.panes[0] };
        r.grids.as_mut().unwrap().panes[1].token = 11;
        frame(&mut r, "a", "ab", true, 0);
        live(&mut r, "a");
        if by_click {
            click(&mut r, 6);
        } else {
            r.key('n');
        }
        assert_eq!(draw(&mut r), "b");
        assert_eq!(r.app.state.navigation().unwrap().active, "a");
    }
}

#[test]
fn floating_strider_allows_first_capture_and_refresh_before_return() {
    use yinz_types::structured_render::{PANE_FLOATING, PANE_PLUGIN_UI, PANE_UNDER_FLOATING};

    for existing in [false, true] {
        for by_click in [false, true] {
            let mut r = compact_with_status_bar();
            r.panes[1].rows = ROWS - 2;
            if existing {
                frame(&mut r, "b", "ab", true, 0);
                assert!(draw_with_capture(&mut r, PIXELS.unwrap()).1);
            }
            let browser = |r: &mut Remote, ack| {
                r.panes[1].flags |= PANE_UNDER_FLOATING;
                r.panes.push(PaneRect {
                    y: 2,
                    cols: 8,
                    rows: 1,
                    flags: PANE_FLOATING | PANE_PLUGIN_UI,
                    ..Default::default()
                });
                r.grids.as_mut().unwrap().panes.push(PaneGrid {
                    token: 10,
                    ..Default::default()
                });
                frame_with_metadata(
                    r,
                    "b",
                    "ab",
                    false,
                    ack,
                    Some("browser"),
                    ("ab", vec![9, 10]),
                );
                r.draws(2, "browser");
                assert_eq!(draw_with_capture(r, PIXELS.unwrap()), ("b".into(), true));
            };
            browser(&mut r, 0);
            r.panes.pop();
            r.panes[1].flags &= !PANE_UNDER_FLOATING;
            r.grids.as_mut().unwrap().panes.pop();
            frame_with_prompt(&mut r, "a", "ab", true, 0, Some("       "));
            live(&mut r, "a");
            if by_click {
                click(&mut r, 6);
            } else {
                r.key('n');
            }
            assert_eq!(draw(&mut r), "b");
            assert_eq!(r.app.state.navigation().unwrap().active, "a");
            browser(&mut r, 1);
            assert_eq!(r.app.tabs.preview(), None);
            live(&mut r, "b");
        }
    }
}

#[test]
fn valid_hits_do_not_identify_another_compact_bar() {
    let mut r = compact_with_status_bar();
    frame_with_metadata(&mut r, "c", "ac", true, 0, None, ("ac", vec![]));
    assert!(!draw_with_capture(&mut r, PIXELS.unwrap()).1);
    frame_with_metadata(&mut r, "c", "ac", true, 0, None, ("ac", vec![9]));
    assert!(draw_with_capture(&mut r, PIXELS.unwrap()).1);
}

#[test]
fn compact_bar_hit_gap_preserves_only_the_validated_indicator() {
    let mut r = compact_with_status_bar();
    for id in ["a", "c"] {
        frame(&mut r, id, "abcd", true, 0);
        live(&mut r, id);
    }
    click(&mut r, 0);
    assert_eq!(r.app.tabs.preview(), Some("a"));
    // D closed, but the plugin still paints four tiles and has no valid hits.
    frame_with_bar(&mut r, "c", "abc", true, 0, None, "abcd");
    for _ in 0..2 {
        assert!(draw_with_capture(&mut r, PIXELS.unwrap()).1);
        r.draws(0, &bar("c", "abcd"));
        assert_eq!(r.app.tabs.preview(), None);
        let mut copied = None;
        r.app.tabs.copy_tab(
            r.app.tabs.preview(),
            Some("c"),
            &r.app.paints,
            |id, rects| {
                copied = Some((id.to_owned(), rects.len()));
            },
        );
        assert_eq!(copied, Some(("c".into(), 0)));
    }
    click(&mut r, 0);
    assert_eq!(r.app.tabs.preview(), None);
    frame(&mut r, "a", "abc", true, 0);
    live(&mut r, "a");
    click(&mut r, 12);
    assert_eq!(r.app.tabs.preview(), Some("c"));
    let mut copied = None;
    r.app.tabs.copy_tab(
        r.app.tabs.preview(),
        Some("a"),
        &r.app.paints,
        |id, rects| {
            assert_eq!(rects.len(), 4);
            assert_eq!(rects[3].color, r.app.paints.foreground);
            copied = Some(id.to_owned());
        },
    );
    assert_eq!(copied.as_deref(), Some("c"));
    // Close B before returning to C. The second mark must replace the third.
    check_reordered_preview(r, "ac");
}

fn fullscreen(r: &mut Remote, ack: u64) {
    r.panes = vec![PaneRect {
        cols: COLS,
        rows: ROWS,
        ..Default::default()
    }];
    r.grids.as_mut().unwrap().panes = vec![PaneGrid {
        token: 8,
        ..Default::default()
    }];
    frame_with_bar(r, "c", "ac", true, ack, None, "");
    r.draws(0, "fullscreen output");
}

fn status_only() -> Remote {
    let mut r = compact_with_status_bar();
    r.panes.remove(0);
    r.grids.as_mut().unwrap().panes.remove(0);
    r.panes[0].y = 0;
    r.panes[0].rows = ROWS - 1;
    r
}

#[test]
fn status_only_return_from_fullscreen_refreshes_the_shortcut_preview() {
    for token in [9, 10] {
        let mut r = status_only();
        let panes = r.panes.clone();
        let grids = r.grids.clone();
        frame_with_bar(&mut r, "c", "ac", true, 0, None, "");
        assert!(draw_with_capture(&mut r, PIXELS.unwrap()).1);
        fullscreen(&mut r, 0);
        assert!(draw_with_capture(&mut r, PIXELS.unwrap()).1);

        r.panes = panes;
        r.grids = grids;
        r.grids.as_mut().unwrap().panes[1].token = token;
        frame_with_bar(&mut r, "c", "ac", true, 0, None, "");
        assert!(draw_with_capture(&mut r, PIXELS.unwrap()).1);
        r.draws(1, "content c");
        frame_with_bar(&mut r, "a", "ac", true, 0, None, "");
        assert_eq!(draw(&mut r), "a");
        r.key('n');
        assert_eq!(draw(&mut r), "c");
        assert!(r.app.tabs.indicator("c", &r.app.paints).is_empty());
        frame_with_bar(&mut r, "c", "ac", true, 1, None, "");
        assert_eq!(r.app.tabs.preview(), None);
        assert_eq!(draw(&mut r), "c");
        r.draws(1, "content c");
    }
}

#[test]
fn first_fullscreen_status_only_return_requires_the_current_status_token() {
    for status in [None, Some(9), Some(10)] {
        let mut r = status_only();
        let panes = r.panes.clone();
        let grids = r.grids.clone();
        fullscreen(&mut r, 0);
        assert!(draw_with_capture(&mut r, PIXELS.unwrap()).1);

        r.panes = panes;
        r.grids = grids;
        r.grids.as_mut().unwrap().panes[1].token = 10;
        let identified = status == Some(10);
        for _ in 0..2 {
            frame_with_metadata(
                &mut r,
                "c",
                "ac",
                true,
                0,
                None,
                ("", status.into_iter().collect()),
            );
            assert_eq!(draw_with_capture(&mut r, PIXELS.unwrap()).1, identified);
            r.draws(1, "content c");
        }
        frame_with_bar(&mut r, "a", "ac", true, 0, None, "");
        assert_eq!(draw(&mut r), "a");
        r.key('n');
        assert_eq!(draw(&mut r), if identified { "c" } else { "a" });
        assert!(r.app.tabs.indicator("c", &r.app.paints).is_empty());
        frame_with_metadata(&mut r, "c", "ac", true, 1, None, ("", vec![10]));
        assert_eq!(r.app.tabs.preview(), None);
        assert!(draw_with_capture(&mut r, PIXELS.unwrap()).1);
        r.draws(1, "content c");
    }
}

#[test]
fn first_fullscreen_capture_waits_for_valid_bar_hits_on_return() {
    for token in [7, 10] {
        let mut r = compact_with_status_bar();
        let panes = r.panes.clone();
        let grids = r.grids.clone();
        fullscreen(&mut r, 0);
        for _ in 0..2 {
            assert!(draw_with_capture(&mut r, PIXELS.unwrap()).1);
        }

        r.panes = panes;
        r.grids = grids;
        r.grids.as_mut().unwrap().panes[0].token = token;
        for _ in 0..2 {
            frame_with_metadata(&mut r, "c", "ac", true, 0, None, ("abc", vec![9]));
            assert!(!draw_with_capture(&mut r, PIXELS.unwrap()).1);
            r.draws(0, &bar("c", "abc"));
        }
        frame(&mut r, "a", "ac", true, 0);
        live(&mut r, "a");
        r.key('n');
        assert_eq!(r.app.tabs.preview(), None);
        live(&mut r, "a");

        frame(&mut r, "c", "ac", true, 1);
        assert!(draw_with_capture(&mut r, PIXELS.unwrap()).1);
        live(&mut r, "c");
        frame(&mut r, "a", "ac", true, 1);
        live(&mut r, "a");
        r.key('n');
        assert_eq!(draw(&mut r), "c");
        frame(&mut r, "c", "ac", true, 2);
        assert_eq!(r.app.tabs.preview(), None);
        live(&mut r, "c");
    }
}

#[test]
fn first_capture_after_eviction_or_resize_requires_valid_bar_hits() {
    for (evict, via_fullscreen) in [(true, false), (false, false), (true, true), (false, true)] {
        let mut r = status_only();
        frame_with_bar(&mut r, "c", "abcd", true, 0, None, "");
        assert!(draw_with_capture(&mut r, PIXELS.unwrap()).1);
        if evict {
            for id in ["a", "b", "d"] {
                frame_with_bar(&mut r, id, "abcd", true, 0, None, "");
                assert_eq!(draw(&mut r), id);
            }
        }
        let size = if evict { PIXELS.unwrap() } else { (800, 600) };
        if via_fullscreen {
            fullscreen(&mut r, 0);
            assert!(draw_with_capture(&mut r, size).1);
        }

        let compact = compact_with_status_bar();
        r.panes = compact.panes;
        r.grids = compact.grids;
        frame_with_bar(&mut r, "c", "ac", true, 0, None, "abc");
        assert!(!draw_with_capture(&mut r, size).1);
        frame(&mut r, "a", "ac", true, 0);
        live_at(&mut r, "a", size);
        r.key('n');
        assert_eq!(r.app.tabs.preview(), None);
        live_at(&mut r, "a", size);
        frame(&mut r, "c", "ac", true, 1);
        assert!(draw_with_capture(&mut r, size).1);
        frame(&mut r, "a", "ac", true, 1);
        live_at(&mut r, "a", size);
        r.key('n');
        assert_eq!(draw_at(&mut r, size), "c");
    }
}

#[test]
fn fullscreen_refresh_replaces_the_bar_and_requires_valid_hits_on_return() {
    let mut r = compact_with_status_bar();
    for id in ["a", "c"] {
        frame(&mut r, id, "ac", true, 0);
        live(&mut r, id);
    }
    let panes = r.panes.clone();
    let grids = r.grids.clone();
    fullscreen(&mut r, 0);
    assert_eq!(
        draw_with_capture(&mut r, PIXELS.unwrap()),
        ("c".into(), true)
    );
    r.panes.clone_from(&panes);
    r.grids.clone_from(&grids);
    frame(&mut r, "a", "ac", true, 0);
    live(&mut r, "a");
    r.key('n');
    assert_eq!(draw(&mut r), "c");
    assert!(r.app.tabs.indicator("c", &r.app.paints).is_empty());
    fullscreen(&mut r, 1);
    assert_eq!(r.app.tabs.preview(), None);
    assert_eq!(draw(&mut r), "c");

    // Both compact panes return, but the replacement still paints closed B.
    r.panes = panes;
    r.grids = grids;
    r.grids.as_mut().unwrap().panes[0].token = 10;
    frame_with_bar(&mut r, "c", "ac", true, 1, None, "abc");
    assert!(!draw_with_capture(&mut r, PIXELS.unwrap()).1);
    frame(&mut r, "a", "ac", true, 1);
    live(&mut r, "a");
    r.key('n');
    assert_eq!(r.app.tabs.preview(), None);
    frame(&mut r, "c", "ac", true, 2);
    assert!(draw_with_capture(&mut r, PIXELS.unwrap()).1);
    live(&mut r, "c");
}

#[test]
fn closing_a_terminal_retires_the_split_before_the_next_draw() {
    for (toast, redraw) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut r = remote();
        let expanded = r.panes[1];
        r.panes[1].rows = 1;
        r.panes.push(PaneRect {
            y: 2,
            rows: 1,
            ..expanded
        });
        r.grids.as_mut().unwrap().panes.push(PaneGrid {
            token: 9,
            ..Default::default()
        });
        frame_with_prompt(&mut r, "b", "ab", true, 0, Some("closing pane"));
        assert!(draw_with_capture(&mut r, PIXELS.unwrap()).1);
        r.draws(2, "closing pane");

        r.panes.pop();
        r.grids.as_mut().unwrap().panes.pop();
        r.panes[1] = expanded;
        if toast {
            r.panes.push(PaneRect {
                y: 2,
                rows: 1,
                flags: PANE_POPUP,
                ..expanded
            });
            r.grids.as_mut().unwrap().panes.push(PaneGrid::default());
            frame_with_prompt(&mut r, "b", "ab", true, 0, Some("toast       "));
            assert_eq!(overlay_draw(&mut r), None);
            r.panes.pop();
            r.grids.as_mut().unwrap().panes.pop();
        }
        if !toast || redraw {
            frame_with_prompt(&mut r, "b", "ab", true, 0, Some("expanded    "));
        }
        if redraw {
            assert!(draw_with_capture(&mut r, PIXELS.unwrap()).1);
            r.draws(2, "expanded");
        }
        frame(&mut r, "a", "ab", true, 0);
        live(&mut r, "a");
        r.key('n');
        assert_eq!(r.app.tabs.preview(), redraw.then_some("b"));
        assert_eq!(draw(&mut r), if redraw { "b" } else { "a" });
        frame_with_prompt(&mut r, "b", "ab", true, 1, Some("expanded    "));
        live(&mut r, "b");
        r.draws(2, "expanded");
    }
}

#[test]
fn skipped_draw_checks_content_geometry_independently_of_tokens() {
    use yinz_types::structured_render::PANE_FLOATING;

    for (floating, moved) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut r = remote();
        if !floating {
            r.panes[1].cols = 12;
        }
        r.panes.push(PaneRect {
            x: 12,
            cols: if floating { 10 } else { COLS - 12 },
            flags: if floating { PANE_FLOATING } else { 0 },
            ..r.panes[1]
        });
        r.grids.as_mut().unwrap().panes.push(PaneGrid {
            token: 9,
            ..Default::default()
        });
        frame(&mut r, "b", "ab", true, 0);
        live(&mut r, "b");
        r.grids.as_mut().unwrap().panes[2].token = 10;
        if moved {
            r.panes[2].x += 1;
            if !floating {
                r.panes[1].cols += 1;
                r.panes[2].cols -= 1;
            }
        }
        frame(&mut r, "b", "ab", true, 0);
        frame(&mut r, "a", "ab", true, 0);
        live(&mut r, "a");
        r.key('n');
        assert_eq!(draw(&mut r), if moved { "a" } else { "b" });
    }
}

#[test]
fn returning_after_bar_removal_uses_only_the_new_layout() {
    for status in [false, true] {
        for clean in [false, true] {
            let mut r = compact_with_status_bar();
            if !status {
                r.grids.as_mut().unwrap().panes[2] = PaneGrid {
                    token: 9,
                    ..Default::default()
                };
            }
            frame(&mut r, "b", "ab", true, 0);
            assert!(draw_with_capture(&mut r, PIXELS.unwrap()).1);
            let panes = r.panes.clone();
            let grids = r.grids.clone();

            // Close the plugin, expanding the first terminal into its row.
            r.panes.remove(0);
            r.grids.as_mut().unwrap().panes.remove(0);
            r.panes[0].y = 0;
            r.panes[0].rows += 1;
            frame_with_bar(&mut r, "b", "ab", true, 0, None, "");
            r.draws(0, "terminal b");
            if clean {
                assert!(draw_with_capture(&mut r, PIXELS.unwrap()).1);
            } else {
                assert!(r
                    .app
                    .tabs
                    .prepare(&r.app.state, PIXELS.unwrap(), false)
                    .is_none());
            }

            r.panes = panes;
            r.grids = grids;
            // Reorder so a surviving obsolete bar would also draw a mask.
            frame(&mut r, "a", "ba", true, 0);
            live(&mut r, "a");
            r.key('n');
            assert_eq!(r.app.tabs.preview(), clean.then_some("b"));
            assert_eq!(draw(&mut r), if clean { "b" } else { "a" });
            assert!(r.app.tabs.indicator("b", &r.app.paints).is_empty());
        }
    }
}

#[test]
fn revisit_without_hits_keeps_the_validated_snapshot_only_for_compatible_content() {
    for (mut r, replace, resize_terminal) in [
        (warm(), true, false),
        (warm(), false, false),
        (warm(), false, true),
        (warm_with_status_bar(), true, false),
    ] {
        frame(&mut r, "a", "ac", true, 0);
        live(&mut r, "a");
        let original = r.panes.clone();
        if replace {
            r.grids.as_mut().unwrap().panes[0].token = 10;
        } else if resize_terminal {
            r.panes[0].y = 1;
            r.panes[1].y = 2;
            r.panes[1].rows -= 1;
        } else {
            r.panes[0].cols -= 1;
        }
        frame_with_bar(&mut r, "c", "ac", true, 0, None, "abc");
        let (shown, captured) = draw_with_capture(&mut r, PIXELS.unwrap());
        assert_eq!(shown, "c");
        assert!(!captured);
        r.draws(0, &bar("c", "abc"));
        click(&mut r, 0);
        assert_eq!(r.app.tabs.preview(), None);

        // Leave before C refreshes. Only its original texture may use the old mask.
        r.panes = original;
        r.grids.as_mut().unwrap().panes[0].token = 7;
        frame(&mut r, "a", "ac", true, 0);
        live(&mut r, "a");
        if resize_terminal {
            r.key('n');
            assert_eq!(r.app.tabs.preview(), None);
            assert_eq!(draw(&mut r), "a");
        } else {
            check_reordered_preview(r, "ac");
        }
    }
}

fn check_reordered_preview(mut r: Remote, order: &str) {
    frame(&mut r, "a", order, true, 0);
    r.key('n');
    assert_eq!(draw(&mut r), "c");
    let rects = r.app.tabs.indicator("c", &r.app.paints);
    let cell = r.app.cache.metrics();
    assert_eq!(rects[0].width, u32::from(COLS) * cell.width);
    assert_eq!(rects[0].height, cell.height);
    assert!(rects
        .iter()
        .all(|rect| rect.y + rect.height as i32 <= cell.height as i32));
    #[cfg(target_os = "linux")]
    crate::render::renderer::gpu_tests::check_status_pixels(
        (rects[0].width, u32::from(ROWS) * cell.height),
        &rects,
    );
    let marks = &rects[1..];
    assert_eq!(marks.len(), order.len());
    assert!(marks.windows(2).all(|pair| pair[0].x < pair[1].x));
    assert_eq!(
        marks
            .iter()
            .position(|mark| mark.color == r.app.paints.foreground),
        Some(1)
    );
    r.grids.as_mut().unwrap().panes[0].token = 11;
    frame(&mut r, "c", order, true, 1);
    assert_eq!(r.app.tabs.preview(), None);
    live(&mut r, "c");
    assert!(r.app.tabs.indicator("c", &r.app.paints).is_empty());
}

#[test]
fn expired_server_popup_never_replaces_a_clean_tab_preview() {
    for clean in [false, true] {
        let mut r = remote();
        if clean {
            frame(&mut r, "b", "ab", true, 0);
            live(&mut r, "b");
        }
        r.panes.push(PaneRect {
            y: 2,
            cols: COLS,
            rows: 1,
            flags: PANE_POPUP,
            ..Default::default()
        });
        r.grids.as_mut().unwrap().panes.push(PaneGrid::default());
        frame_with_prompt(&mut r, "b", "ab", true, 0, Some("build complete"));
        r.draws(2, "build complete");
        assert_eq!(overlay_draw(&mut r), None);
        r.key('n');
        frame(&mut r, "a", "ab", true, 1);
        assert_eq!(overlay_draw(&mut r), None);
        r.panes.pop();
        r.grids.as_mut().unwrap().panes.pop();
        frame_with_prompt(&mut r, "a", "ab", true, 1, Some("              "));
        live(&mut r, "a");
        r.key('p');
        assert_eq!(r.app.tabs.preview(), clean.then_some("b"));
        frame(&mut r, "b", "ab", true, 2);
        live(&mut r, "b");
        r.draws(2, "");
    }
}

// Exercise the paint decision after rebuilding the live rows, with the
// fixture's warm textures available for the final copy.
fn overlay_draw(r: &mut Remote) -> Option<&str> {
    let app = &mut r.app;
    let rows = app.refresh_rows(PIXELS).unwrap().unwrap();
    let paint = app.tab_paint(false, rows.preedit.as_ref(), false);
    assert!(!paint.capture);
    app.tabs.prepare(&app.state, rows.size, paint.capture);
    app.present_tab(if !paint.bar_visible {
        TabDisplay::Obscured
    } else {
        TabDisplay::visible(app.tabs.preview())
    });
    app.tabs.preview().filter(|_| paint.bar_visible)
}

#[test]
fn finalized_selection_keeps_the_live_bar_clickable_and_copy_on_the_source() {
    let mut r = warm();
    r.app.selection.start(&r.app.state, 1, 0);
    r.app.selection.extend(1, 10);
    r.app.finish_selection();
    r.app.cancel_selection_drag();
    assert_eq!(overlay_draw(&mut r), None);
    r.sent();
    click(&mut r, 6);
    assert_eq!(overlay_draw(&mut r), Some("b"));
    assert_eq!(r.app.selected_text().as_deref(), Some("content a"));
    let messages = r.sent();
    assert_eq!(messages.len(), 2);
    assert!(messages[0].contains("Press") && messages[1].contains("Release"));
}

#[test]
fn printable_shortcut_shows_the_warm_destination_without_echoing_in_the_source() {
    let mut r = remote_with_prediction(Some(true));
    frame(&mut r, "b", "ab", true, 0);
    assert_eq!(draw(&mut r), "b");
    frame_with_prompt(&mut r, "a", "ab", true, 0, Some("$ "));
    r.key('l');
    frame_with_prompt(&mut r, "a", "ab", true, 1, Some("$ l"));
    r.refresh();
    r.sent();
    r.key('n');
    r.draws(2, "$ l");
    assert!(r.app.shown_preedit().is_none());
    assert_eq!(draw(&mut r), "b");
    assert_eq!(r.app.state.screen().cell(2, 3).character(), ' ');
    let messages = r.sent();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains("Char('n')"));
    frame(&mut r, "b", "ab", true, 2);
    live(&mut r, "b");
}

#[test]
fn animated_pane_allows_live_bar_clicks_but_not_obscured_or_preview_hits() {
    let mut r = warm();
    frame(&mut r, "a", "abc", true, 0);
    for visible in [false, true] {
        let app = &mut r.app;
        let paint = app.tab_paint(!visible, None, true);
        assert!(app
            .tabs
            .prepare(&app.state, PIXELS.unwrap(), paint.capture)
            .is_none());
        app.present_tab(if paint.bar_visible {
            TabDisplay::Live
        } else {
            TabDisplay::Obscured
        });
        click(&mut r, 6);
        assert_eq!(r.app.tabs.preview(), visible.then_some("b"));
    }
    assert_eq!(draw(&mut r), "b");
    click(&mut r, 12);
    live(&mut r, "a");
}

#[test]
fn current_group_mode_reorder_and_cold_miss() {
    let mut r = warm();
    frame(&mut r, "a", "acb", true, 0);
    r.key('n');
    assert_eq!(draw(&mut r), "c");
    frame(&mut r, "a", "acb", false, 1);
    r.key('n');
    live(&mut r, "a");
    frame(&mut r, "a", "ab", true, 2);
    r.key('p');
    assert_eq!(draw(&mut r), "b");
    frame(&mut r, "a", "acb", true, 3);
    r.key('n');
    live(&mut r, "a");
}

#[test]
fn only_displayed_hits_preview_and_clicks_expire_without_confirmation() {
    let mut r = warm();
    click(&mut r, 8); // close control outside the reported target
    live(&mut r, "a");
    frame(&mut r, "a", "abc", true, 0);
    click(&mut r, 6);
    live(&mut r, "a");
    click(&mut r, 6);
    assert_eq!(draw(&mut r), "b");
    let deadline = r.app.tabs.deadline().unwrap();
    r.app.schedule_due_redraws(deadline);
    live(&mut r, "a");
    click(&mut r, 6);
    assert_eq!(draw(&mut r), "b");
    frame(&mut r, "a", "abc", true, 0);
    live(&mut r, "a");
    frame(&mut r, "b", "abc", true, 0);
    live(&mut r, "b");
}

#[test]
fn resizing_floating_terminal_text_dismisses_a_tab_preview_without_a_reply() {
    use super::super::updates::wheel;

    for by_wheel in [false, true] {
        let mut r = remote();
        frame(&mut r, "b", "ab", true, 0);
        live(&mut r, "b");

        r.panes[1].flags |= PANE_UNDER_FLOATING;
        r.panes.push(PaneRect {
            y: 2,
            cols: 8,
            rows: 1,
            flags: PANE_FLOATING | PANE_FOCUSED | PANE_SELECTABLE,
            ..Default::default()
        });
        r.grids.as_mut().unwrap().panes.push(PaneGrid {
            token: 9,
            changeable: true,
            ..Default::default()
        });
        frame(&mut r, "a", "ab", true, 0);
        live(&mut r, "a");
        click(&mut r, 6);
        assert_eq!(draw(&mut r), "b");
        assert!(r.app.preview_visible);
        assert!(r.app.tabs.deadline().is_some());
        r.sent();
        r.app.pacer.drawn(Instant::now());

        if by_wheel {
            r.app.modifiers = ModifiersState::CONTROL;
            wheel(&mut r.app, MouseScrollDelta::LineDelta(0.0, 1.0));
        } else {
            let modifiers = ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SHIFT;
            let press = keyboard::Press::new(Key::Character("+".into()), modifiers);
            r.app.key_pressed(&press, false).unwrap();
        }
        assert_eq!(r.sent(), ["PaneTextSize(Larger)"]);
        assert_eq!(r.app.connection_geometry.sent.get(), 0);
        assert_eq!(r.app.tabs.preview(), None);
        assert_eq!(r.app.tabs.deadline(), None);
        r.redraws();
        // Local clicks must still be guarded until the live frame reaches the window.
        assert!(r.app.preview_visible);
        r.app.present_tab(TabDisplay::visible(r.app.tabs.preview()));
        assert!(!r.app.preview_visible);
    }
}

#[test]
fn immediate_typing_stays_on_the_original_connection_once() {
    for mouse in [false, true] {
        let mut r = warm();
        r.sent();
        if mouse {
            click(&mut r, 6);
        } else {
            r.key('n');
        }
        assert_eq!(draw(&mut r), "b");
        r.draws(1, "content a");
        r.key('x');
        live(&mut r, "a");
        let messages = r.sent();
        assert_eq!(messages.len(), if mouse { 3 } else { 2 }, "{messages:?}");
        assert!(messages[0].contains(if mouse { "PaneMouse" } else { "Char('n')" }));
        if mouse {
            assert!(messages[0].contains("Press") && messages[1].contains("Release"));
        }
        assert!(messages.last().unwrap().contains("Char('x')"));
        frame(&mut r, "b", "abc", true, if mouse { 1 } else { 2 });
        live(&mut r, "b");
    }
}

#[test]
fn count_byte_budget_resize_and_unsafe_draws() {
    for (size, oldest) in [((800, 600), "b"), ((4096, 3072), "c")] {
        let mut r = remote();
        for id in ["a", "b", "c", "d"] {
            frame(&mut r, id, "abcd", true, 0);
            assert_eq!(draw_at(&mut r, size), id);
        }
        r.key('n');
        assert_eq!(r.app.tabs.prepare(&r.app.state, size, true), Some("d"));
        r.key('n');
        assert_eq!(
            r.app.tabs.prepare(&r.app.state, size, true),
            Some(if oldest == "b" { "b" } else { "d" })
        );
        r.key('n');
        assert_eq!(r.app.tabs.prepare(&r.app.state, size, true), Some("c"));
        assert_eq!(r.app.tabs.prepare(&r.app.state, size, false), None);
        live(&mut r, "d");
        assert_eq!(r.app.tabs.prepare(&r.app.state, (8192, 4096), true), None);
    }
}

#[test]
fn attachment_scale_missing_metadata_and_dropped_writes() {
    let mut r = warm();
    let sender = r.app.sender.take();
    r.key('n');
    live(&mut r, "a");
    r.app.sender = sender;
    r.key('n');
    frame(&mut r, "a", "abc", true, 1);
    live(&mut r, "a");
    r.grids.as_mut().unwrap().metrics.revision += 1;
    frame(&mut r, "a", "abc", true, 1);
    r.key('n');
    live(&mut r, "a");
    let mut r = warm();
    r.app.connection_id += 1;
    frame(&mut r, "a", "abc", true, 0);
    r.key('n');
    live(&mut r, "a");
    r.line("old peer", 1);
    assert_eq!(
        r.app.tabs.prepare(&r.app.state, PIXELS.unwrap(), true),
        None
    );
}

#[test]
fn shortcuts_require_ack_support_and_remote_navigation() {
    let mut r = remote();
    let mut offer = r.offer();
    offer.features &= !caps::INPUT_ACKS;
    r.app.handshake = session::Handshake::Selected(offer.select(None).unwrap(), None);
    for id in ["b", "a"] {
        frame(&mut r, id, "ab", true, 0);
        live(&mut r, id);
    }
    r.type_text("gn");
    live(&mut r, "a");
    frame_with_routing(&mut r, "a", "ab", (true, true), 0, None, ("ab", vec![]));
    r.key('n');
    live(&mut r, "a");
    click(&mut r, 6);
    assert_eq!(draw(&mut r), "b");
    r.app.endpoint = session::Endpoint::Local;
    frame(&mut r, "a", "ab", true, 0);
    assert_eq!(
        r.app.tabs.prepare(&r.app.state, PIXELS.unwrap(), true),
        None
    );
}

#[test]
fn matching_pixels_without_a_covering_ack_do_not_finish_a_shortcut() {
    let mut r = warm();
    r.key('n');
    frame(&mut r, "b", "abc", true, 0);
    assert_eq!(draw(&mut r), "b");
    frame(&mut r, "a", "abc", true, 0);
    assert_eq!(draw(&mut r), "b");
    frame(&mut r, "a", "abc", true, 1);
    live(&mut r, "a");
}

#[test]
fn preview_requires_a_fresh_live_click_to_open_a_link() {
    use super::super::updates::{left_button, point_at};

    let mut r = remote();
    let a = "https://example.org/a";
    let b = "https://example.org/b";
    r.app.mouse_mode = true;
    for (id, uri) in [("b", b), ("a", a)] {
        let mut builder = r.build();
        builder.push_links(&crate::testing::painter::link_record(&[(1, uri)]));
        builder.push_row(0, 0, &cells(&bar(id, "ab"), |_| {}));
        builder.push_row(1, 0, &cells(uri, |cell| cell.link = 1));
        builder.push_row(2, 0, &cells("plain text", |_| {}));
        let mut bytes = builder.finish();
        Navigation {
            quic_tooltip: false,
            active: id.into(),
            order: vec!["a".into(), "b".into()],
            shortcuts: vec![(
                KeyWithModifier::new(BareKey::Right).with_ctrl_modifier(),
                NavigationAction::NextTab,
            )],
            bars: vec![(
                7,
                vec![TabHit {
                    row: 0,
                    columns: if id == "a" { 6..8 } else { 0..2 },
                    target: if id == "a" { "b" } else { "a" }.into(),
                }],
            )],
            redirects: Some(vec![]),
            held_prefix: false,
            non_navigation_plugins: vec![],
        }
        .append(&mut bytes);
        r.app.handle_frame(&bytes, Instant::now).unwrap();
        assert_eq!(draw(&mut r), id);
        point_at(&mut r.app, 1, 1);
        assert_eq!(r.app.link_under_pointer().unwrap().uri, uri);
    }
    links::launch::forget_opened();
    r.sent();
    r.app.modifiers = ModifiersState::CONTROL;
    let next = keyboard::Press::new(Key::Named(NamedKey::ArrowRight), r.app.modifiers);
    r.app.key_pressed(&next, false).unwrap();
    assert_eq!(draw(&mut r), "b");
    let click = |app: &mut App| {
        left_button(app, ElementState::Pressed);
        left_button(app, ElementState::Released);
    };
    click(&mut r.app);
    assert!(r.app.tabs.preview().is_none());
    // Another press can arrive after dismissal but before the next draw.
    click(&mut r.app);
    assert!(links::launch::opened().is_empty());
    r.app.modifiers = ModifiersState::SHIFT;
    left_button(&mut r.app, ElementState::Pressed);
    assert!(!r.app.selection_dragging());
    left_button(&mut r.app, ElementState::Released);
    assert_eq!(draw(&mut r), "a");
    r.app.modifiers = ModifiersState::CONTROL;
    click(&mut r.app);
    let opened = links::launch::opened();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].1, a);
    let messages = r.sent();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(messages[0].contains("Right"));

    // With mouse reporting enabled, an ordinary click still goes to the peer.
    r.app.key_pressed(&next, false).unwrap();
    assert_eq!(draw(&mut r), "b");
    r.app.modifiers = ModifiersState::empty();
    click(&mut r.app);
    let messages = r.sent();
    assert_eq!(messages.len(), 3, "{messages:?}");
    assert!(messages[1].contains("Press") && messages[2].contains("Release"));

    // Keep Ctrl held after switching with the pointer over plain text in both tabs.
    assert_eq!(draw(&mut r), "a");
    point_at(&mut r.app, 2, 1);
    assert!(r.app.link_under_pointer().is_none());
    r.sent();
    r.app.modifiers = ModifiersState::CONTROL;
    r.app.key_pressed(&next, false).unwrap();
    assert_eq!(draw(&mut r), "b");
    click(&mut r.app);
    let messages = r.sent();
    assert_eq!(messages.len(), 3, "{messages:?}");
    assert!(messages[0].contains("Right"));
    for (message, kind) in messages[1..].iter().zip(["Press", "Release"]) {
        assert!(
            message.contains(kind) && message.contains("ctrl: true"),
            "{message}"
        );
    }
}
