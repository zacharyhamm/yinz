use super::*;
use unicode_width::UnicodeWidthStr;

fn header() -> HistoryHeader {
    HistoryHeader {
        name: "Agent".into(),
        status: "codex · idle".into(),
        location: "session · /work".into(),
        started: "Oct. 9th, 2026, 5am".into(),
        details: "literal **metadata**\nsecond line".into(),
        task: "Agent task".into(),
        session_id: "session abc123".into(),
        ..Default::default()
    }
}
fn events(count: u64) -> Vec<HistoryEvent> {
    (1..=count)
        .map(|revision| HistoryEvent {
            range: None,
            revision,
            tool_calls: 0,
            created_at_ms: None,
            kind: "message".into(),
            time: "10:00".into(),
            markdown: format!("**Event {revision}**\n\n- first\n- second\n- third\n- fourth"),
            truncated: false,
        })
        .collect()
}
fn action(id: &str) -> Entry {
    Entry {
        id: id.into(),
        label: if id == "history-details" {
            "Details".into()
        } else {
            id.into()
        },
        description: String::new(),
        shortcut: String::new(),
        aliases: vec![],
        kind: EntryKind::Plugin,
    }
}
fn view(count: u64) -> AgentView {
    let mut view = AgentView::new(header());
    view.update(
        header(),
        events(count),
        vec![action("Focus"), action("history-details")],
        String::new(),
    );
    view.focus = Focus::Messages;
    view
}
fn layout(view: &mut AgentView, cols: usize, rows: usize) -> AgentLayout {
    view.layout(
        CellRect {
            x: 0,
            y: 0,
            cols,
            rows,
        },
        0,
        &TextInput::default(),
        &[],
        false,
        true,
    )
}
fn key(view: &mut AgentView, key: BareKey) -> Outcome {
    view.key(&KeyWithModifier::new(key), 42, &mut TextInput::default())
}

#[test]
fn previews_wrap_limit_and_keep_styles_and_mouse_geometry() {
    let mut view = view(3);
    let shown = layout(&mut view, 32, 30);
    assert_eq!(view.selected, 2);
    assert!(shown
        .lines
        .iter()
        .any(|l| l.text.trim_start_matches(['┃', ' ']) == "… more"));
    assert!(shown
        .lines
        .iter()
        .any(|l| l.text.trim_start_matches(['┃', ' ']) == "Event 3"
            && l.text
                .chars()
                .zip(&l.styles)
                .filter(|(ch, _)| !ch.is_whitespace() && *ch != '┃')
                .all(|(_, s)| s.bold)));
    assert!(!shown.lines.iter().any(|l| l.text.contains("fourth")));
    for (row, hit) in shown.hits.iter().enumerate() {
        if let Some(Hit::Event(i)) = hit {
            view.click(&shown, 0, row, &mut TextInput::default());
            assert_eq!(view.selected, *i);
            assert_eq!(
                key(&mut view, BareKey::Enter),
                Outcome::Activate(format!("history:42:event:{}", i + 1))
            );
        }
    }
}

#[test]
fn markdown_shapes_unicode_and_literal_tool_details() {
    let mut view = view(0);
    view.reader("Message".into(), "# Title\n\n**bold** and ~~gone~~\n\n- item\n\n```rust\nlet x = 1;\n```\n\n| key | value |\n|---|---|\n| 日 | 世界 |\n\nabcdefghijklmnopqrstuvwxyz".into(), "{\"literal\": \"**not bold**\"}".into());
    layout(&mut view, 40, 100);
    let reader = view.reader.as_mut().unwrap();
    let lines = reader.document.lines(38);
    let text = lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("• item"));
    assert!(text.contains("let x = 1;"));
    assert!(text.contains("│"));
    assert!(text.contains("**not bold**"));
    assert!(lines.iter().flat_map(|l| &l.styles).any(|s| s.bold));
    assert!(lines.iter().flat_map(|l| &l.styles).any(|s| s.strike));
    for width in [0, 1, 2, 3, 7, 19] {
        for line in reader.document.lines(width) {
            if width >= 7 {
                assert!(line.text.width() <= width, "{width}: {line:?}");
            }
        }
    }
}

#[test]
fn scroll_anchors_survive_updates_resize_and_details() {
    let mut view = view(30);
    layout(&mut view, 35, 20);
    assert!(view.following);
    view.scroll(false, 9);
    let anchor = view.anchor;
    let selected = view.selected;
    view.update(
        header(),
        events(31),
        vec![action("Focus"), action("history-details")],
        String::new(),
    );
    layout(&mut view, 25, 20);
    assert_eq!(view.anchor, anchor);
    assert_eq!(view.selected, selected);
    key(&mut view, BareKey::Tab);
    key(&mut view, BareKey::Down);
    key(&mut view, BareKey::Enter);
    let details = layout(&mut view, 40, 20);
    assert!(details
        .lines
        .iter()
        .any(|l| l.text.contains("**metadata**")));
    assert!(view.back(&mut TextInput::default()));
    layout(&mut view, 25, 20);
    assert_eq!(view.anchor, anchor);
    view.page_request(true);
    view.update(header(), events(32), vec![], String::new());
    layout(&mut view, 25, 20);
    assert!(view.following);
    assert_eq!(view.selected, 31);
    assert_eq!(view.offset, view.total - view.page);
}

#[test]
fn replacement_selection_is_visible_after_search_results_change() {
    for empty_first in [false, true] {
        let mut view = view(30);
        layout(&mut view, 35, 20);
        view.scroll(false, 9);
        layout(&mut view, 35, 20);
        assert!(view.offset > 0);
        assert!(!view.following);
        if empty_first {
            view.update(header(), vec![], vec![], String::new());
            layout(&mut view, 35, 20);
            assert_eq!(key(&mut view, BareKey::Enter), Outcome::None);
        }
        // Drop the selected event along with the later ones. Paging now
        // selects a visible event instead of leaving the tail off screen.
        let remaining = if empty_first {
            29
        } else {
            view.selected as u64
        };
        view.update(header(), events(remaining), vec![], String::new());
        let shown = layout(&mut view, 35, 20);
        assert_eq!(view.selected, 0);
        assert!(shown.hits.iter().any(|h| matches!(h, Some(Hit::Event(0)))));
        assert_eq!(
            key(&mut view, BareKey::Enter),
            Outcome::Activate("history:42:event:1".into())
        );
    }
}

#[test]
fn search_hit_reveals_event_and_older_pages_do_not_follow() {
    let mut view = view(30);
    view.select_revision(10);
    let shown = layout(&mut view, 32, 20);
    assert!(!view.following);
    assert!(shown.hits.iter().any(|h| matches!(h, Some(Hit::Event(9)))));
    let before = view.offset;
    key(&mut view, BareKey::PageDown);
    assert_eq!(view.offset, before + view.page);
    view.newest = false;
    key(&mut view, BareKey::End);
    assert!(!view.following);
}

#[test]
fn empty_timeline_focus_boundaries_and_small_layouts() {
    let mut view = view(0);
    assert_eq!(key(&mut view, BareKey::Enter), Outcome::None);
    key(&mut view, BareKey::Tab);
    key(&mut view, BareKey::Up);
    assert_eq!(
        key(&mut view, BareKey::Enter),
        Outcome::Activate("Focus".into())
    );
    key(&mut view, BareKey::Down);
    key(&mut view, BareKey::Down);
    assert_eq!(view.focus, Focus::Action(1));
    key(&mut view, BareKey::Tab);
    assert_eq!(key(&mut view, BareKey::Char('x')), Outcome::None);
    for cols in 0..12 {
        for rows in 0..16 {
            let shown = layout(&mut view, cols, rows);
            assert!(
                shown.lines.len() <= rows,
                "{cols}x{rows}: {}",
                shown.lines.len()
            );
        }
    }
}

#[test]
fn wheel_scrolls_history_and_readers_independently_of_focus() {
    let mut palette = CommandPalette::default();
    palette.push_view(42, "Agent".into());
    palette.set_agent_history(header(), events(30), vec![action("Focus")], String::new());
    let surface = Viewport {
        cols: 60,
        rows: 25,
        ..Default::default()
    };
    palette.layout(surface);
    palette.frame.agent_mut().unwrap().focus = Focus::Search;
    palette.scroll(false);
    let history_anchor = palette.frame.agent().unwrap().anchor;
    assert!(!palette.agent_following());
    for title in ["Message", "tool_call", "tool_result", "Details"] {
        palette.open_agent_reader(title.into(), "line\n\n".repeat(100), String::new());
        palette.layout(surface);
        palette.scroll(true);
        let agent = palette.frame.agent().unwrap();
        assert_eq!(agent.reader.as_ref().unwrap().offset, 3);
        assert_eq!(agent.anchor, history_anchor);
        palette.scroll_lines(true, 5);
        palette.scroll_lines(false, 1);
        let agent = palette.frame.agent().unwrap();
        assert_eq!(agent.reader.as_ref().unwrap().offset, 7);
        palette.scroll_lines(false, 4);
        palette.scroll(false);
        assert_eq!(
            palette
                .frame
                .agent()
                .unwrap()
                .reader
                .as_ref()
                .unwrap()
                .offset,
            0
        );
    }
    palette.frame.agent_mut().unwrap().reader = None;
    palette.layout(surface);
    palette.scroll(true);
    assert!(palette.agent_following());
}

#[test]
fn reader_back_restores_palette_timeline_and_render_is_bounded() {
    let mut palette = CommandPalette::default();
    palette.push_view(42, "Agent".into());
    palette.set_agent_history(header(), events(12), vec![action("Focus")], String::new());
    let surface = Viewport {
        cols: 60,
        rows: 25,
        ..Default::default()
    };
    palette.layout(surface);
    palette.scroll(false);
    let before = palette.frame.agent().unwrap().anchor;
    palette.push_view(43, "Event".into());
    palette.open_agent_reader("Message".into(), "paragraph\n\n".repeat(100), String::new());
    palette.layout(surface);
    palette.scroll(true);
    assert!(
        palette
            .frame
            .agent()
            .unwrap()
            .reader
            .as_ref()
            .unwrap()
            .offset
            > 0
    );
    assert_eq!(palette.back(), Outcome::None);
    palette.layout(surface);
    assert_eq!(palette.frame.agent().unwrap().anchor, before);
    palette.layout(Viewport::default());
    let restored = palette.layout(surface);
    assert_eq!(palette.frame.agent().unwrap().anchor, before);
    assert!(palette
        .chunks(&restored, &Style::default())
        .iter()
        .flat_map(|chunk| &chunk.terminal_characters)
        .any(|c| c.styles.bold == Some(AnsiCode::On)));
    for cols in 0..12 {
        for rows in 0..12 {
            let layout = palette.layout(Viewport {
                cols,
                rows,
                ..Default::default()
            });
            for chunk in palette.chunks(&layout, &Style::default()) {
                let text: String = chunk
                    .terminal_characters
                    .iter()
                    .map(|c| c.character)
                    .collect();
                assert!(text.width() <= cols);
                assert!(chunk.y < rows);
            }
        }
    }
}

#[test]
fn agent_timeline_render_snapshot() {
    let mut palette = CommandPalette::default();
    palette.push_view(42, "Agent".into());
    palette.set_agent_history(
        header(),
        events(3),
        vec![
            action("Focus"),
            action("Latest / Refresh"),
            action("history-details"),
        ],
        String::new(),
    );
    let layout = palette.layout(Viewport {
        cols: 70,
        rows: 28,
        ..Default::default()
    });
    let text = palette
        .chunks(&layout, &Style::default())
        .iter()
        .map(|chunk| {
            chunk
                .terminal_characters
                .iter()
                .map(|c| c.character)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    insta::assert_snapshot!(text);
}

#[test]
fn agent_search_shows_the_cursor_end_of_a_long_unicode_query() {
    let mut view = view(1);
    view.search_expanded = true;
    view.focus = Focus::Search;
    let mut input = TextInput::default();
    input.insert_text(&format!("{} tail", "世界 ".repeat(30)));
    let layout = view.layout(
        CellRect {
            x: 0,
            y: 0,
            cols: 30,
            rows: 20,
        },
        0,
        &input,
        &[],
        false,
        true,
    );
    let query = layout
        .lines
        .iter()
        .find(|l| l.text.starts_with("Search: [ "))
        .unwrap();
    assert!(query.text.contains("tail"));
    assert!(query.text.width() <= 28);
}

#[test]
fn refreshing_agent_actions_never_substitutes_another_button_for_enter() {
    let mut view = view(2);
    view.focus = Focus::Action(0);
    view.update(
        header(),
        events(2),
        vec![action("Resume"), action("Focus")],
        String::new(),
    );
    layout(&mut view, 80, 20);
    assert_eq!(
        key(&mut view, BareKey::Enter),
        Outcome::Activate("Focus".into())
    );
    view.update(header(), events(2), vec![action("Resume")], String::new());
    layout(&mut view, 80, 20);
    assert_eq!(key(&mut view, BareKey::Enter), Outcome::None);
}

#[test]
fn focused_run_search_keeps_the_query_and_click_target_on_small_surfaces() {
    let mut view = view(1);
    key(&mut view, BareKey::Char('/'));
    for (cols, rows) in [(40, 1), (12, 3), (12, 20), (18, 20)] {
        let mut input = TextInput::new("some long query 界ab".into());
        let shown = view.layout(
            CellRect {
                x: 0,
                y: 0,
                cols,
                rows,
            },
            0,
            &input,
            &[],
            false,
            true,
        );
        assert!(shown.lines.len() <= rows);
        let (x, y) = shown.cursor.expect("editing search needs a caret");
        assert!(shown.lines[y].text.contains("ab"), "{cols}x{rows}");
        view.click(&shown, x - 1, y, &mut input);
        input.insert_char('!');
        assert_eq!(input.get_text(), "some long query 界a!b");
    }
}

#[test]
fn a_single_available_row_shows_event_content_instead_of_a_separator() {
    let mut view = view(1);
    let shown = layout(&mut view, 30, 1);
    assert_eq!(shown.lines.len(), 1);
    assert_eq!(shown.lines[0].text.trim_start_matches(['┃', ' ']), "… more");
}

#[test]
fn session_usage_keeps_exact_details_and_room_for_replies() {
    use super::super::live_agent_tests::usage_pane;
    let mut view = view(1);
    view.prompt_available = true;
    view.set_prompt("draft");
    for (snapshot, fields, exact) in [
        (
            r#"{"input_tokens":0,"output_tokens":0,"cost":{"micros":0,"currency":"EUR","estimated":false}}"#,
            ["Tokens: 0", "In: 0", "Out: 0", "Cost: EUR 0"],
            "Tokens: 0",
        ),
        (
            r#"{"input_tokens":18446744073709551614,"output_tokens":1,"cost":{"micros":1,"currency":"GBP","estimated":true}}"#,
            ["Tokens: 18E", "In: 18E", "Out: 1", "Cost: ~GBP 0.000001"],
            "Tokens: 18446744073709551615",
        ),
    ] {
        view.header.live = Some(usage_pane(snapshot));
        if fields[3].contains('~') {
            assert!(session_lines(&view.header, 10, false)
                .iter()
                .any(|line| line == "~GBP <1"));
        }
        let shown = layout(&mut view, 24, 16);
        let text = shown
            .lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        for field in fields.into_iter().chain(["draft", "first", "Details"]) {
            assert!(text.contains(field), "{field}: {text}");
        }
        key(&mut view, BareKey::Char('d'));
        let details = &view.reader.as_ref().unwrap().source;
        assert!(
            details.contains(exact) && details.contains(fields[3]),
            "{details}"
        );
        view.back(&mut TextInput::default());
    }
}

#[test]
fn session_usage_packs_cost_above_bordered_timeline_controls() {
    use super::super::live_agent_tests::usage_pane;
    for (rows, snapshot, fields) in [
        (
            14,
            r#"{"input_tokens":8,"output_tokens":2,"cost":{"micros":50,"currency":"USD","estimated":false}}"#,
            ["Tokens: 10", "In: 8", "Out: 2", "USD 0.00005"],
        ),
        (
            15,
            r#"{"input_tokens":123456,"output_tokens":123456,"cost":{"micros":1250000,"currency":"USD","estimated":false}}"#,
            ["Tokens: 246K", "In: 123K", "Out: 123K", "USD 1.25"],
        ),
    ] {
        let mut palette = CommandPalette::default();
        palette.set_agent_history(
            HistoryHeader {
                live: Some(usage_pane(snapshot)),
                ..header()
            },
            events(1),
            vec![
                action("Focus"),
                action("history-prompt"),
                action("history-details"),
            ],
            String::new(),
        );
        palette.set_agent_prompt("draft");
        let layout = palette.layout(Viewport {
            x: 0,
            y: 0,
            cols: 24,
            rows,
        });
        let text = layout
            .agent
            .unwrap()
            .lines
            .into_iter()
            .map(|line| line.text)
            .collect::<Vec<_>>()
            .join("\n");
        for field in fields
            .into_iter()
            .chain(["Focus", "Details", "draft", "first"])
        {
            assert!(text.contains(field), "{field}: {text}");
        }
    }
}

#[test]
fn pinned_details_and_quota_leave_room_for_chat_at_small_sizes() {
    use yinz_types::agent::control::{ProviderUsage, ProviderUsageStatus, ProviderUsageWindow};
    let mut h = header();
    h.project = "yinz · command-palette".into();
    h.usage = Some(ProviderUsage {
        provider: "codex".into(),
        status: ProviderUsageStatus::Ok,
        observed_at_ms: Some(agent_proto::agents::now_ms() as u64),
        plan: None,
        message: None,
        windows: vec![ProviderUsageWindow {
            label: "Weekly limit".into(),
            used_percent: 25.0,
            resets_at_ms: None,
        }],
    });
    let mut view = view(1);
    view.update(h, events(1), vec![], String::new());
    let shown = layout(&mut view, 90, 30);
    let text = shown
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for expected in [
        "Task: Agent task",
        "Session: abc123",
        "yinz · command-palette",
        "Weekly",
        "75%",
        "Event 1",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert!(
        shown
            .lines
            .iter()
            .position(|l| l.text.contains("Session: abc123"))
            .unwrap()
            < shown
                .lines
                .iter()
                .position(|l| l.text.contains("Event 1"))
                .unwrap()
    );
    for width in [1, 12, 28, 60, 90] {
        for height in [1, 4, 8, 12, 30] {
            let shown = layout(&mut view, width, height);
            assert!(shown.lines.len() <= height);
            assert!(agent_header(
                &view.header,
                width,
                height / 2,
                width >= 44 && height >= 10,
                false,
                HeaderWarning::None
            )
            .lines
            .iter()
            .all(|l| l.text.width() <= width));
            assert!(view.page > 0);
        }
    }
    view.header.live = Some(super::super::live_agent_tests::usage_pane(
        r#"{"total_tokens":42}"#,
    ));
    for width in [32, 90] {
        let shown = layout(&mut view, width, 24);
        for field in ["Tokens: 42", "75%", "Event 1"] {
            assert!(
                shown.lines.iter().any(|line| line.text.contains(field)),
                "{field}"
            );
        }
    }
    view.header.usage.as_mut().unwrap().status = ProviderUsageStatus::Error;
    assert!(
        agent_header(&view.header, 90, 8, true, false, HeaderWarning::None)
            .lines
            .iter()
            .any(|l| l.text.contains("stale"))
    );
}

#[test]
fn tool_counts_hide_payloads_and_prompt_envelopes_expand_in_the_reader() {
    let mut view = view(0);
    let mut tools = events(1).remove(0);
    tools.kind = "tools".into();
    tools.tool_calls = 2;
    tools.markdown = "secret tool output".into();
    view.update(header(), vec![tools], vec![], String::new());
    let shown = layout(&mut view, 80, 25);
    assert!(shown.lines.iter().any(|l| l.text.contains("tools x2")));
    assert!(!shown
        .lines
        .iter()
        .any(|l| l.text.contains("secret tool output")));
    view.select_revision(1);
    assert_eq!(view.selected, 0);
    let text = "<task-notification>\n<task-id>task-1</task-id>\n<summary>done</summary>\n<result>first\nsecond\nthird</result>\n</task-notification>";
    view.reader("prompt".into(), text.into(), String::new());
    layout(&mut view, 80, 25);
    let reader = view.reader.as_ref().unwrap();
    assert!(!reader.sections.is_empty());
    let target = reader.sections.iter().position(|s| s.foldable()).unwrap();
    view.reader.as_mut().unwrap().fold = target;
    let before = view.reader.as_ref().unwrap().sections[target].open;
    key(&mut view, BareKey::Enter);
    assert_ne!(view.reader.as_ref().unwrap().sections[target].open, before);
    key(&mut view, BareKey::Char('v'));
    assert!(view.reader.as_ref().unwrap().raw);
}

#[test]
fn clearing_run_search_restores_conversation_position() {
    for grouped in [false, true] {
        let mut view = view(30);
        layout(&mut view, 70, 25);
        view.scroll(false, 12);
        let selected = view.events[view.selected].data.revision;
        let before = (view.anchor, view.offset, view.following);
        view.search_mode(true);
        view.update(header(), events(2), vec![], String::new());
        layout(&mut view, 70, 25);
        view.search_mode(false);
        let mut restored = events(31);
        if grouped {
            restored[28].kind = "tools".into();
            restored[28].tool_calls = 200;
        }
        view.update(header(), restored, vec![], String::new());
        layout(&mut view, 70, 25);
        assert_eq!((view.anchor, view.offset, view.following), before);
        assert_eq!(view.events[view.selected].data.revision, selected);
    }
}

#[test]
fn clearing_search_reveals_fallback_when_original_page_is_gone() {
    let mut view = view(30);
    view.select_revision(20);
    layout(&mut view, 70, 25);
    assert!(view.offset > 0);
    view.search_mode(true);
    view.update(header(), events(2), vec![], String::new());
    layout(&mut view, 70, 25);
    view.search_mode(false);
    view.update(
        header(),
        events(90).into_iter().skip(60).collect(),
        vec![],
        String::new(),
    );
    assert_eq!(view.anchor, None);
    assert!(view.reveal);
    let shown = layout(&mut view, 70, 25);
    assert_eq!(view.selected, 0);
    assert!(shown
        .hits
        .iter()
        .zip(&shown.selected)
        .any(|(hit, selected)| { matches!(hit, Some(Hit::Event(0))) && *selected }));
    assert_eq!(
        key(&mut view, BareKey::Enter),
        Outcome::Activate("history:42:event:61".into())
    );
}

#[test]
fn clearing_search_resumes_following_new_messages() {
    let mut view = view(10);
    view.search_mode(true);
    view.update(header(), events(2), vec![], String::new());
    view.search_mode(false);
    view.update(header(), events(11), vec![], String::new());
    assert!(view.following);
    assert_eq!(view.selected, 10);
}

#[test]
fn explicit_page_navigation_overrides_saved_search_position() {
    for following in [false, true] {
        let mut view = view(30);
        layout(&mut view, 70, 25);
        view.scroll(false, 12);
        view.search_mode(true);
        view.update(header(), events(2), vec![], String::new());
        layout(&mut view, 70, 25);
        view.page_request(following);
        view.search_mode(false);
        let page = if following {
            events(31)
        } else {
            events(30).into_iter().skip(10).collect()
        };
        view.update(header(), page, vec![], String::new());
        let shown = layout(&mut view, 70, 25);
        assert_eq!(view.following, following);
        assert!(view.saved_position.is_none());
        if following {
            assert_eq!(view.selected, 30);
            assert_eq!(view.offset, view.total - view.page);
        } else {
            assert_eq!(view.selected, 0);
            assert_eq!(view.offset, 0);
            assert!(shown.hits.iter().any(|h| matches!(h, Some(Hit::Event(0)))));
        }
    }
}

#[test]
fn tool_groups_stay_compact_and_preserve_member_selection_on_refresh() {
    let mut view = view(3);
    view.select_revision(1);
    let mut group = events(1).remove(0);
    group.kind = "tools".into();
    group.tool_calls = 1;
    view.update(header(), vec![group.clone()], vec![], String::new());
    assert_eq!(view.selected, 0);
    assert!(!view.following);
    assert!(
        matches!(key(&mut view, BareKey::Enter), Outcome::Activate(id) if id == "history:42:event:1")
    );
    group.tool_calls = 4;
    view.update(header(), vec![group], vec![], String::new());
    let shown = layout(&mut view, 80, 25);
    assert!(shown
        .lines
        .iter()
        .any(|line| line.text.contains("tools x4")));
    assert_eq!(view.spans[0].len(), 1);
    layout(&mut view, 6, 25);
    assert_eq!(view.spans[0].len(), 1);
}

#[test]
fn tool_search_results_show_distinct_snippets() {
    let mut view = view(0);
    let mut matches = events(3);
    for (event, (kind, snippet)) in matches.iter_mut().zip([
        ("tool_call", "first matching [command]"),
        ("tool_result", "matching C:\\logs\\output *literal* `code`"),
        ("tool_call", "second matching [ERROR]"),
    ]) {
        event.kind = kind.into();
        event.markdown = snippet.into();
    }
    view.search_mode(true);
    view.update(header(), matches, vec![], String::new());
    let shown = layout(&mut view, 80, 40);
    for snippet in [
        "first matching [command]",
        "matching C:\\logs\\output *literal* `code`",
        "second matching [ERROR]",
    ] {
        assert!(shown.lines.iter().any(|l| l.text.contains(snippet)));
    }
    assert!(!shown.lines.iter().any(|l| l.text.contains("tool call x")));
}

#[test]
fn folded_reader_reuses_parsing_and_wrapping_and_keeps_hit_targets() {
    let mut view = view(0);
    let text = format!(
        "<task-notification>\n<task-id>task-1</task-id>\n<summary>finished collecting history metadata and preparing detailed retained results</summary>\n<result>{}</result>\n</task-notification>",
        "first line with enough words to wrap when the reader gets narrower\n".repeat(20)
    );
    view.reader("prompt".into(), text.clone(), String::new());
    let shown = layout(&mut view, 80, 20);
    let cache = |view: &AgentView| {
        let reader = view.reader.as_ref().unwrap();
        (
            reader
                .section_blocks
                .iter()
                .map(|b| b.as_ptr())
                .collect::<Vec<_>>(),
            reader.lines.as_ptr(),
            reader.starts.as_ptr(),
        )
    };
    let assert_hits = |view: &AgentView, shown: &AgentLayout| {
        let reader = view.reader.as_ref().unwrap();
        for (row, hit) in shown.hits.iter().enumerate() {
            if let Some(Hit::Fold(i)) = hit {
                // The header and separator occupy two rows at this height.
                let line = row - 2 + reader.offset;
                assert_eq!(shown.lines[row], reader.lines[line]);
                assert_eq!(
                    *i,
                    reader.starts.partition_point(|start| *start <= line) - 1
                );
                assert_eq!(
                    shown.selected[row],
                    *i == reader.fold && line == reader.starts[*i]
                );
            }
        }
    };
    assert_hits(&view, &shown);
    let initial = cache(&view);
    for bare in [BareKey::Down, BareKey::Char('j'), BareKey::Char('k')] {
        key(&mut view, bare);
        let shown = layout(&mut view, 80, 20);
        assert_eq!(cache(&view), initial);
        assert_hits(&view, &shown);
    }
    let target = view
        .reader
        .as_ref()
        .unwrap()
        .sections
        .iter()
        .position(|s| s.foldable())
        .unwrap();
    view.reader.as_mut().unwrap().fold = target;
    key(&mut view, BareKey::Enter);
    assert_eq!(view.reader.as_ref().unwrap().width, None);
    let toggled = cache(&view);
    for (i, (before, after)) in initial.0.iter().zip(&toggled.0).enumerate() {
        assert_eq!(before == after, i != target);
    }
    let shown = layout(&mut view, 80, 20);
    assert_hits(&view, &shown);
    let open = cache(&view);
    assert_ne!(open.1, initial.1);
    assert_ne!(open.2, initial.2);
    view.scroll(true, 4);
    let shown = layout(&mut view, 80, 20);
    assert_eq!(cache(&view), open);
    assert_hits(&view, &shown);
    let starts = view.reader.as_ref().unwrap().starts.clone();
    let shown = layout(&mut view, 24, 20);
    let resized = cache(&view);
    assert_eq!(resized.0, open.0);
    assert_ne!(resized.1, open.1);
    assert_hits(&view, &shown);
    let reader = view.reader.as_ref().unwrap();
    assert_eq!(reader.lines.len(), view.total);
    assert_ne!(starts, reader.starts);
    let click = shown
        .hits
        .iter()
        .position(|hit| matches!(hit, Some(Hit::Fold(i)) if *i == target))
        .unwrap();
    view.click(&shown, 0, click, &mut TextInput::default());
    assert_eq!(view.reader.as_ref().unwrap().width, None);
    let shown = layout(&mut view, 24, 20);
    assert_hits(&view, &shown);
    assert!(!view.reader.as_ref().unwrap().sections[target].open);

    key(&mut view, BareKey::Char('v'));
    let raw = layout(&mut view, 24, 20);
    assert!(!raw.hits.iter().any(|h| matches!(h, Some(Hit::Fold(_)))));
    let raw_cache = view.reader.as_ref().unwrap().document.lines.as_ptr();
    key(&mut view, BareKey::Down);
    layout(&mut view, 24, 20);
    assert_eq!(
        view.reader.as_ref().unwrap().document.lines.as_ptr(),
        raw_cache
    );
    key(&mut view, BareKey::Char('v'));
    layout(&mut view, 24, 20);
    key(&mut view, BareKey::Char('v'));
    layout(&mut view, 24, 20);
    assert_eq!(
        view.reader.as_ref().unwrap().offset,
        1,
        "raw scroll restored"
    );
    assert_eq!(
        view.reader.as_ref().unwrap().document.lines.as_ptr(),
        raw_cache
    );

    view.reader("prompt".into(), text, String::new());
    let reader = view.reader.as_ref().unwrap();
    assert_eq!(reader.width, None);
    assert!(reader.lines.is_empty());
    assert!(reader.starts.is_empty());
    assert!(!reader.raw);
    assert_ne!(cache(&view).0, resized.0);
}

#[test]
fn live_header_deduplicates_details_and_stays_above_scrolled_history() {
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};
    use yinz_types::data::{PaneInfo, PaneInfoProcess};
    for state in [AgentState::Busy, AgentState::Waiting, AgentState::Idle] {
        let mut view = view(30);
        view.header.project = "project".into();
        view.header.branch = "branch".into();
        view.header.live = Some(PaneInfo {
            title: "task".into(),
            process: PaneInfoProcess {
                target: yinz_types::command::PaneTarget::ssh("user@host").unwrap(),
                agent_settings: yinz_types::agent::AgentSettings::new(Some("gpt-5"), Some("high")),
                agent: Some(AgentInfo {
                    kind: "codex".into(),
                    state,
                    source: AgentSource::Reported,
                    detail: Some("doing work".into()),
                    waiting_on: Some("permission".into()),
                    wait_reason: None,
                    wait_needs_a_person: true,
                    cwd: None,
                    session_id: None,
                    run_id: None,
                }),
                ..Default::default()
            },
            ..Default::default()
        });
        view.header.status = format!(
            "[0] · codex · {}",
            match state {
                AgentState::Busy => "working",
                AgentState::Waiting => "needs input",
                _ => "idle",
            }
        );
        let expected = agent_header(&view.header, 88, 20, true, false, HeaderWarning::None).lines;
        let first = layout(&mut view, 90, 30);
        for (actual, expected) in first.lines.iter().zip(&expected) {
            assert_eq!(actual, expected);
        }
        assert!(first.selected[..expected.len()]
            .iter()
            .all(|selected| !selected));
        let text = first
            .lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        for label in [
            "project",
            "branch",
            "codex",
            "[0]",
            "@user@host",
            "Model: gpt-5",
            "Effort: high",
        ] {
            assert_eq!(text.matches(label).count(), 1, "{label}: {text}");
        }
        assert_eq!(text.matches("Task:").count(), 1, "{text}");
        for label in ["session · /work", "Started", "Session: abc123", "Event 30"] {
            assert!(text.contains(label), "{label}: {text}");
        }

        let mut palette = CommandPalette::default();
        palette.set_agent_history(view.header.clone(), events(1), vec![], String::new());
        let palette_layout = palette.layout(Viewport {
            cols: 90,
            rows: 30,
            ..Default::default()
        });
        let style = Style::default();
        let painted = palette.chunks(&palette_layout, &style);
        for row in painted
            .iter()
            .skip(palette_layout.border)
            .take(expected.len())
        {
            assert!(row.terminal_characters.iter().all(|cell| {
                cell.styles.background != Some(style.colors.text_selected.background.into())
            }));
        }
        view.scroll(false, 12);
        let scrolled = layout(&mut view, 90, 30);
        assert_eq!(
            &first.lines[..expected.len()],
            &scrolled.lines[..expected.len()]
        );
        assert!(scrolled.lines.iter().any(|l| l.text.contains("@user@host")));
    }
}

fn live_header_pane(
    number: u32,
    state: yinz_types::agent::AgentState,
) -> yinz_types::data::PaneInfo {
    use yinz_types::agent::{AgentInfo, AgentSource};
    use yinz_types::data::{PaneId, PaneInfo, PaneInfoProcess};
    use yinz_types::internal_ids::TerminalId;

    PaneInfo {
        id: PaneId::Terminal(TerminalId::new(number)),
        title: "agent activity".into(),
        process: PaneInfoProcess {
            agent: Some(AgentInfo {
                kind: "codex".into(),
                state,
                source: AgentSource::Reported,
                detail: None,
                waiting_on: None,
                wait_reason: None,
                wait_needs_a_person: false,
                cwd: None,
                session_id: None,
                run_id: None,
            }),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn narrow_offline_header_keeps_the_peer_and_complete_pane_number() {
    use yinz_types::agent::AgentState;

    for (session, number, worker) in [
        ("dev", 42, None),
        ("ops", 49, None),
        ("雪山", 142, Some("bravo")),
    ] {
        let mut palette = CommandPalette::default();
        palette.set_agent_history(
            HistoryHeader {
                live: Some(live_header_pane(number, AgentState::Busy)),
                peer_session: Some(session.into()),
                worker: worker.map(str::to_owned),
                ..header()
            },
            events(1),
            vec![],
            String::new(),
        );
        for (cols, rows) in [(27, 10), (27, 3), (36, 10), (80, 10)] {
            for lost in [false, true, false] {
                palette.set_agent_target_lost(lost);
                let shown = palette.layout(Viewport {
                    cols,
                    rows,
                    ..Default::default()
                });
                let text = palette
                    .chunks(&shown, &Style::default())
                    .iter()
                    .map(|row| {
                        row.terminal_characters
                            .iter()
                            .map(|c| c.character)
                            .collect::<String>()
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(text.contains(&format!("{session} [{number}]")), "{text}");
                let warning = if shown.border == 0 {
                    "Offline ↻"
                } else {
                    "Offline · Retrying"
                };
                assert_eq!(text.contains(warning), lost, "{text}");
                assert_eq!(text.contains("Offline"), lost, "{text}");
                if worker.is_some() && shown.border > 0 {
                    assert!(text.contains("Worker bravo · Read only"), "{text}");
                }
            }
        }
    }
}

#[test]
fn offline_navigation_keeps_the_selected_message_readable_and_actionable() {
    use yinz_types::agent::AgentState;

    for rows in [1, 2, 3] {
        let mut palette = CommandPalette::default();
        let messages = ["First message", "Second message", "Third message"];
        let mut history = events(3);
        for (event, text) in history.iter_mut().zip(messages) {
            event.markdown = text.into();
        }
        palette.set_agent_history(
            HistoryHeader {
                live: Some(live_header_pane(42, AgentState::Busy)),
                peer_session: Some("dev".into()),
                ..header()
            },
            history,
            vec![],
            String::new(),
        );
        let surface = Viewport {
            cols: 27,
            rows,
            ..Default::default()
        };
        palette.layout(surface);
        palette.set_agent_target_lost(true);
        for (key, revision) in [(BareKey::Up, 2), (BareKey::Up, 1), (BareKey::Down, 2)] {
            press(&mut palette, key);
            let shown = palette.layout(surface);
            let painted = palette
                .chunks(&shown, &Style::default())
                .iter()
                .map(|row| {
                    row.terminal_characters
                        .iter()
                        .map(|c| c.character)
                        .collect::<String>()
                })
                .collect::<Vec<_>>();
            let selected = painted.iter().find(|line| line.contains('┃')).unwrap();
            assert!(selected.contains(messages[revision - 1]), "{painted:?}");
            if rows > 1 {
                assert!(painted[0].contains("dev [42]"), "{painted:?}");
                assert!(painted[0].contains("Offline ↻"), "{painted:?}");
            } else {
                assert!(selected.contains('↻'), "{painted:?}");
            }
            assert_eq!(
                press(&mut palette, BareKey::Enter),
                Outcome::Activate(format!("history:0:event:{revision}"))
            );
        }
    }
}

#[test]
fn constrained_live_header_keeps_provider_state_and_pane_id() {
    use yinz_types::agent::AgentState;
    use yinz_types::command::PaneTarget;

    for (state, status) in [
        (AgentState::Busy, "working"),
        (AgentState::Waiting, "needs input"),
        (AgentState::Idle, "idle"),
    ] {
        let mut palette = CommandPalette::default();
        palette.set_agent_history(
            HistoryHeader {
                project: "project".into(),
                branch: "branch".into(),
                live: Some(live_header_pane(42, state)),
                ..Default::default()
            },
            events(1),
            vec![],
            String::new(),
        );
        let layout = palette.layout(Viewport {
            cols: 90,
            rows: 11,
            ..Default::default()
        });
        let identity = &layout.agent.as_ref().unwrap().lines[0];
        for label in ["codex", status, "[42]"] {
            assert!(identity.text.contains(label), "{label}: {identity:?}");
        }
        palette.set_agent_target_lost(true);
        let offline = palette.layout(Viewport {
            cols: 80,
            rows: 10,
            ..Default::default()
        });
        let identity = &offline.agent.as_ref().unwrap().lines[0].text;
        assert!(
            identity.starts_with("Offline · Retrying") && identity.ends_with("[42]"),
            "{identity}"
        );
        palette.set_agent_target_lost(false);
        for host in [None, Some("user@雪-very-long-ssh-host.example.com")] {
            let view = palette.frame.agent_mut().unwrap();
            let pane = view.header.live.as_mut().unwrap();
            pane.process.agent.as_mut().unwrap().kind = "claude".into();
            pane.process.target = host
                .map(|host| PaneTarget::ssh(host).unwrap())
                .unwrap_or(PaneTarget::Local);
            let layout = palette.layout(Viewport {
                cols: 48,
                rows: 24,
                ..Default::default()
            });
            let agent = layout.agent.as_ref().unwrap();
            let identity = &agent.lines[0];
            assert!(identity.text.contains("claude"), "{identity:?}");
            assert!(identity.text.contains("[42]"), "{identity:?}");
            for line in &agent.lines {
                assert!(
                    line.text.width() <= layout.rect.cols - 2 * layout.border,
                    "{line:?}"
                );
                assert!(line.styles.is_empty() || line.styles.len() == line.text.chars().count());
            }
            let id_start = identity.text.find("[42]").unwrap();
            let id_index = identity.text[..id_start].chars().count();
            assert!(identity.styles[id_index..id_index + 4]
                .iter()
                .all(|style| style.color == Some(3) && !style.bold));
        }
    }
}

#[test]
fn quota_placement_respects_spacious_threshold_and_keeps_text_fallback() {
    use yinz_types::agent::control::{ProviderUsage, ProviderUsageStatus, ProviderUsageWindow};
    let mut palette = CommandPalette::default();
    let mut header = header();
    header.usage = Some(ProviderUsage {
        provider: "codex".into(),
        status: ProviderUsageStatus::Ok,
        observed_at_ms: None,
        plan: None,
        message: None,
        windows: vec![ProviderUsageWindow {
            label: "7d".into(),
            used_percent: 75.0,
            resets_at_ms: None,
        }],
    });
    palette.set_agent_history(header, events(2), vec![], String::new());
    for (cols, rows, image) in [
        (48, 24, true),
        (47, 24, false),
        (90, 14, false),
        (90, 30, true),
    ] {
        let mut layout = palette.layout(Viewport {
            x: 0,
            y: 0,
            cols,
            rows,
        });
        assert_eq!(layout.quota_image().is_some(), image, "{cols}x{rows}");
        assert!(layout
            .agent
            .as_ref()
            .unwrap()
            .lines
            .iter()
            .any(|l| l.text.contains("25%")));
        if let Some(quota) = layout.quota_image() {
            assert_eq!((quota.rect.cols, quota.rect.rows), (18, 2));
            assert!(quota.rect.x + 18 <= layout.rect.x + layout.rect.cols);
            layout.use_quota_image();
            assert!(!layout
                .agent
                .as_ref()
                .unwrap()
                .lines
                .iter()
                .any(|l| l.text.contains("25%")));
        }
    }
}

#[test]
fn quota_custom_windows_remain_visible_in_compact_and_graphical_palette_headers() {
    use yinz_types::agent::control::{ProviderUsage, ProviderUsageStatus, ProviderUsageWindow};
    for weekly in [false, true] {
        let mut header = header();
        let mut windows = vec![
            ProviderUsageWindow {
                label: "Daily limit".into(),
                used_percent: 30.0,
                resets_at_ms: Some(0),
            },
            ProviderUsageWindow {
                label: "Weekly Fable".into(),
                used_percent: 40.0,
                resets_at_ms: None,
            },
        ];
        if weekly {
            windows.push(ProviderUsageWindow {
                label: "7d".into(),
                used_percent: 75.0,
                resets_at_ms: None,
            });
        }
        header.usage = Some(ProviderUsage {
            provider: "codex".into(),
            status: ProviderUsageStatus::Error,
            observed_at_ms: Some(0),
            plan: None,
            message: None,
            windows,
        });
        let mut palette = CommandPalette::default();
        palette.set_agent_history(header, events(2), vec![], String::new());
        for rows in [14, 40] {
            let mut layout = palette.layout(Viewport {
                x: 0,
                y: 0,
                cols: 90,
                rows,
            });
            assert_eq!(layout.quota_image().is_some(), weekly && rows == 40);
            layout.use_quota_image();
            let text = layout
                .agent
                .as_ref()
                .unwrap()
                .lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            for label in ["Daily limit · 70%", "Fable · 60%", "stale", "reset due"] {
                assert!(text.contains(label), "{label}: {text}");
            }
            assert_eq!(
                text.contains(if rows == 40 { "Weekly" } else { "Weekly ·" }),
                weekly || rows == 40,
                "{text}"
            );
            let line = layout
                .agent
                .as_ref()
                .unwrap()
                .lines
                .iter()
                .find(|line| line.text.contains("Fable"))
                .unwrap();
            let width =
                layout.rect.cols - layout.border * 2 - layout.agent.as_ref().unwrap().padding * 2;
            assert_eq!(line.text.width(), width, "{text}");
            if weekly && rows == 40 {
                assert!(line.text.ends_with("Fable · 60%"), "{text}");
            }
        }
    }
}

#[test]
fn custom_quota_percentages_survive_graphical_header_clipping() {
    use yinz_types::agent::control::{ProviderUsage, ProviderUsageStatus, ProviderUsageWindow};
    for (label, expected) in [
        ("Weekly Sonnet", "Weekly Sonn · 100%"),
        (
            "Weekly Fable with a very long quota label",
            "Weekly Fabl · 100%",
        ),
        ("Weekly 界界界界 quota label", "Weekly 界界 · 100%"),
    ] {
        let mut header = header();
        header.usage = Some(ProviderUsage {
            provider: "claude".into(),
            status: ProviderUsageStatus::Ok,
            observed_at_ms: None,
            plan: None,
            message: None,
            windows: vec![
                ProviderUsageWindow {
                    label: "7d".into(),
                    used_percent: 25.0,
                    resets_at_ms: None,
                },
                ProviderUsageWindow {
                    label: label.into(),
                    used_percent: 0.0,
                    resets_at_ms: None,
                },
            ],
        });
        let mut palette = CommandPalette::default();
        palette.set_agent_history(header, events(2), vec![], String::new());
        let mut layout = palette.layout(Viewport {
            cols: 90,
            rows: 40,
            ..Default::default()
        });
        assert!(layout.quota_image().is_some());
        layout.use_quota_image();
        let agent = layout.agent.as_ref().unwrap();
        let custom = agent
            .lines
            .iter()
            .find(|line| line.text.ends_with(expected))
            .unwrap_or_else(|| {
                panic!(
                    "{label}: {:?}",
                    agent
                        .lines
                        .iter()
                        .map(|line| &line.text)
                        .collect::<Vec<_>>()
                )
            });
        assert_eq!(
            custom.text.width(),
            layout.rect.cols - layout.border * 2 - agent.padding * 2
        );
        assert_eq!(custom.styles.len(), custom.text.chars().count());
    }
}

#[test]
fn long_custom_quota_labels_stay_within_the_header() {
    use yinz_types::agent::control::{ProviderUsage, ProviderUsageStatus, ProviderUsageWindow};
    let mut header = header();
    header.usage = Some(ProviderUsage {
        provider: "codex".into(),
        status: ProviderUsageStatus::Ok,
        observed_at_ms: None,
        plan: None,
        message: None,
        windows: vec![
            ProviderUsageWindow {
                label: "7d".into(),
                used_percent: 25.0,
                resets_at_ms: None,
            },
            ProviderUsageWindow {
                label: "Weekly Fable with a very long 界 quota label".into(),
                used_percent: 40.0,
                resets_at_ms: None,
            },
        ],
    });
    for width in [1, 12, 28, 44, 90] {
        for full in [false, true] {
            let lines = agent_header(
                &header,
                width,
                10,
                full && width >= 44,
                false,
                HeaderWarning::None,
            )
            .lines;
            assert!(lines.iter().all(|line| line.text.width() <= width));
            assert!(lines
                .iter()
                .all(|line| line.styles.len() == line.text.chars().count()));
            if full && width >= 44 {
                let custom = lines
                    .iter()
                    .find(|line| line.text.contains("Weekly Fable"))
                    .unwrap();
                assert_eq!(custom.text.width(), width);
                assert!(custom.text.contains(" │ "));
                assert!(custom.text.ends_with(" · 60%"), "{custom:?}");
            }
        }
    }
}

fn controls_palette(prompt: bool) -> CommandPalette {
    let mut palette = CommandPalette::default();
    palette.push_view(42, "Agent".into());
    let mut actions = vec![
        action("Focus"),
        action("Latest / Refresh"),
        action("history-details"),
    ];
    if prompt {
        actions.push(action("history-prompt"));
    }
    palette.set_agent_history(header(), events(3), actions, String::new());
    palette
}

fn focus(palette: &CommandPalette) -> Focus {
    palette.frame.agent().unwrap().focus
}

#[test]
fn palette_agent_text_selection_respects_control_rectangles_and_reader_toggles() {
    for width in [26, 80] {
        let mut palette = controls_palette(true);
        for reader in [false, true] {
            if reader {
                palette.open_agent_reader(
                    "Details".into(),
                    "Reader **details** text".into(),
                    String::new(),
                );
            }
            let shown = palette.layout(Viewport {
                x: 4,
                y: 2,
                cols: width,
                rows: 36,
            });
            let agent = shown.agent.as_ref().unwrap();
            let position = |x: usize, y: usize| {
                Position::new(
                    (shown.rect.y + shown.border + y) as i32,
                    (shown.rect.x + shown.border + agent.padding + x) as u16,
                )
            };
            for widget in &agent.widgets {
                assert!(palette.mouse_control(&shown, position(widget.rect.x, widget.rect.y)));
            }
            let needle = if reader { "details" } else { "Event " };
            let (row, line) = agent
                .lines
                .iter()
                .enumerate()
                .find(|(_, line)| line.text.contains(needle))
                .unwrap();
            let byte = line.text.find(needle).unwrap();
            let start = position(line.text[..byte].width(), row);
            let end = Position::new(
                start.line() as i32,
                (start.column() + needle.width()) as u16,
            );
            assert!(!palette.mouse_control(&shown, start));
            let chunks = palette.chunks(&shown, &Style::default());
            let mut selection = super::super::PaletteSelection::default();
            selection.start(&shown, palette.frame.view, &chunks, start);
            selection.release(end);
            assert_eq!(
                selection.selected_text().as_deref(),
                Some(needle.trim_end())
            );
            let mut highlighted = chunks;
            selection.highlight(&mut highlighted, &Style::default());
            let chunk = highlighted
                .iter()
                .find(|chunk| chunk.y == start.line() as usize)
                .unwrap();
            let highlight = chunk.selection_and_colors().first().unwrap();
            assert_eq!(
                highlight.bg,
                Some(Style::default().colors.text_selected.base.into()),
                "the default theme and focused rows need an inverted text highlight"
            );
        }
    }

    let mut reader = view(0);
    reader.reader("prompt".into(), format!("<task-notification>\n<summary>finished</summary>\n<result>{}</result>\n</task-notification>", "content\n".repeat(20)), String::new());
    let shown = layout(&mut reader, 80, 20);
    let toggle = shown
        .lines
        .iter()
        .position(|line| line.text.starts_with(['▸', '▾']))
        .unwrap();
    assert!(shown.mouse_control(0, toggle));
    assert!(
        !shown.mouse_control(4, toggle),
        "text beside the toggle supports dragging"
    );
}

fn press(palette: &mut CommandPalette, key: BareKey) -> Outcome {
    palette.handle_key(KeyWithModifier::new(key))
}

#[test]
fn an_agent_page_shows_a_whole_error_until_the_next_input() {
    let error = "Send prompt: Agent has no conversation ID; refresh agent info before sending \
                 a prompt to it, or start another one";
    let words = |lines: &[MdLine]| -> String {
        let text: Vec<_> = lines.iter().map(|line| line.text.trim()).collect();
        text.join(" ")
    };
    for (cols, rows) in [(80, 24), (60, 20), (40, 12)] {
        let surface = Viewport {
            cols,
            rows,
            ..Default::default()
        };
        let mut palette = controls_palette(true);
        let agent = |palette: &mut CommandPalette| {
            let layout = palette.layout(surface);
            let rect = layout.rect;
            for chunk in palette.chunks(&layout, &Style::default()) {
                assert_eq!(chunk.width(), rect.cols);
            }
            (rect, layout.agent.unwrap())
        };
        let (rect, before) = agent(&mut palette);
        palette.set_error(error.into());
        let (with_error, after) = agent(&mut palette);
        assert_eq!(with_error, rect);
        assert_eq!(after.lines.len(), before.lines.len());
        assert!(words(&after.lines).contains(error), "{:?}", after.lines);
        let line = after.lines.last().unwrap();
        assert!(line.styles[0].error && !line.text.contains('…'));
        assert_eq!(after.lines[0].text, before.lines[0].text);
        // What the message covers cannot be clicked or typed in unseen.
        let first = after.lines.len()
            - after
                .lines
                .iter()
                .filter(|l| l.styles.iter().any(|s| s.error))
                .count();
        assert!(after.widgets.iter().all(|widget| widget.rect.y < first));
        assert!(after.hits[first..].iter().all(Option::is_none));

        // The next input leaves one line of it, which says that there is more.
        palette.scroll(true);
        let (_, read) = agent(&mut palette);
        let line = read.lines.last().unwrap();
        assert!(line.text.ends_with('…') && error.starts_with(line.text.trim_end_matches('…')));
        assert_eq!(read.widgets.len(), before.widgets.len());
    }
}

#[test]
fn search_expands_by_keyboard_or_click_and_escape_clears_before_back() {
    for activation in [BareKey::Enter, BareKey::Char(' ')] {
        let mut palette = controls_palette(true);
        assert_eq!(focus(&palette), Focus::Search);
        palette.insert_text("ignored");
        assert_eq!(palette.query(), "");
        press(&mut palette, activation);
        assert!(palette.frame.agent().unwrap().search_expanded);
        for ch in "jk".chars() {
            press(&mut palette, BareKey::Char(ch));
        }
        palette.insert_text(" needle");
        assert_eq!(palette.query(), "jk needle");
        // History filtering uses the ordinary query, even after Tab leaves the field.
        press(&mut palette, BareKey::Tab);
        assert_eq!(focus(&palette), Focus::Messages);
        palette.set_agent_history(
            header(),
            events(1),
            vec![action("history-prompt")],
            "Matching retained events".into(),
        );
        assert_eq!(palette.query(), "jk needle");
        assert_eq!(
            press(&mut palette, BareKey::Enter),
            Outcome::Activate("history:42:event:1".into())
        );
        assert_eq!(press(&mut palette, BareKey::Esc), Outcome::None);
        assert_eq!(palette.query(), "");
        assert_eq!(focus(&palette), Focus::Search);
        assert!(!palette.frame.agent().unwrap().search_expanded);
        assert_eq!(press(&mut palette, BareKey::Esc), Outcome::None);
        assert!(palette.is_root());
    }
    let mut palette = controls_palette(true);
    let layout = palette.layout(Viewport {
        x: 3,
        y: 2,
        cols: 80,
        rows: 28,
    });
    let widget = &layout.agent.as_ref().unwrap().widgets[0];
    let position = Position::new(
        (layout.rect.y + layout.border + widget.rect.y) as i32,
        (layout.rect.x + layout.border + layout.agent.as_ref().unwrap().padding + widget.rect.x)
            as u16,
    );
    assert_eq!(palette.click(&layout, position), Outcome::None);
    assert!(palette.frame.agent().unwrap().search_expanded);
    let layout = palette.layout(Viewport {
        cols: 80,
        rows: 28,
        ..Default::default()
    });
    assert!(palette.cursor(&layout).is_some());
}

#[test]
fn automatic_run_retarget_preserves_search_and_focus() {
    for tabs in 0..=2 {
        let mut palette = controls_palette(true);
        press(&mut palette, BareKey::Enter);
        palette.insert_text("needle");
        for _ in 0..tabs {
            press(&mut palette, BareKey::Tab);
        }
        let old_focus = focus(&palette);
        palette.agent_retarget_run();
        palette.set_agent_history(
            header(),
            events(1),
            vec![action("history-prompt")],
            String::new(),
        );
        assert_eq!(focus(&palette), old_focus);
        assert_eq!(palette.query(), "needle");
        assert!(palette.frame.agent().unwrap().search_expanded);
        assert_eq!(press(&mut palette, BareKey::Esc), Outcome::None);
        assert_eq!(palette.query(), "");
        assert_eq!(palette.frame.view, 42);
        assert_eq!(focus(&palette), Focus::Search);
        press(&mut palette, BareKey::Esc);
        assert!(palette.is_root());
    }
}

#[test]
fn tab_order_visits_every_control_and_reverses_with_unavailable_prompt_skipped() {
    for prompt in [true, false] {
        let mut palette = controls_palette(prompt);
        let mut targets = vec![Focus::Search, Focus::Messages];
        if prompt {
            targets.push(Focus::Prompt);
        }
        targets.extend([Focus::Action(0), Focus::Action(1), Focus::Action(2)]);
        for expected in targets.iter().cycle().skip(1).take(targets.len()) {
            press(&mut palette, BareKey::Tab);
            assert_eq!(focus(&palette), *expected);
        }
        for expected in targets.iter().rev() {
            palette.handle_key(KeyWithModifier::new(BareKey::Tab).with_shift_modifier());
            assert_eq!(focus(&palette), *expected);
        }
    }
}

#[test]
fn message_navigation_aliases_and_text_inputs_do_not_interfere() {
    for (up, down) in [
        (
            KeyWithModifier::new(BareKey::Up),
            KeyWithModifier::new(BareKey::Down),
        ),
        (
            KeyWithModifier::new(BareKey::Char('k')),
            KeyWithModifier::new(BareKey::Char('j')),
        ),
        (
            KeyWithModifier::new(BareKey::Char('p')).with_ctrl_modifier(),
            KeyWithModifier::new(BareKey::Char('n')).with_ctrl_modifier(),
        ),
    ] {
        let mut palette = controls_palette(true);
        press(&mut palette, BareKey::Enter);
        palette.insert_text("search");
        press(&mut palette, BareKey::Char('j'));
        press(&mut palette, BareKey::Char('k'));
        assert_eq!(palette.query(), "searchjk");
        press(&mut palette, BareKey::Tab);
        palette.handle_key(up);
        assert_eq!(
            press(&mut palette, BareKey::Enter),
            Outcome::Activate("history:42:event:2".into())
        );
        palette.insert_text("ignored");
        press(&mut palette, BareKey::Char('x'));
        palette.handle_key(down);
        assert_eq!(
            press(&mut palette, BareKey::Enter),
            Outcome::Activate("history:42:event:3".into())
        );
        press(&mut palette, BareKey::Tab);
        press(&mut palette, BareKey::Char('j'));
        press(&mut palette, BareKey::Char('k'));
        palette.insert_text(" prompt\nline");
        assert_eq!(palette.query(), "searchjk");
        let expected = Outcome::Submit {
            id: "history-prompt".into(),
            values: vec!["jk prompt\nline".into()],
        };
        assert_eq!(press(&mut palette, BareKey::Enter), expected);
        palette.set_error("Send failed".into());
        assert_eq!(press(&mut palette, BareKey::Enter), expected);
        assert!(palette.agent_prompt_sent());
        assert_eq!(press(&mut palette, BareKey::Enter), Outcome::None);
        assert!(palette.frame.error.is_none());
        assert_eq!(palette.frame.view, 42);
    }
}

#[test]
fn horizontal_buttons_have_separate_hits_and_focus_styles() {
    let mut palette = controls_palette(true);
    let surface = Viewport {
        x: 5,
        y: 4,
        cols: 80,
        rows: 28,
    };
    let layout = palette.layout(surface);
    let agent = layout.agent.as_ref().unwrap();
    let buttons: Vec<_> = agent
        .widgets
        .iter()
        .filter(|w| matches!(w.hit, Hit::Action(_)))
        .collect();
    assert_eq!(buttons.len(), 3);
    assert_eq!(buttons[0].rect.y, buttons[1].rect.y);
    for (index, button) in buttons[..2].iter().enumerate() {
        let x = layout.rect.x + layout.border + agent.padding + button.rect.x;
        let y = layout.rect.y + layout.border + button.rect.y;
        assert_eq!(
            palette.click(&layout, Position::new(y as i32, x as u16)),
            Outcome::Activate(["Focus", "Latest / Refresh"][index].into())
        );
        let layout = palette.layout(surface);
        let painted = palette.chunks(&layout, &Style::default());
        let row = painted.iter().find(|row| row.y == y).unwrap();
        assert_eq!(
            row.terminal_characters[x - layout.rect.x].styles.background,
            Some(Style::default().colors.ribbon_selected.background.into())
        );
        let other = buttons[1 - index];
        assert_ne!(
            row.terminal_characters[layout.border + agent.padding + other.rect.x]
                .styles
                .background,
            Some(Style::default().colors.ribbon_selected.background.into())
        );
    }
    press(&mut palette, BareKey::Left);
    assert_eq!(focus(&palette), Focus::Action(0));
    assert_eq!(
        press(&mut palette, BareKey::Char(' ')),
        Outcome::Activate("Focus".into())
    );
    press(&mut palette, BareKey::Right);
    assert_eq!(
        press(&mut palette, BareKey::Enter),
        Outcome::Activate("Latest / Refresh".into())
    );
    // A gap between adjacent buttons is not a hit on either button.
    assert_eq!(
        palette.click(
            &layout,
            Position::new(
                (layout.rect.y + layout.border + buttons[0].rect.y) as i32,
                (layout.rect.x + layout.border + agent.padding + buttons[0].rect.cols) as u16
            )
        ),
        Outcome::None
    );
}

#[test]
fn palette_messages_preserve_alignment_styles_and_literal_tool_text() {
    let now = agent_proto::agents::now_ms();
    let entries: Vec<_> = ["prompt", "message", "tool_call", "tool_result", "summary"]
        .into_iter()
        .enumerate()
        .map(|(i, kind)| HistoryEvent {
            range: None,
            revision: i as u64 + 1,
            tool_calls: 0,
            kind: kind.into(),
            created_at_ms: Some(now - 120_000),
            markdown: "**hello** 界\n\n- first\n- second".into(),
            time: String::new(),
            truncated: false,
        })
        .collect();
    let mut view = view(0);
    view.update(header(), entries, vec![], String::new());
    view.focus = Focus::Search;
    for width in [30, 60, 90] {
        let shown = layout(&mut view, width + 2, 80);
        let preview = |index| {
            shown
                .lines
                .iter()
                .zip(&shown.hits)
                .filter_map(|(line, hit)| {
                    matches!(hit, Some(Hit::Event(i)) if *i == index).then_some(line)
                })
                .collect::<Vec<_>>()
        };
        for index in [0, 1, 4] {
            let rows = preview(index);
            let first = rows[0];
            assert!(first.text.starts_with("  2m "), "{:?}", first.text);
            assert!(first.text.ends_with("hello 界"));
            assert!(rows[1].text.ends_with("• first"));
            assert!(rows[2].text.ends_with("• second"));
            let start = first.text.find("hello").unwrap();
            assert!(first.styles[start..start + 5]
                .iter()
                .all(|style| style.bold));
        }
        let prompt = preview(0)[0];
        assert_eq!(prompt.text.width(), width);
        assert_eq!(prompt.styles.last().unwrap().color, Some(0));
        let message = preview(1)[0];
        assert_eq!(message.text, "  2m hello 界");
        assert_eq!(message.styles.last().unwrap().color, Some(2));
        let summary = preview(4)[0];
        assert_eq!(summary.text, "  2m summary: hello 界");
        assert!(summary.styles[5].bold);

        for (index, label) in [(2, "tool_call"), (3, "tool_result")] {
            let rows = preview(index);
            assert_eq!(rows[0].text, format!("  2m {label}: **hello** 界"));
            assert!(rows[0].styles[5].dim);
            assert_eq!(rows[2].text, "     - first");
            assert_eq!(rows[3].text, "     - second");
        }
    }
}

#[test]
fn agent_info_control_render_snapshots() {
    for (name, tabs, expanded, cols) in [
        ("collapsed", 0, false, 70),
        ("expanded", 0, true, 70),
        ("messages", 1, false, 70),
        ("prompt", 2, false, 70),
        ("buttons", 4, false, 70),
        ("narrow", 4, false, 30),
    ] {
        let mut palette = controls_palette(true);
        if expanded {
            press(&mut palette, BareKey::Enter);
            palette.insert_text("controls");
        }
        for _ in 0..tabs {
            press(&mut palette, BareKey::Tab);
        }
        let layout = palette.layout(Viewport {
            cols,
            rows: 28,
            ..Default::default()
        });
        let text = palette
            .chunks(&layout, &Style::default())
            .iter()
            .map(|row| {
                row.terminal_characters
                    .iter()
                    .map(|c| c.character)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        insta::assert_snapshot!(format!("agent_info_{name}"), text);
    }
}

#[test]
fn input_cursors_and_wrapped_buttons_stay_inside_constrained_windows() {
    for cols in [1, 4, 8, 12, 20, 30, 50, 80] {
        for rows in [1, 4, 8, 12, 20] {
            let mut palette = controls_palette(true);
            palette.frame.agent_mut().unwrap().header.live = Some(yinz_types::data::PaneInfo {
                title: "task".into(),
                process: yinz_types::data::PaneInfoProcess {
                    agent: Some(yinz_types::agent::AgentInfo {
                        kind: "codex".into(),
                        state: yinz_types::agent::AgentState::Idle,
                        source: yinz_types::agent::AgentSource::Reported,
                        detail: None,
                        waiting_on: None,
                        wait_reason: None,
                        wait_needs_a_person: false,
                        cwd: None,
                        session_id: None,
                        run_id: None,
                    }),
                    ..Default::default()
                },
                ..Default::default()
            });
            let surface = Viewport {
                x: 3,
                y: 2,
                cols,
                rows,
            };
            press(&mut palette, BareKey::Enter);
            palette.insert_text(&"界jk ".repeat(30));
            for _ in 0..6 {
                let layout = palette.layout(surface);
                let agent = layout.agent.as_ref().unwrap();
                assert!(
                    agent.lines.len() <= rows.saturating_sub(layout.border * 2),
                    "{cols}x{rows}"
                );
                if rows >= 8 {
                    assert!(palette.frame.agent().unwrap().page > 0);
                }
                if focus(&palette) == Focus::Prompt {
                    assert!(palette.cursor(&layout).is_some(), "{cols}x{rows}");
                }
                if let Some((x, y)) = palette.cursor(&layout) {
                    assert!(layout.rect.contains(x, y));
                }
                for chunk in palette.chunks(&layout, &Style::default()) {
                    let text: String = chunk
                        .terminal_characters
                        .iter()
                        .map(|c| c.character)
                        .collect();
                    assert!(text.width() <= cols);
                }
                press(&mut palette, BareKey::Tab);
                palette.insert_text("jk");
            }
        }
    }
}

#[test]
fn balanced_header_keeps_usage_in_one_column_with_no_duplicate_values() {
    use yinz_types::agent::control::{ProviderUsage, ProviderUsageStatus, ProviderUsageWindow};
    let mut data = header();
    data.project = "yinz".into();
    data.branch = "command-palette".into();
    data.usage = Some(ProviderUsage {
        provider: "codex".into(),
        status: ProviderUsageStatus::Ok,
        observed_at_ms: None,
        plan: None,
        message: None,
        windows: vec![
            ProviderUsageWindow {
                label: "7d".into(),
                used_percent: 58.0,
                resets_at_ms: Some(0),
            },
            ProviderUsageWindow {
                label: "5h".into(),
                used_percent: 82.0,
                resets_at_ms: None,
            },
        ],
    });
    let grid = agent_header(&data, 78, 12, true, false, HeaderWarning::None);
    assert_eq!(grid.lines.len(), 6);
    let graphical = grid.graphical.as_ref().unwrap();
    assert_eq!(graphical.len(), 6);
    for lines in [&grid.lines, graphical] {
        for (row, line) in lines.iter().enumerate() {
            let (left, right) = line.text.split_once(" │ ").unwrap();
            assert_eq!(left.width(), 57);
            assert_eq!(right.width(), 18);
            assert!(!left.trim().is_empty());
            assert_eq!(line.styles.len(), line.text.chars().count());
            assert_eq!(
                right.trim().is_empty(),
                if std::ptr::eq(lines, graphical) {
                    (1..=2).contains(&row) || row >= 5
                } else {
                    row >= 4
                }
            );
        }
    }
    let text = grid
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for value in [
        "codex",
        "Agent task",
        "command-palette",
        "abc123",
        "42%",
        "18%",
        "reset due",
    ] {
        assert_eq!(text.matches(value).count(), 1, "{value}: {text}");
    }
    assert!(!text.contains("Updated"));
    assert!(grid.lines[2].text.ends_with("5hr · 18%"));
    assert!(graphical[3].text.ends_with("5hr · 18%"));
    insta::assert_snapshot!("agent_header_balanced_text", text);
    insta::assert_snapshot!(
        "agent_header_balanced_graphic_cells",
        graphical
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn balanced_header_missing_fields_and_unicode_stay_bounded() {
    for data in [
        HistoryHeader::default(),
        HistoryHeader {
            task: "界🦀 long task ".repeat(20),
            location: "/界/🦀/very-long-directory".repeat(20),
            session_id: "run archived-123".into(),
            ..header()
        },
    ] {
        for width in [0, 1, 12, 43, 44, 78] {
            for budget in [0, 1, 3, 6, 10] {
                let grid = agent_header(&data, width, budget, true, false, HeaderWarning::None);
                assert!(grid.lines.len() <= budget);
                assert!(grid.quota.is_none());
                for line in &grid.lines {
                    assert!(line.text.width() <= width, "{line:?}");
                    assert_eq!(line.styles.len(), line.text.chars().count());
                }
                if width >= 44 && budget >= 6 {
                    assert_eq!(grid.lines.len(), 6);
                    assert!(grid.lines[0].text.contains("Usage unavailable"));
                    assert!(grid.lines.iter().all(|l| l.text.contains(" │ ")));
                    if data.session_id.starts_with("run ") {
                        assert!(grid.lines[5].text.contains("Run: archived-123"));
                        assert!(grid.lines[1]
                            .text
                            .split_once(" │ ")
                            .unwrap()
                            .0
                            .trim_end()
                            .ends_with('…'));
                    }
                }
            }
        }
    }
}

#[test]
fn ribbon_buttons_follow_font_mode_and_theme_with_unicode_labels() {
    for arrow_fonts in [false, true] {
        let mut palette = controls_palette(true);
        let view = palette.frame.agent_mut().unwrap();
        view.actions = vec![action("界 Focus"), action("Details")];
        view.focus = Focus::Action(0);
        let surface = Viewport {
            cols: 80,
            rows: 28,
            ..Default::default()
        };
        let layout = palette.layout_with_arrow_fonts(surface, arrow_fonts);
        let agent = layout.agent.as_ref().unwrap();
        let style = Style::default();
        let chunks = palette.chunks(&layout, &style);
        for widget in agent
            .widgets
            .iter()
            .filter(|w| matches!(w.hit, Hit::Action(_)))
        {
            let row = &chunks[layout.border + widget.rect.y];
            let start = layout.border + agent.padding + widget.rect.x;
            let mut column = 0;
            let cells: Vec<_> = row
                .terminal_characters
                .iter()
                .filter(|c| {
                    let inside = (start..start + widget.rect.cols).contains(&column);
                    column += c.character.width().unwrap_or(0);
                    inside
                })
                .collect();
            let label = if widget.focused {
                "界 Focus"
            } else {
                "Details"
            };
            let expected = if arrow_fonts {
                format!(" {label} ")
            } else {
                format!(" {label} ")
            };
            assert_eq!(
                cells.iter().map(|c| c.character).collect::<String>(),
                expected
            );
            assert_eq!(widget.rect.cols, expected.width());
            let declaration = if widget.focused {
                style.colors.ribbon_selected
            } else {
                style.colors.ribbon_unselected
            };
            let label_cell = cells[if arrow_fonts { 2 } else { 1 }];
            assert_eq!(label_cell.styles.foreground, Some(declaration.base.into()));
            assert_eq!(
                label_cell.styles.background,
                Some(declaration.background.into())
            );
            if arrow_fonts {
                assert_eq!(
                    cells[0].styles.foreground,
                    Some(style.colors.text_unselected.background.into())
                );
                assert_eq!(
                    cells.last().unwrap().styles.foreground,
                    Some(declaration.background.into())
                );
                assert_eq!(
                    cells.last().unwrap().styles.background,
                    Some(style.colors.text_unselected.background.into())
                );
            }
            let index = match widget.hit {
                Hit::Action(index) => index,
                _ => unreachable!(),
            };
            for x in 0..widget.rect.cols {
                assert_eq!(
                    palette.click(
                        &layout,
                        Position::new(
                            (layout.rect.y + layout.border + widget.rect.y) as i32,
                            (layout.rect.x + start + x) as u16
                        )
                    ),
                    Outcome::Activate(["界 Focus", "Details"][index].into())
                );
            }
        }
    }
}

#[test]
fn backfill_preserves_tail_and_manual_anchor() {
    let mut view = view(0);
    view.update(
        header(),
        events(90).into_iter().skip(60).collect(),
        vec![],
        String::new(),
    );
    layout(&mut view, 80, 25);
    assert_eq!(view.offset, view.total.saturating_sub(view.page));
    view.scroll(false, 10);
    let anchor = view.anchor;
    view.update(header(), events(100), vec![], String::new());
    layout(&mut view, 80, 25);
    assert_eq!(view.anchor, anchor);
    assert!(!view.following);
    view.scroll(true, usize::MAX);
    view.update(header(), events(101), vec![], String::new());
    layout(&mut view, 60, 20);
    assert!(view.following);
    assert_eq!(view.offset, view.total.saturating_sub(view.page));
}

#[test]
fn mouse_selection_survives_background_history_updates() {
    let mut view = view(0);
    view.update(
        header(),
        events(4).into_iter().skip(1).collect(),
        vec![],
        String::new(),
    );
    let shown = layout(&mut view, 80, 40);
    assert!(view.following);
    let row = shown
        .hits
        .iter()
        .position(|hit| matches!(hit, Some(Hit::Event(1))))
        .unwrap();
    view.click(&shown, 20, row, &mut TextInput::default());
    assert!(!view.following);
    for count in [4, 5, 5] {
        view.update(header(), events(count), vec![], String::new());
        layout(&mut view, 80, 40);
        assert_eq!(
            key(&mut view, BareKey::Enter),
            Outcome::Activate("history:42:event:3".into())
        );
    }
}

fn ctrl_r(palette: &mut CommandPalette) -> Outcome {
    palette.handle_key(KeyWithModifier::new(BareKey::Char('r')).with_ctrl_modifier())
}

#[test]
fn ctrl_r_opens_past_prompts_only_from_an_available_focused_prompt() {
    let mut palette = controls_palette(true);
    assert_eq!(ctrl_r(&mut palette), Outcome::None, "search focus");
    press(&mut palette, BareKey::Tab);
    assert_eq!(ctrl_r(&mut palette), Outcome::None, "messages focus");
    press(&mut palette, BareKey::Tab);
    assert_eq!(focus(&palette), Focus::Prompt);
    assert_eq!(
        ctrl_r(&mut palette),
        Outcome::Activate(PROMPT_LIBRARY_ACTION.into())
    );
    press(&mut palette, BareKey::Tab);
    assert_eq!(ctrl_r(&mut palette), Outcome::None, "action focus");

    let mut unavailable = controls_palette(false);
    unavailable.frame.agent_mut().unwrap().focus = Focus::Prompt;
    assert_eq!(ctrl_r(&mut unavailable), Outcome::None);
    assert_eq!(unavailable.agent_prompt_text(), None);

    // Only Ctrl r: the plain letter is still typed into the draft.
    let mut typing = controls_palette(true);
    press(&mut typing, BareKey::Tab);
    press(&mut typing, BareKey::Tab);
    assert_eq!(press(&mut typing, BareKey::Char('r')), Outcome::None);
    assert_eq!(typing.agent_prompt_text().as_deref(), Some("r"));
}

#[test]
fn a_recalled_prompt_drops_rejected_controls_and_undo_restores_the_draft() {
    let mut palette = controls_palette(true);
    press(&mut palette, BareKey::Tab);
    press(&mut palette, BareKey::Tab);
    palette.insert_text("old draft");
    palette.set_agent_prompt("one\r\ntwo\tthree\x1b");
    assert_eq!(
        palette.agent_prompt_text().as_deref(),
        Some("one\ntwo\tthree")
    );

    let undo = KeyWithModifier::new(BareKey::Char('z')).with_ctrl_modifier();
    palette.handle_key(undo.clone());
    palette.handle_key(undo);
    assert_eq!(palette.agent_prompt_text().as_deref(), Some("old draft"));
}

#[test]
fn multiline_paste_is_one_edit_and_modified_enter_never_submits() {
    let mut palette = controls_palette(true);
    press(&mut palette, BareKey::Tab);
    press(&mut palette, BareKey::Tab);
    press(&mut palette, BareKey::Char('a'));
    palette.insert_text("\r\nb\r\tc\u{1b}");
    assert_eq!(palette.agent_prompt_text().as_deref(), Some("a\nb\n\tc"));
    palette.handle_key(KeyWithModifier::new(BareKey::Char('z')).with_ctrl_modifier());
    assert_eq!(palette.agent_prompt_text().as_deref(), Some("a"));
    palette.handle_key(KeyWithModifier::new(BareKey::Char('y')).with_ctrl_modifier());
    let enter = KeyWithModifier::new(BareKey::Enter);
    for key in [
        enter.clone().with_shift_modifier(),
        enter.clone().with_ctrl_modifier(),
        enter.with_alt_modifier(),
    ] {
        assert_eq!(palette.handle_key(key), Outcome::None);
    }
    press(&mut palette, BareKey::Char('d'));
    assert_eq!(
        press(&mut palette, BareKey::Enter),
        Outcome::Submit {
            id: "history-prompt".into(),
            values: vec!["a\nb\n\tc\n\nd".into()],
        }
    );
}

#[test]
fn multiline_prompt_scrolls_reflows_and_keeps_the_cursor_column_across_blank_lines() {
    let mut palette = controls_palette(true);
    let view = palette.frame.agent_mut().unwrap();
    view.focus = Focus::Prompt;
    view.set_prompt("First\nSecond\nThird\n界abc\n\n123");
    let bottom = layout(view, 40, 20);
    let (x, y) = bottom.cursor.unwrap();
    assert_eq!(x, "Prompt: [ 123".width());
    assert!(bottom.lines[y - 3].text.contains("↑ Third↵"));
    assert!(bottom.lines[y].text.contains("[ 123"));
    assert!(view.page > 0);
    key(view, BareKey::Up);
    assert_eq!(layout(view, 40, 20).cursor.unwrap().0, 10);
    key(view, BareKey::Up);
    let middle = layout(view, 40, 20);
    assert_eq!(middle.cursor.unwrap().0, x);
    assert!(middle.lines.iter().any(|line| line.text.ends_with(" ↓")));
    key(view, BareKey::Char('!'));
    assert!(view.prompt.get_text().contains("界a!bc"));
    key(view, BareKey::Home);
    let top = layout(view, 20, 10);
    let (x, y) = top.cursor.unwrap();
    assert_eq!(x, 10);
    assert!(top.lines[y].text.starts_with("Prompt: [ First↵"));
    assert!(top.lines[y + 1].text.ends_with("Second↵↓"));
    assert!(view.page > 0);
}

#[test]
fn prompt_keeps_joined_emoji_text_and_marks_breaks_on_full_rows() {
    let mut palette = controls_palette(true);
    let view = palette.frame.agent_mut().unwrap();
    view.focus = Focus::Prompt;
    view.set_prompt("👩‍💻abc\n123456\n");
    let shown = layout(view, 20, 20); // Six editable cells.
    let (x, y) = shown.cursor.unwrap();
    assert_eq!(x, 10);
    assert_eq!(shown.lines[y - 3].text, "Prompt: [ 👩‍💻ab ]");
    assert!(shown.lines[y - 2].text.starts_with("        [ c↵"));
    assert_eq!(shown.lines[y - 1].text, "        [ 123456↵]");
    key(view, BareKey::Left);
    assert_eq!(layout(view, 20, 20).cursor, Some((16, y - 1)));
    view.click(&shown, 11, y - 2, &mut TextInput::default());
    key(view, BareKey::Char('!'));
    assert_eq!(view.prompt.get_text(), "👩‍💻abc!\n123456\n");
}

#[test]
fn prompt_soft_wrap_uses_screen_columns_for_clicks_and_vertical_movement() {
    let mut palette = controls_palette(true);
    let view = palette.frame.agent_mut().unwrap();
    view.focus = Focus::Prompt;
    view.set_prompt("12345 界abcd");
    // Six text cells per row. The full last row leaves a new row for the cursor.
    let shown = layout(view, 20, 20);
    let (x, y) = shown.cursor.unwrap();
    assert_eq!(x, 10);
    assert!(shown.lines[y - 2].text.starts_with("Prompt: [ 12345 "));
    assert!(shown.lines[y - 1].text.starts_with("        [ 界abcd"));
    view.click(&shown, x + 1, y - 1, &mut TextInput::default());
    assert_eq!(view.prompt.get_cursor_position(), 6);
    view.click(&shown, x + 2, y - 1, &mut TextInput::default());
    assert_eq!(view.prompt.get_cursor_position(), 7);
    key(view, BareKey::Up);
    assert_eq!(view.prompt.get_cursor_position(), 2);
    key(view, BareKey::Down);
    assert_eq!(view.prompt.get_cursor_position(), 7);
    let wide = layout(view, 42, 20);
    assert_eq!(wide.cursor.unwrap().0, x + 8);
    assert!(wide.lines[wide.cursor.unwrap().1]
        .text
        .contains("12345 界abcd"));
}

#[test]
fn a_recalled_prompt_shows_each_line_and_remains_editable() {
    let mut palette = controls_palette(true);
    press(&mut palette, BareKey::Tab);
    press(&mut palette, BareKey::Tab);
    palette.insert_text("old draft");
    palette.set_agent_prompt("one\ntwo");
    assert_eq!(palette.agent_prompt_text().as_deref(), Some("one\ntwo"));

    let shown = layout(palette.frame.agent_mut().unwrap(), 42, 20);
    let (x, y) = shown.cursor.unwrap();
    assert!(shown.lines[y - 1].text.starts_with("Prompt: [ one↵"));
    assert!(shown.lines[y].text.starts_with("        [ two"));
    assert_eq!(x, "        [ two".width());

    press(&mut palette, BareKey::Char('!'));
    assert_eq!(
        press(&mut palette, BareKey::Enter),
        Outcome::Submit {
            id: "history-prompt".into(),
            values: vec!["one\ntwo!".into()],
        }
    );
}

#[test]
fn paging_then_shrinking_selects_and_opens_the_visible_revision() {
    let mut view = view(0);
    let mut short = events(100);
    for event in &mut short {
        event.markdown = format!("Event {}", event.revision);
    }
    view.update(header(), short, vec![], String::new());
    layout(&mut view, 70, 30);
    key(&mut view, BareKey::PageUp);
    let (revision, _) = view.anchor.unwrap();
    assert!(view.events[view.selected].data.revision > revision);
    let shown = layout(&mut view, 28, 2);
    assert_eq!(view.events[view.selected].data.revision, revision);
    assert!(shown
        .hits
        .iter()
        .zip(&shown.selected)
        .any(|(hit, selected)| *selected
            && matches!(hit, Some(Hit::Event(i)) if *i == view.selected)));
    assert_eq!(
        key(&mut view, BareKey::Enter),
        Outcome::Activate(format!("history:42:event:{revision}"))
    );
}

#[test]
fn find_restores_markdown_block_and_position_after_reflow() {
    for (prefix, offset, restored) in [("", 2, 2), ("> ", 12, 22)] {
        let mut view = view(0);
        let before = if prefix.is_empty() { 0 } else { 580 };
        view.reader(
            "message".into(),
            format!(
                "---\n\n{prefix}{}HERE{}needle",
                "x".repeat(before),
                "y".repeat(3000)
            ),
            String::new(),
        );
        layout(&mut view, 62, 12);
        view.scroll(true, offset);
        assert!(layout(&mut view, 62, 12).lines[2].text.contains("HERE"));
        key(&mut view, BareKey::Char('/'));
        view.insert_text(&mut TextInput::default(), "needle");
        assert!(layout(&mut view, 32, 12)
            .lines
            .last()
            .unwrap()
            .text
            .starts_with("1/1"));
        assert!(view.back(&mut TextInput::default()));
        let shown = layout(&mut view, 32, 12);
        assert_eq!(view.reader.as_ref().unwrap().offset, restored);
        assert!(shown.lines[2].text.contains("HERE"));
    }
}

#[test]
fn find_restores_table_record_across_grid_and_labelled_layouts() {
    let mut table = String::from("A|B|C|D|E|F|G|H|I|J\n-|-|-|-|-|-|-|-|-|-\n");
    for letter in 'A'..='Z' {
        table.push_str(&format!("{letter}|x|x|x|x|x|x|x|x|x\n"));
    }
    table.push_str(&format!("\n{}needle", "z".repeat(1200)));
    // In the grid there are two header lines. Each labelled record takes
    // ten lines plus a gap. Start the reverse trip inside the same record.
    for (from, to, offset, before, after) in
        [(62, 32, 22, "U │", "A: U"), (32, 62, 227, "H: x", "U │")]
    {
        let mut view = view(0);
        view.reader("message".into(), table.clone(), String::new());
        layout(&mut view, from, 11);
        view.scroll(true, offset);
        assert!(layout(&mut view, from, 11).lines[2]
            .text
            .starts_with(before));
        key(&mut view, BareKey::Char('/'));
        view.insert_text(&mut TextInput::default(), "needle");
        assert!(layout(&mut view, to, 11)
            .lines
            .last()
            .unwrap()
            .text
            .starts_with("1/1"));
        assert!(view.back(&mut TextInput::default()));
        let shown = layout(&mut view, to, 11);
        assert!(
            shown.lines[2].text.starts_with(after),
            "{:?}",
            shown.lines[2].text
        );
    }
}

#[test]
fn find_restores_a_later_standalone_label_to_its_grid_record() {
    let mut items = String::from("Label|B|C\n-|-|-\n");
    for row in 1..=40 {
        items.push_str(&format!("item{row:02}|x|y\n"));
    }
    let mut questions =
        String::from("Restart required after move|B|C|D|E|F|G|H|I\n-|-|-|-|-|-|-|-|-\n");
    for row in 1..=30 {
        questions.push_str(&format!("R{row:02}|1|2|3|4|5|6|7|8\n"));
    }
    for (table, from, to, offset, label, expected) in [
        (items, 12, 30, 100, "Label:", "item21"),
        (
            questions,
            32,
            80,
            110,
            "Restart required after move:",
            "R11",
        ),
    ] {
        let surface = |cols| Viewport {
            cols,
            rows: 13,
            ..Default::default()
        };
        let mut palette = CommandPalette::default();
        palette.open_agent_reader("message".into(), table + "\nneedle", String::new());
        palette.layout(surface(from));
        for _ in 0..offset {
            press(&mut palette, BareKey::Down);
        }
        let before = palette.layout(surface(from)).agent.unwrap();
        assert_eq!(before.lines[2].text, label);
        assert_eq!(before.lines[3].text, expected);
        press(&mut palette, BareKey::Char('/'));
        palette.insert_text("needle");
        assert!(palette
            .layout(surface(to))
            .agent
            .unwrap()
            .selected
            .contains(&true));
        press(&mut palette, BareKey::Esc);
        let restored = palette.layout(surface(to)).agent.unwrap();
        assert!(
            restored.lines[2].text.starts_with(expected),
            "{:?}",
            restored.lines[2].text
        );
    }
}

#[test]
fn find_restores_wrapped_table_headings_and_repeated_labels() {
    let heading = format!(
        "{}HERE{}|B|C\n-|-|-\nx|y|z\n\n{}needle",
        "a".repeat(80),
        "b".repeat(24),
        "z".repeat(240),
    );
    let question = "Restart required after move|B|C|D|E|F|G|H|I\n\
                    -|-|-|-|-|-|-|-|-\n\
                    No|1|2|3|4|5|6|7|8\n\
                    Yes|9|10|11|12|13|14|15|needle";
    for (source, from, to, offset, expected, answer) in [
        (heading.as_str(), 16, 12, 20, "HERE", None),
        (heading.as_str(), 12, 16, 10, "HERE", None),
        (heading.as_str(), 12, 9, 10, "HERE", None),
        (
            question,
            32,
            34,
            0,
            "Restart required after move:",
            Some("No"),
        ),
        (
            question,
            34,
            32,
            11,
            "Restart required after move:",
            Some("Yes"),
        ),
    ] {
        let mut palette = CommandPalette::default();
        palette.open_agent_reader("message".into(), source.into(), String::new());
        let surface = |cols| Viewport {
            cols,
            rows: 13,
            ..Default::default()
        };
        palette.layout(surface(from));
        for _ in 0..offset {
            press(&mut palette, BareKey::Down);
        }
        let before = palette.layout(surface(from)).agent.unwrap();
        assert!(
            before.lines[2].text.contains(expected),
            "{:?}",
            before.lines[2].text
        );
        press(&mut palette, BareKey::Char('/'));
        palette.insert_text("needle");
        let find = palette.layout(surface(to)).agent.unwrap();
        // At five content columns the footer only fits Esc.
        assert!(find.selected.contains(&true));
        press(&mut palette, BareKey::Esc);
        let restored = palette.layout(surface(to)).agent.unwrap();
        assert!(
            restored.lines[2].text.contains(expected),
            "{from} to {to}: {:?}",
            restored.lines[2].text
        );
        if let Some(answer) = answer {
            assert_eq!(restored.lines[3].text, answer);
        }
    }
}

#[test]
fn find_restores_a_wrapped_value_in_a_later_table_column() {
    // Column B gets four cells in the grid and eight in the record,
    // where its label wraps separately. The first column ends on band one.
    for (from, to, offset) in [(14, 10, 4), (10, 14, 3)] {
        let mut view = view(0);
        view.reader(
            "message".into(),
            format!("A|B|C\n-|-|-\nx|abcdefghHERE{}needle|y", "z".repeat(200)),
            String::new(),
        );
        layout(&mut view, from, 11);
        view.scroll(true, offset);
        assert!(layout(&mut view, from, 11).lines[2].text.contains("HERE"));
        key(&mut view, BareKey::Char('/'));
        view.insert_text(&mut TextInput::default(), "needle");
        layout(&mut view, to, 11);
        assert!(view.back(&mut TextInput::default()));
        let restored = layout(&mut view, to, 11);
        assert!(
            restored.lines[2].text.contains("HERE"),
            "{:?}",
            restored.lines[2].text
        );
    }
}

#[test]
fn offline_warning_survives_short_and_empty_timelines_until_recovery() {
    for (rows, count) in [(1, 1), (1, 0), (10, 1), (10, 0), (24, 0), (24, 1)] {
        let mut palette = controls_palette(true);
        let mut live = header();
        live.live = Some(Default::default());
        palette.set_agent_history(live, events(count), vec![action("Focus")], String::new());
        let surface = Viewport {
            cols: 80,
            rows,
            ..Default::default()
        };
        palette.set_agent_target_lost(true);
        for _ in 0..2 {
            let shown = palette.layout(surface).agent.unwrap();
            assert!(
                shown
                    .lines
                    .iter()
                    .any(|l| l.text.contains("Offline · Retrying")),
                "height {rows}, events {count}"
            );
            assert!(!shown.lines.iter().any(|l| l.text.contains("Following")));
            press(&mut palette, BareKey::End);
        }
        palette.set_agent_target_lost(false);
        let shown = palette.layout(surface).agent.unwrap();
        assert!(!shown.lines.iter().any(|l| l.text.contains("Offline")));
    }
    // With just two inner rows the focused button and event fill the body.
    let mut palette = controls_palette(true);
    palette.set_agent_target_lost(true);
    palette.frame.agent_mut().unwrap().focus = Focus::Action(0);
    let shown = palette
        .layout(Viewport {
            cols: 80,
            rows: 4,
            ..Default::default()
        })
        .agent
        .unwrap();
    assert!(shown.title.contains("Offline · Retrying"));
    assert!(shown.widgets.iter().any(|w| w.focused));
}

#[test]
fn focused_resume_is_visible_even_on_short_archive_surfaces() {
    let mut palette = controls_palette(false);
    let view = palette.frame.agent_mut().unwrap();
    view.actions = vec![action("Resume"), action("history-details")];
    press(&mut palette, BareKey::Tab);
    press(&mut palette, BareKey::Tab);
    for rows in 1..=9 {
        let shown = palette
            .layout(Viewport {
                cols: 80,
                rows,
                ..Default::default()
            })
            .agent
            .unwrap();
        let focused = shown.widgets.iter().find(|w| w.focused).unwrap();
        assert!(matches!(focused.hit, Hit::Action(0)));
        assert!(
            shown.lines[focused.rect.y].text.contains("Resume"),
            "height {rows}"
        );
    }
    for rows in 5..=7 {
        let short = Viewport {
            cols: 80,
            rows,
            ..Default::default()
        };
        for key in [BareKey::Enter, BareKey::Char(' ')] {
            // Starting a Resume clears the previous error before the reply.
            palette.clear_error();
            palette.set_error("Archive temporarily unavailable. ".repeat(6));
            let covered = palette.layout(short).agent.unwrap();
            assert!(!covered.widgets.iter().any(|w| w.focused));
            assert_eq!(press(&mut palette, key), Outcome::None);
            let visible = palette.layout(short).agent.unwrap();
            assert!(visible.widgets.iter().any(|w| w.focused), "height {rows}");
            assert_eq!(press(&mut palette, key), Outcome::Activate("Resume".into()));
        }
    }
}

#[test]
fn find_restores_the_passage_after_tool_reflow() {
    let mut view = view(0);
    view.reader(
        "tool_result".into(),
        format!("{}HERE{}needle", "x".repeat(600), "界".repeat(4500)),
        String::new(),
    );
    layout(&mut view, 62, 12);
    view.scroll(true, 10);
    assert!(layout(&mut view, 62, 12)
        .lines
        .iter()
        .any(|line| line.text.starts_with("HERE")));
    key(&mut view, BareKey::Char('/'));
    view.insert_text(&mut TextInput::default(), "needle");
    assert!(layout(&mut view, 32, 12)
        .lines
        .last()
        .unwrap()
        .text
        .starts_with("1/1"));
    assert!(view.back(&mut TextInput::default()));
    let restored = layout(&mut view, 32, 12);
    assert_eq!(view.reader.as_ref().unwrap().offset, 20);
    assert!(restored
        .lines
        .iter()
        .any(|line| line.text.starts_with("HERE")));
}

#[test]
fn button_help_explains_activation_and_respects_draft_only_mode() {
    let mut palette = controls_palette(true);
    let view = palette.frame.agent_mut().unwrap();
    view.header.live = Some(Default::default());
    view.focus = Focus::Action(0);
    key(view, BareKey::Char('?'));
    let sheet = &view.reader.as_ref().unwrap().source;
    assert!(sheet.contains("Enter or Space runs the selected action"));
    assert!(sheet.contains("Collapsed Search or Messages"));
    assert!(sheet.contains("Draft only"));
    assert!(!sheet.contains("Enter sends"));
    assert!(view.back(&mut TextInput::default()));
    assert_eq!(view.focus, Focus::Action(0));
}

#[test]
fn search_before_first_render_restores_the_hit_in_view() {
    let mut view = view(50);
    view.select_revision(48);
    view.search_pending(true);
    view.search_pending(false);
    view.newest = true;
    view.update(header(), events(50), vec![], String::new());
    let shown = layout(&mut view, 50, 15);
    assert_eq!(view.selected, 47);
    assert!(shown
        .hits
        .iter()
        .any(|hit| matches!(hit, Some(Hit::Event(47)))));
}

#[test]
fn pending_run_search_has_no_stale_activation_or_hint() {
    let mut palette = controls_palette(true);
    press(&mut palette, BareKey::Char('/'));
    palette.insert_text("needle");
    palette.agent_search_pending();
    press(&mut palette, BareKey::Enter);
    let view = palette.frame.agent_mut().unwrap();
    let shown = layout(view, 70, 24);
    assert!(shown
        .lines
        .iter()
        .any(|l| l.text.contains("Searching history")));
    assert!(!shown
        .lines
        .iter()
        .any(|l| l.text.contains("Enter Context") || l.text.contains("Event 1")));
    assert_eq!(key(view, BareKey::Enter), Outcome::None);
}

#[test]
fn reader_find_includes_tool_output_and_highlights_across_wraps_and_resizes() {
    let mut view = view(0);
    view.reader(
        "tool_result".into(),
        format!("{}İ界.b?", "line\n".repeat(16)),
        format!("{}İ界.a? and 界.A?", "x".repeat(13)),
    );
    key(&mut view, BareKey::Char('/'));
    view.insert_text(&mut TextInput::default(), "界.A?");
    let highlighted = |shown: &AgentLayout| -> String {
        shown
            .lines
            .iter()
            .flat_map(|l| {
                l.text
                    .chars()
                    .zip(&l.styles)
                    .filter_map(|(ch, style)| (style.color == Some(0) && style.bold).then_some(ch))
            })
            .collect()
    };
    // The source's İ lowercases to two scalars. The match must still align, even
    // where only the first few characters of it fit on the current line.
    let first = layout(&mut view, 19, 11);
    assert_eq!(highlighted(&first), "界.a?");
    assert_eq!(first.selected.iter().filter(|s| **s).count(), 2);
    assert!(first.lines.last().unwrap().text.starts_with("1/2"));
    assert!(first.cursor.is_some());
    key(&mut view, BareKey::Enter);
    let second = layout(&mut view, 60, 11);
    assert_eq!(highlighted(&second), "界.A?");
    assert!(second.lines.last().unwrap().text.starts_with("2/2"));
    key(&mut view, BareKey::Down);
    assert_eq!(highlighted(&layout(&mut view, 60, 11)), "界.a?");
    key(&mut view, BareKey::Up);
    assert_eq!(highlighted(&layout(&mut view, 19, 11)), "界.A?");
    key(&mut view, BareKey::Char('x'));
    let missing = layout(&mut view, 60, 11);
    assert_eq!(highlighted(&missing), "");
    assert!(missing.lines.last().unwrap().text.starts_with("No matches"));
}

#[test]
fn local_find_restores_details_without_changing_the_run_query_or_prompt() {
    let mut palette = controls_palette(true);
    press(&mut palette, BareKey::Enter);
    palette.insert_text("history filter");
    press(&mut palette, BareKey::Tab);
    press(&mut palette, BareKey::Tab);
    palette.insert_text("unfinished draft");
    palette.open_agent_reader(
        "Details".into(),
        format!("{}only once", "line\n".repeat(100)),
        String::new(),
    );
    let surface = Viewport {
        cols: 68,
        rows: 18,
        ..Default::default()
    };
    palette.layout(surface);
    palette.scroll(true);
    let before = palette.layout(surface).agent.unwrap();
    assert!(before.lines.last().unwrap().text.contains("/ Find"));
    assert!(before.lines.last().unwrap().text.starts_with("4–"));
    assert!(!before.lines.last().unwrap().text.contains("Toggle"));
    press(&mut palette, BareKey::Char('/'));
    palette.insert_text("ONLY ONCE");
    let found = palette.layout(surface).agent.unwrap();
    assert!(found.lines.last().unwrap().text.contains("1/1"));
    assert!(found.lines.iter().any(|l| l.text == "only once"));
    assert_eq!(press(&mut palette, BareKey::Esc), Outcome::None);
    assert_eq!(palette.layout(surface).agent.unwrap().lines, before.lines);
    assert_eq!(press(&mut palette, BareKey::Esc), Outcome::None);
    assert!(palette.frame.agent().unwrap().reader.is_none());
    assert_eq!(palette.query(), "history filter");
    assert_eq!(
        palette.agent_prompt_text().as_deref(),
        Some("unfinished draft")
    );
}

#[test]
fn reader_find_reaches_closed_sections_without_toggling_them_and_raw_disables_folds() {
    let mut view = view(0);
    view.reader(
        "prompt".into(),
        "<task-notification>\n<summary>done</summary>\n<result>one\nsecret\nthree</result>\n</task-notification>".into(),
        String::new()
    );
    let original = layout(&mut view, 80, 16);
    assert!(original.lines.last().unwrap().text.contains("v Raw"));
    assert!(!original.lines.iter().any(|l| l.text.contains("secret")));
    key(&mut view, BareKey::Char('/'));
    for ch in "SECRET".chars() {
        key(&mut view, BareKey::Char(ch));
    }
    let found = layout(&mut view, 80, 16);
    assert!(found.lines.last().unwrap().text.starts_with("1/1"));
    assert!(found.lines.iter().any(|l| l.text == "secret"));
    assert!(found.hits.iter().all(Option::is_none));
    assert!(view.back(&mut TextInput::default()));
    assert_eq!(layout(&mut view, 80, 16).lines, original.lines);
    key(&mut view, BareKey::Char('v'));
    let raw = layout(&mut view, 80, 16);
    assert!(raw.lines.iter().any(|l| l.text == "<task-notification>"));
    assert!(raw.lines.last().unwrap().text.contains("v Sections"));
    assert!(!raw.lines.last().unwrap().text.contains("Toggle"));
    key(&mut view, BareKey::Char('j'));
    key(&mut view, BareKey::Enter);
    key(&mut view, BareKey::Char('v'));
    assert_eq!(layout(&mut view, 80, 16).lines, original.lines);
}

#[test]
fn reader_find_input_clicks_match_the_visible_unicode_cursor_at_each_width() {
    for width in [12, 22, 48] {
        let mut view = view(0);
        view.reader("message".into(), "body".into(), String::new());
        key(&mut view, BareKey::Char('/'));
        view.insert_text(&mut TextInput::default(), "界b");
        let shown = layout(&mut view, width, 12);
        let end = shown.cursor.unwrap().0;
        assert!(shown.mouse_control(end - 1, 0));
        view.click(&shown, end - 1, 0, &mut TextInput::default());
        key(&mut view, BareKey::Char('a'));
        let edited = layout(&mut view, width, 12);
        assert!(edited.lines[0].text.contains("界ab"));
    }
}

#[test]
fn timeline_shortcuts_follow_focus_and_leave_editor_text_literal() {
    let mut palette = controls_palette(true);
    let view = palette.frame.agent_mut().unwrap();
    view.actions[0] = action("history-focus");
    let ctrl_enter = KeyWithModifier::new(BareKey::Enter).with_ctrl_modifier();
    assert_eq!(
        palette.handle_key(ctrl_enter.clone()),
        Outcome::Activate("history-focus".into())
    );
    press(&mut palette, BareKey::Char('?'));
    let view = palette.frame.agent_mut().unwrap();
    assert_eq!(view.reader.as_ref().unwrap().header, "Agent keys");
    let shown = layout(view, 80, 40);
    assert!(shown.lines.iter().any(|l| l.text.contains("Ctrl+Enter")));
    press(&mut palette, BareKey::Esc);
    assert_eq!(focus(&palette), Focus::Search);
    press(&mut palette, BareKey::Char('d'));
    assert_eq!(
        palette
            .frame
            .agent()
            .unwrap()
            .reader
            .as_ref()
            .unwrap()
            .header,
        "Details"
    );
    press(&mut palette, BareKey::Esc);
    press(&mut palette, BareKey::Char('/'));
    for c in "p?d[]/".chars() {
        press(&mut palette, BareKey::Char(c));
    }
    assert_eq!(palette.query(), "p?d[]/");
    assert_eq!(press(&mut palette, BareKey::Enter), Outcome::None);
    assert_eq!(focus(&palette), Focus::Messages);
    press(&mut palette, BareKey::Char('p'));
    for c in "p?d[]/".chars() {
        press(&mut palette, BareKey::Char(c));
    }
    assert_eq!(palette.handle_key(ctrl_enter), Outcome::None);
    assert_eq!(palette.agent_prompt_text().as_deref(), Some("p?d[]/"));
    let mut archived = controls_palette(false);
    press(&mut archived, BareKey::Char('p'));
    assert_eq!(focus(&archived), Focus::Search);
    assert_eq!(
        archived.handle_key(KeyWithModifier::new(BareKey::Enter).with_ctrl_modifier()),
        Outcome::None
    );
}

#[test]
fn timeline_prompt_jumps_pause_and_end_resumes_with_live_counts() {
    let mut view = view(0);
    view.focus = Focus::Search;
    let mut conversation = events(20);
    for i in [2, 10] {
        conversation[i].kind = "prompt".into();
    }
    let mut header = header();
    header.live = Some(Default::default());
    view.update(header.clone(), conversation.clone(), vec![], String::new());
    assert!(view.timeline_rule(70).text.contains("Following · 20/20"));
    for (ch, expected) in [('[', 10), ('[', 2), ('[', 2), (']', 10), (']', 10)] {
        key(&mut view, BareKey::Char(ch));
        let shown = layout(&mut view, 70, 20);
        assert_eq!(view.focus, Focus::Messages);
        assert_eq!(view.selected, expected);
        assert!(shown
            .hits
            .iter()
            .any(|hit| matches!(hit, Some(Hit::Event(i)) if *i == expected)));
    }
    conversation.push(events(21).pop().unwrap());
    view.update(header, conversation, vec![], String::new());
    let status = view.timeline_rule(70).text;
    assert!(
        status.contains("Paused · 11/21 · End ↓ · prompt · 10:00"),
        "{status}"
    );
    key(&mut view, BareKey::End);
    assert!(view.timeline_rule(70).text.contains("Following · 21/21"));
    key(&mut view, BareKey::PageUp);
    let shown = layout(&mut view, 70, 20);
    assert!(shown
        .hits
        .iter()
        .any(|hit| matches!(hit, Some(Hit::Event(i)) if *i == view.selected)));
    let revision = view.events[view.selected].data.revision;
    assert_eq!(
        key(&mut view, BareKey::Enter),
        Outcome::Activate(format!("history:42:event:{revision}"))
    );
}
