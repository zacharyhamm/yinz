use super::*;
use unicode_width::UnicodeWidthStr;
use yinz_types::{
    agent::{AgentInfo, AgentSource, AgentState},
    command::PaneTarget,
    data::{PaneId, PaneInfo, PaneInfoProcess},
    internal_ids::TerminalId,
};

fn pane(state: AgentState) -> PaneInfo {
    PaneInfo {
        id: PaneId::Terminal(TerminalId::new(42)),
        title: "**task**_[title] 日本語".into(),
        process: PaneInfoProcess {
            target: PaneTarget::ssh("user@雪").unwrap(),
            agent: Some(AgentInfo {
                kind: "co*dex◆".into(),
                state,
                source: AgentSource::Reported,
                detail: Some("`tool` [arg] **literal**".into()),
                waiting_on: Some("Which **option**_ [a]?".into()),
                wait_reason: None,
                wait_needs_a_person: true,
                cwd: None,
                session_id: None,
                run_id: None,
            }),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn palette(count: usize) -> CommandPalette {
    let mut palette = CommandPalette::default();
    let entries = (0..count)
        .map(|i| {
            let id = format!("agent:{i}");
            palette
                .frame
                .agent_metadata
                .insert(id.clone(), Default::default());
            palette.frame.agent_presentations.insert(
                id.clone(),
                AgentPresentation {
                    project: "**project**".into(),
                    branch: "topic/雪".into(),
                    ..AgentPresentation::from_pane(&pane(AgentState::Busy)).unwrap()
                },
            );
            Entry {
                id,
                label: format!("Search title {i}"),
                description: "search metadata".into(),
                shortcut: String::new(),
                aliases: vec!["alias".into()],
                kind: EntryKind::Agent,
            }
        })
        .collect();
    palette.set_entries(entries);
    palette.open_picker(EntryKind::Agent);
    palette
}

fn texts(lines: &[MdLine]) -> Vec<&str> {
    lines.iter().map(|line| line.text.as_str()).collect()
}

fn grouped_palette(picker: bool, states: &[AgentState]) -> CommandPalette {
    let mut palette = palette(states.len());
    for (i, state) in states.iter().enumerate() {
        let id = format!("agent:{i}");
        let presentation = palette.frame.agent_presentations.get_mut(&id).unwrap();
        presentation.state = *state;
        presentation.project.clear();
        presentation.branch.clear();
        presentation.activity.clear();
        palette.frame.agent_metadata.get_mut(&id).unwrap().insert(
            "state".into(),
            match state {
                AgentState::Busy => "busy",
                AgentState::Waiting => "waiting",
                AgentState::Idle => "idle",
                AgentState::Exited => "exited",
            }
            .into(),
        );
    }
    if !picker {
        palette.back();
    }
    palette.set_query("alias".into());
    palette
}

fn divider_count(rows: &[ResultRow]) -> usize {
    rows.iter()
        .filter(|row| matches!(row, ResultRow::Divider))
        .count()
}

#[test]
fn overflow_footer_counts_agents_without_counting_dividers() {
    use AgentState::*;
    for picker in [false, true] {
        let mut palette = grouped_palette(
            picker,
            &[Busy, Busy, Idle, Idle, Idle, Idle, Idle, Idle, Idle, Idle],
        );
        let surface = Viewport {
            cols: 80,
            rows: 20,
            ..Default::default()
        };
        let layout = palette.layout(surface);
        assert_eq!(divider_count(&layout.result_rows), 1);
        assert_eq!(layout.list_position, Some((Some(1), 10)));
        palette.select_id("agent:9");
        let layout = palette.layout(surface);
        assert_eq!(divider_count(&layout.result_rows), 0);
        assert_eq!(layout.list_position, Some((Some(10), 10)));
        palette.select_id("agent:0");
        let layout = palette.layout(Viewport {
            rows: if picker { 14 } else { 15 },
            ..surface
        });
        // Suppressing a trailing divider leaves exactly the two busy agents visible.
        assert_eq!(divider_count(&layout.result_rows), 0);
        assert_eq!(layout.list_position, Some((Some(1), 10)));
    }
}

#[test]
fn agent_divider_separates_adjacent_working_and_idle_groups_after_filtering() {
    use AgentState::*;
    for picker in [false, true] {
        let mut palette = grouped_palette(picker, &[Busy, Waiting, Idle, Idle, Exited]);
        let rows = palette.result_rows(20);
        let divider = rows
            .iter()
            .position(|row| matches!(row, ResultRow::Divider))
            .unwrap();
        assert_eq!(divider_count(&rows), 1);
        assert!(matches!(rows[divider - 1], ResultRow::Entry(1, 0)));
        assert!(matches!(rows[divider + 1], ResultRow::Entry(2, 0)));
        assert_eq!(
            rows.iter()
                .filter_map(|row| match row {
                    ResultRow::Entry(index, _) => Some(*index),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            [0, 1, 2, 3, 4]
        );
        for query in [
            "state:busy",
            "state:waiting",
            "state:idle",
            "state:exited",
            "missing",
        ] {
            palette.set_query(query.into());
            assert_eq!(divider_count(&palette.result_rows(20)), 0, "{query}");
        }
        // A fuzzy match can remove agents within both groups without losing the boundary.
        let mut entries = palette.frame.native_entries.clone();
        entries[0].aliases.push("subset".into());
        entries[3].aliases.push("subset".into());
        palette.set_entries(entries);
        palette.set_query("subset".into());
        let rows = palette.result_rows(20);
        assert_eq!(palette.frame.matches.len(), 2);
        assert_eq!(divider_count(&rows), 1);
        assert!(matches!(rows.last(), Some(ResultRow::Entry(1, 0))));

        for states in [
            &[Busy, Waiting][..],
            &[Idle, Idle],
            &[Busy, Exited],
            &[Exited, Idle],
        ] {
            assert_eq!(
                divider_count(&grouped_palette(picker, states).result_rows(20)),
                0
            );
        }
    }
}

#[test]
fn agent_divider_does_not_cross_other_root_search_results() {
    let mut palette = grouped_palette(false, &[AgentState::Busy, AgentState::Idle]);
    let mut entries = palette.frame.native_entries.clone();
    entries.insert(
        1,
        Entry {
            id: "command".into(),
            label: "Command".into(),
            description: String::new(),
            shortcut: String::new(),
            aliases: vec!["alias".into()],
            kind: EntryKind::Command,
        },
    );
    palette.set_entries(entries);
    assert_eq!(
        palette
            .frame
            .matches
            .iter()
            .map(|i| palette.frame.entries[*i].id.as_str())
            .collect::<Vec<_>>(),
        ["agent:0", "command", "agent:1"]
    );
    assert_eq!(divider_count(&palette.result_rows(20)), 0);
    palette.open_picker(EntryKind::Agent);
    assert_eq!(divider_count(&palette.result_rows(20)), 1);
}

#[test]
fn agent_divider_refreshes_with_live_states_and_counts_toward_height() {
    for picker in [false, true] {
        let mut palette = grouped_palette(
            picker,
            &[AgentState::Busy, AgentState::Waiting, AgentState::Idle],
        );
        palette.select_id("agent:1");
        let surface = Viewport {
            cols: 80,
            rows: 40,
            ..Default::default()
        };
        let mixed = palette.layout(surface);
        assert_eq!(divider_count(&mixed.result_rows), 1);
        let chunks = palette.chunks(&mixed, &Style::default());
        let divider = mixed
            .result_rows
            .iter()
            .position(|row| matches!(row, ResultRow::Divider))
            .unwrap();
        let rule = &chunks[mixed.options_y + divider - mixed.rect.y].terminal_characters;
        for cell in &rule[mixed.border..rule.len() - mixed.border] {
            assert_eq!(cell.character, '─');
            assert_eq!(cell.styles.dim, Some(AnsiCode::On));
        }
        // Presentations can change even when set_entries has no new labels to rebuild.
        palette
            .frame
            .agent_presentations
            .get_mut("agent:2")
            .unwrap()
            .state = AgentState::Busy;
        palette.set_entries(palette.frame.native_entries.clone());
        let working = palette.layout(surface);
        assert_eq!(divider_count(&working.result_rows), 0);
        assert_eq!(working.rect.rows + 1, mixed.rect.rows);
        assert_eq!(palette.selected_entry().unwrap().id, "agent:1");
        palette
            .frame
            .agent_presentations
            .get_mut("agent:1")
            .unwrap()
            .state = AgentState::Idle;
        palette
            .frame
            .agent_presentations
            .get_mut("agent:2")
            .unwrap()
            .state = AgentState::Idle;
        let rows = palette.layout(surface).result_rows;
        let divider = rows
            .iter()
            .position(|row| matches!(row, ResultRow::Divider))
            .unwrap();
        assert!(matches!(rows[divider - 1], ResultRow::Entry(0, 0)));
        assert!(matches!(rows[divider + 1], ResultRow::Entry(1, 0)));
        assert_eq!(palette.selected_entry().unwrap().id, "agent:1");
    }
}

#[test]
fn agent_divider_is_never_selected_or_orphaned_in_short_and_scrolled_views() {
    use AgentState::*;
    for picker in [false, true] {
        let mut palette = grouped_palette(picker, &[Busy, Waiting, Idle, Idle, Exited]);
        // A one-row page lands on the divider in both directions.
        palette.frame.memo.page_rows = 1;
        palette.frame.memo.result_width = 80;
        palette.select_id("agent:1");
        palette.handle_key(KeyWithModifier::new(BareKey::PageDown));
        assert_eq!(palette.selected_entry().unwrap().id, "agent:2");
        palette.handle_key(KeyWithModifier::new(BareKey::PageUp));
        assert_eq!(palette.selected_entry().unwrap().id, "agent:1");
        for wrapped in [false, true] {
            if wrapped {
                for presentation in palette.frame.agent_presentations.values_mut() {
                    presentation.activity =
                        "An activity that wraps across several lines in a narrow palette".into();
                }
            }
            for cols in [0, 1, 4, 20, 80] {
                for height in 0..=40 {
                    let surface = Viewport {
                        x: 2,
                        y: 3,
                        cols,
                        rows: height,
                    };
                    for selected in 0_usize..5 {
                        let id = format!("agent:{selected}");
                        palette.select_id(&id);
                        let layout = palette.layout(surface);
                        assert!(!matches!(
                            layout.result_rows.first(),
                            Some(ResultRow::Divider)
                        ));
                        assert!(!matches!(
                            layout.result_rows.last(),
                            Some(ResultRow::Divider)
                        ));
                        if layout.options_rows > 0 {
                            assert!(layout.result_rows.iter().any(|row| palette.row_selected(row)),
                                "picker={picker}, wrapped={wrapped}, {cols}x{height}, selected={selected}");
                        }
                        for (row, result) in layout.result_rows.iter().enumerate() {
                            if matches!(result, ResultRow::Divider) {
                                assert!(matches!(
                                    layout.result_rows[row - 1],
                                    ResultRow::Entry(_, _)
                                ));
                                assert!(matches!(
                                    layout.result_rows[row + 1],
                                    ResultRow::Entry(_, 0)
                                ));
                                assert!(!palette.row_selected(result));
                                assert_eq!(
                                    palette.click(
                                        &layout,
                                        Position::new(
                                            (layout.options_y + row) as i32,
                                            (layout.rect.x + layout.border) as u16,
                                        )
                                    ),
                                    Outcome::None
                                );
                                assert_eq!(palette.selected_entry().unwrap().id, id);
                            }
                        }
                        for (key, expected) in [
                            (BareKey::Down, (selected + 1).min(4)),
                            (BareKey::Up, selected.saturating_sub(1)),
                        ] {
                            palette.select_id(&id);
                            palette.handle_key(KeyWithModifier::new(key));
                            assert_eq!(
                                palette.selected_entry().unwrap().id,
                                format!("agent:{expected}")
                            );
                        }
                        for key in [BareKey::PageDown, BareKey::PageUp] {
                            palette.select_id(&id);
                            palette.handle_key(KeyWithModifier::new(key));
                            assert!(palette.selected_entry().is_some());
                            let next = palette.layout(surface);
                            if next.options_rows > 0 {
                                assert!(next
                                    .result_rows
                                    .iter()
                                    .any(|row| palette.row_selected(row)));
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn agent_settings_fit_beside_the_provider_and_preserve_the_pane_id() {
    let mut live = pane(AgentState::Busy);
    live.process.agent_settings =
        yinz_types::agent::AgentSettings::new(Some("gpt-5"), Some("high"));
    let presentation = AgentPresentation::from_pane(&live).unwrap();
    let lines = presentation.lines(80, 1);
    assert!(lines[0].text.contains("gpt-5 · high"));
    assert!(presentation.lines(25, 1)[0].text.ends_with("[42]"));
    let mut short = presentation;
    short.project = "project".into();
    short.provider = "codex".into();
    short.host = None;
    short.last_reply = Some(yinz_bus::command_palette::AgentReplyPreview {
        revision: 1,
        created_at_ms: None,
        text: "reply".into(),
        truncated: false,
    });
    for rows in [3, 4] {
        let lines = short.lines(26, rows);
        assert_eq!(lines[0].text, "project");
        assert!(lines[1].text.contains("codex  working"));
        assert!(lines[rows - 2].text.ends_with("[42]"));
        assert_eq!(lines[rows - 1].text, "↳ reply");
    }
    live.process.agent_settings.model = None;
    assert_eq!(
        AgentPresentation::from_pane(&live).unwrap().settings,
        "high effort"
    );
}

#[test]
fn live_agent_activity_follows_state_and_falls_back_to_literal_title() {
    for (state, expected) in [
        (AgentState::Busy, "`tool` [arg] **literal**"),
        (AgentState::Waiting, "Which **option**_ [a]?"),
        (AgentState::Idle, "**task**_[title] 日本語"),
    ] {
        let mut pane = pane(state);
        let presentation = AgentPresentation::from_pane(&pane).unwrap();
        assert_eq!(presentation.activity, expected);
        assert_eq!(presentation.provider, "co*dex");
        assert_eq!(presentation.host.as_deref(), Some("user@雪"));
        assert_eq!(presentation.pane_id, "42");
        let agent = pane.process.agent.as_mut().unwrap();
        agent.detail = Some(" \r\n\t ".into());
        agent.waiting_on = None;
        assert_eq!(
            AgentPresentation::from_pane(&pane).unwrap().activity,
            pane.title
        );
        pane.process.target = PaneTarget::Local;
        assert_eq!(AgentPresentation::from_pane(&pane).unwrap().host, None);
        pane.process.target = PaneTarget::Bubblewrap {
            root: "/work/isolated".into(),
        };
        assert_eq!(
            AgentPresentation::from_pane(&pane)
                .unwrap()
                .bubblewrap
                .as_deref(),
            Some("/work/isolated")
        );
        pane.process.agent = None;
        assert!(AgentPresentation::from_pane(&pane).is_none());
    }
}

#[test]
fn live_agent_peer_session_stays_with_the_number_across_card_sizes() {
    let mut peer = AgentPresentation::from_pane(&pane(AgentState::Busy)).unwrap();
    peer.project = "work".into();
    peer.peer_session = Some("review".into());
    for rows in 1..=5 {
        let identity = usize::from(rows > 1);
        let full = &peer.lines(80, rows)[identity].text;
        assert!(full.contains("@user@雪"));
        assert!(full.ends_with("session:review [42]"), "{full}");
        let narrow = &peer.lines(22, rows)[identity].text;
        assert!(narrow.starts_with('●'));
        assert!(narrow.ends_with("review [42]"), "{narrow}");
    }

    peer.peer_session = Some("雪_日本語 **literal**\n🚀".repeat(5));
    for width in 0..80 {
        let lines = peer.lines(width, 1);
        let line = &lines[0];
        assert_eq!(terminal_width(&line.text), width, "{line:?}");
        assert!(!line.text.contains('\n'));
        assert_eq!(line.text.chars().count(), line.styles.len());
        assert!(line.text.ends_with(&take_columns("[42]", width)));
        if width > 4 {
            assert!(line.text.contains('…'));
        }
    }
}

#[test]
fn waiting_question_precedes_reply_and_survives_compact_cards() {
    let mut waiting = AgentPresentation::from_pane(&pane(AgentState::Waiting)).unwrap();
    waiting.project = "work".into();
    waiting.host = Some("long-host-name".repeat(6));
    waiting.last_reply = Some(yinz_bus::command_palette::AgentReplyPreview {
        revision: 1,
        created_at_ms: None,
        text: "earlier reply".into(),
        truncated: false,
    });
    for focused in [false, true] {
        waiting.focused = focused;
        let two = waiting.lines(36, 2);
        assert!(two[0].text.ends_with("[42]"));
        assert_eq!(two[1].text, "  Which **option**_ [a]?");
        assert!(two[1].styles[2..]
            .iter()
            .all(|s| s.bold && s.color == Some(1)));
        let three = waiting.lines(36, 3);
        assert_eq!(three[0].text, "work");
        assert_eq!(&three[1..], &two);
        let full = waiting.lines(36, 5);
        assert_eq!(&full[..3], &three);
        assert_eq!(full[3].text, "↳ earlier reply");
    }
    waiting.activity = "A question with enough words to span several rows ".repeat(6);
    let full = waiting.lines(36, 5);
    assert!(!full.iter().any(|line| line.text.contains("earlier reply")));
    assert!(full.last().unwrap().text.ends_with('…'));
}

#[test]
fn live_agent_last_reply_is_literal_single_line_and_reserves_its_height() {
    use yinz_bus::command_palette::AgentReplyPreview;

    let mut presentation = AgentPresentation::from_pane(&pane(AgentState::Busy)).unwrap();
    presentation.project = "project".into();
    presentation.branch = "branch".into();
    presentation.activity =
        "activity with enough words to wrap over all remaining rows ".repeat(20);
    presentation.last_reply = Some(AgentReplyPreview {
        revision: 1,
        created_at_ms: None,
        text: "  **literal**\n\t`code` [link] 雪e\u{301}山  ".into(),
        truncated: false,
    });
    for focused in [false, true] {
        presentation.focused = focused;
        for max_lines in 1..=6 {
            for width in 0..100 {
                let lines = presentation.lines(width, max_lines);
                assert!(lines.len() <= max_lines.min(5));
                for line in &lines {
                    assert!(line.text.width() <= width, "{width}: {lines:?}");
                    assert_eq!(line.text.chars().count(), line.styles.len());
                    assert!(!line.text.contains(['\n', '\t']));
                }
                if max_lines == 1 {
                    assert!(!lines[0].text.contains('↳'));
                    let tag = if focused { "⌖ [42]" } else { "[42]" };
                    assert!(lines[0].text.ends_with(&take_columns(tag, width)));
                } else {
                    let reply = lines.last().unwrap();
                    let expected = "↳ **literal** `code` [link] 雪e\u{301}山";
                    if width >= expected.width() {
                        assert_eq!(reply.text, expected);
                    } else if width > 0 {
                        assert!(reply.text.ends_with('…'));
                    }
                    assert!(reply.styles.iter().all(|style| *style
                        == MdStyle {
                            dim: true,
                            ..Default::default()
                        }));
                    if width >= 40 {
                        let identity = usize::from(max_lines > 2);
                        assert!(lines[identity].text.starts_with('●'));
                        if focused {
                            assert!(lines[identity].text.ends_with("⌖ [42]"));
                        }
                        if max_lines > 2 {
                            assert_eq!(lines[0].text, "project · branch");
                        }
                    }
                }
            }
        }
    }
    presentation.last_reply = Some(AgentReplyPreview {
        revision: 2,
        created_at_ms: None,
        text: "short".into(),
        truncated: true,
    });
    assert_eq!(presentation.lines(80, 5).last().unwrap().text, "↳ short…");
    presentation.last_reply = Some(AgentReplyPreview {
        revision: 3,
        created_at_ms: None,
        text: " \n\t".into(),
        truncated: false,
    });
    let empty = presentation.lines(80, 5);
    presentation.last_reply = None;
    assert_eq!(presentation.lines(80, 5), empty);
}

#[test]
fn live_agent_last_reply_coexists_with_activity_focus_and_selection_in_both_lists() {
    use yinz_bus::command_palette::AgentReplyPreview;

    for picker in [false, true] {
        let mut palette = palette(2);
        if !picker {
            palette.back();
        }
        palette.set_query("alias".into());
        palette.select_id("agent:1");
        let selected = palette.selected_entry().unwrap().id.clone();
        let matches = palette.frame.matches.clone();
        for (id, presentation) in &mut palette.frame.agent_presentations {
            presentation.focused = id == "agent:1";
            presentation.last_reply = Some(AgentReplyPreview {
                revision: 1,
                created_at_ms: None,
                text: "**reply** 雪".into(),
                truncated: false,
            });
        }
        for rows in 4..30 {
            let layout = palette.layout(Viewport {
                cols: 80,
                rows,
                ..Default::default()
            });
            let width = layout.rect.cols.saturating_sub(2 * layout.border);
            for (row, result) in layout.result_rows.iter().enumerate() {
                let ResultRow::Entry(index, line) = result else {
                    continue;
                };
                let limit = palette
                    .entry_line_limit(*index, layout.options_rows)
                    .min(line + layout.result_rows.len() - row);
                let lines = palette.entry_lines(*index, width, limit);
                assert!(lines.len() <= 5);
                if limit > 1 {
                    assert!(lines.last().unwrap().text.starts_with("↳ **reply** 雪"));
                }
                if limit == 1 {
                    assert!(!lines[0].text.contains("reply"));
                }
            }
            assert_eq!(palette.frame.matches, matches);
            assert_eq!(palette.selected_entry().unwrap().id, selected);
        }
        let presentation = &palette.frame.agent_presentations["agent:1"];
        let lines = presentation.lines(80, 5);
        assert!(lines.iter().any(|line| line.text.contains("⌖ [42]")));
        assert!(lines
            .iter()
            .any(|line| line.text.contains("`tool` [arg] **literal**")));
        assert_eq!(lines.last().unwrap().text, "↳ **reply** 雪");
    }
}

#[test]
fn live_agent_metadata_omits_missing_labels_and_truncates_one_unicode_row() {
    let mut presentation = AgentPresentation::from_pane(&pane(AgentState::Busy)).unwrap();
    for (project, branch, expected) in [
        ("project", " topic ", Some("project · topic")),
        (
            "two  words",
            "topic branch",
            Some("two  words · topic branch"),
        ),
        ("project", "", Some("project")),
        ("project", " no branch ", Some("project")),
        ("", "topic", Some("topic")),
        ("", "", None),
        (" \t", "no branch", None),
        (
            "**literal**\nproject",
            "[branch]",
            Some("**literal** project · [branch]"),
        ),
    ] {
        presentation.project = project.into();
        presentation.branch = branch.into();
        let lines = presentation.lines(80, 5);
        if let Some(expected) = expected {
            assert_eq!(lines[0].text, expected);
            assert!(lines[1].text.starts_with('●'));
        } else {
            assert!(lines[0].text.starts_with('●'));
        }
    }
    presentation.project = "雪e\u{301}山".into();
    presentation.branch = "分支/feature".into();
    for width in 1..24 {
        let lines = presentation.lines(width, 5);
        assert!(lines[0].text.width() <= width, "{width}: {lines:?}");
        assert_eq!(
            lines[0].text.ends_with('…'),
            width < "雪e\u{301}山 · 分支/feature".width()
        );
        assert_eq!(lines[0].styles.len(), lines[0].text.chars().count());
        assert!(
            lines[1].text.starts_with('●'),
            "metadata must use one row: {lines:?}"
        );
    }
    assert_eq!(presentation.lines(5, 5)[0].text, "雪e\u{301}…");
    presentation.project = "雪山川海".into();
    let single = presentation.lines(4, 1);
    assert_eq!(single[0].text, "[42]");
    assert!(single[0].text.width() <= 4);
    assert_eq!(single[0].styles.len(), single[0].text.chars().count());
}

#[test]
fn live_agent_single_line_reserves_styled_id_at_every_width() {
    let mut presentation = AgentPresentation::from_pane(&pane(AgentState::Waiting)).unwrap();
    presentation.provider = "雪e\u{301} Claude".into();
    presentation.host = Some("user@雪-long-ssh-host.example.com".into());
    for width in 0..80 {
        let lines = presentation.lines(width, 1);
        assert_eq!(lines.len(), 1);
        let line = &lines[0];
        assert_eq!(line.text.width(), width, "{width}: {line:?}");
        assert_eq!(line.styles.len(), line.text.chars().count());
        let tag = take_columns("[42]", width);
        assert!(line.text.ends_with(&tag), "{width}: {line:?}");
        let tag_start = line.styles.len() - tag.chars().count();
        assert!(line.styles[tag_start..].iter().all(|style| *style
            == MdStyle {
                color: Some(3),
                ..Default::default()
            }));
        if width <= 6 {
            assert_eq!(line.text.trim_start(), tag);
        } else {
            let identity = line.text.strip_suffix("[42]").unwrap();
            assert!(identity.ends_with("  "));
            if width >= 8 {
                assert_eq!(line.styles[0].color, Some(1));
                assert!(line.styles[0].bold);
            }
            if let Some(ellipsis) = line.text.find('…') {
                let index = line.text[..ellipsis].chars().count();
                assert_eq!(
                    line.styles[index],
                    index
                        .checked_sub(1)
                        .map(|i| line.styles[i])
                        .unwrap_or_default()
                );
            }
        }
    }
}

#[test]
fn focused_agent_reserves_marker_and_id_in_compact_and_multiline_results() {
    let mut presentation = AgentPresentation::from_pane(&pane(AgentState::Waiting)).unwrap();
    assert!(!presentation.focused);
    presentation.focused = true;
    presentation.project = "project".into();
    presentation.provider = "雪e\u{301} Claude with a long provider name".into();
    for max_lines in 1..=5 {
        for width in usize::from(max_lines > 1)..80 {
            let lines = presentation.lines(width, max_lines);
            assert!(lines.len() <= max_lines);
            for line in &lines {
                assert!(line.text.width() <= width, "{width}: {lines:?}");
                assert_eq!(line.text.chars().count(), line.styles.len());
            }
            let identity = &lines[usize::from(max_lines > 2)];
            assert!(
                identity.text.ends_with(&take_columns("⌖ [42]", width)),
                "width={width}, max_lines={max_lines}: {lines:?}"
            );
            if width > 0 {
                let marker = identity.text.chars().position(|ch| ch == '⌖').unwrap();
                assert_eq!(identity.styles[marker].color, Some(0));
                assert!(identity.styles[marker].bold);
            }
        }
    }
}

#[test]
fn focused_agent_marker_and_legend_follow_visibility_independently_of_selection() {
    for picker in [false, true] {
        let mut palette = grouped_palette(picker, &[AgentState::Busy; 2]);
        palette
            .frame
            .agent_presentations
            .get_mut("agent:0")
            .unwrap()
            .focused = true;
        let surface = Viewport {
            cols: 100,
            rows: 24,
            ..Default::default()
        };
        let render = |palette: &mut CommandPalette, surface| {
            let layout = palette.layout(surface);
            let lines = palette
                .chunks(&layout, &Style::default())
                .iter()
                .map(|chunk| {
                    chunk
                        .terminal_characters
                        .iter()
                        .map(|ch| ch.character)
                        .collect::<String>()
                })
                .collect::<Vec<_>>();
            let footer = lines[layout.footer_y.unwrap() - layout.rect.y].clone();
            (lines.join("\n"), footer)
        };
        for selected in ["agent:0", "agent:1"] {
            palette.select_id(selected);
            let (text, footer) = render(&mut palette, surface);
            assert!(text.contains("⌖ [42]"));
            assert!(footer.contains("⌖ focused pane"), "{footer}");
            assert_eq!(palette.selected_entry().unwrap().id, selected);
        }
        let (_, footer) = render(
            &mut palette,
            Viewport {
                cols: 50,
                ..surface
            },
        );
        assert!(!footer.contains("⌖ focused pane"));
        palette = grouped_palette(picker, &[AgentState::Busy; 20]);
        palette
            .frame
            .agent_presentations
            .get_mut("agent:0")
            .unwrap()
            .focused = true;
        palette.select_id("agent:19");
        let (text, footer) = render(&mut palette, surface);
        assert!(!text.contains("⌖ [42]"));
        assert!(!footer.contains("⌖ focused pane"));
        palette.set_query("no matching agents".into());
        assert!(!render(&mut palette, surface).0.contains('⌖'));
        palette.set_query("alias".into());
        palette.select_id("agent:0");
        palette.set_error("An error".into());
        assert!(render(&mut palette, surface).1.contains("An error"));
        assert!(!render(&mut palette, surface).1.contains("⌖ focused pane"));
    }
}

#[test]
fn live_agent_rendering_matches_panel_emphasis_and_selected_theme() {
    let mut palette = palette(2);
    let mut style = Style::default();
    // Distinct selected colors catch accidentally using the unselected palette.
    style.colors.text_selected.emphasis_0 = style.colors.text_unselected.emphasis_1;
    style.colors.text_selected.emphasis_1 = style.colors.text_unselected.emphasis_2;
    style.colors.text_selected.emphasis_2 = style.colors.text_unselected.emphasis_3;
    style.colors.text_selected.emphasis_3 = style.colors.text_unselected.emphasis_0;
    for (state, glyph, status, color) in [
        (AgentState::Busy, '●', "working", Some(2)),
        (AgentState::Waiting, '!', "needs input", Some(1)),
        (AgentState::Idle, '○', "idle", None),
    ] {
        palette.frame.agent_presentations.insert(
            "agent:0".into(),
            AgentPresentation {
                project: "**project**".into(),
                branch: "topic/雪".into(),
                focused: true,
                ..AgentPresentation::from_pane(&pane(state)).unwrap()
            },
        );
        for selected in [false, true] {
            palette.select_id(if selected { "agent:0" } else { "agent:1" });
            let layout = palette.layout(Viewport {
                cols: 80,
                rows: 40,
                ..Default::default()
            });
            let chunks = palette.chunks(&layout, &style);
            let rows = layout
                .result_rows
                .iter()
                .enumerate()
                .filter_map(|(row, result)| {
                    matches!(result, ResultRow::Entry(0, _)).then_some(
                        &chunks[layout.options_y + row - layout.rect.y].terminal_characters,
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(rows.len(), 3);
            let main = rows[1].iter().map(|ch| ch.character).collect::<String>();
            assert!(
                main.contains(&format!("{glyph} co*dex  {status} @user@雪")),
                "{main}"
            );
            assert!(main.trim_end_matches([' ', '│']).ends_with("[42]"));
            let activity = rows[2].iter().map(|ch| ch.character).collect::<String>();
            assert!(
                activity.contains(&format!(
                    "    {}",
                    AgentPresentation::from_pane(&pane(state)).unwrap().activity
                )),
                "{activity}"
            );
            let colors = if selected {
                style.colors.text_selected
            } else {
                style.colors.text_unselected
            };
            let tone = match color {
                Some(1) => colors.emphasis_1,
                Some(2) => colors.emphasis_2,
                _ => colors.base,
            };
            let metadata = rows[0].iter().map(|ch| ch.character).collect::<String>();
            assert!(metadata.contains("**project** · topic/雪"), "{metadata}");
            let project_start = rows[0].iter().position(|ch| ch.character == '*').unwrap();
            let main_start = rows[1].iter().position(|ch| ch.character == glyph).unwrap();
            assert_eq!(project_start, main_start);
            for cell in &rows[0][project_start..project_start + "**project**".len()] {
                assert_eq!(cell.styles.foreground, Some(colors.emphasis_0.into()));
                assert_eq!(cell.styles.bold, Some(AnsiCode::On));
            }
            for cell in &rows[0][project_start + "**project**".len()
                ..project_start + "**project** · topic/".chars().count()]
            {
                assert_eq!(cell.styles.foreground, Some(colors.emphasis_2.into()));
                assert_eq!(cell.styles.bold, Some(AnsiCode::Reset));
            }
            let glyph_cell = rows[1].iter().find(|ch| ch.character == glyph).unwrap();
            assert_eq!(glyph_cell.styles.foreground, Some(tone.into()));
            assert_eq!(glyph_cell.styles.bold, Some(AnsiCode::On));
            let focus_cell = rows[1].iter().find(|ch| ch.character == '⌖').unwrap();
            assert_eq!(focus_cell.styles.foreground, Some(colors.emphasis_0.into()));
            assert_eq!(focus_cell.styles.bold, Some(AnsiCode::On));
            let provider = rows[1].iter().position(|ch| ch.character == 'c').unwrap();
            assert_eq!(rows[1][provider].styles.bold, Some(AnsiCode::On));
            assert_eq!(
                rows[1][provider].styles.foreground,
                Some(colors.base.into())
            );
            let status_start = main.find(status).unwrap();
            let status_index = main[..status_start].chars().count();
            assert_eq!(rows[1][status_index].styles.foreground, Some(tone.into()));
            for ch in rows[1]
                .iter()
                .filter(|ch| ['@', '[', ']'].contains(&ch.character))
            {
                assert_eq!(ch.styles.foreground, Some(colors.emphasis_3.into()));
            }
            let first_activity = rows[2].get(layout.border + 4).unwrap();
            assert_eq!(
                first_activity.styles.bold,
                if state == AgentState::Waiting {
                    Some(AnsiCode::On)
                } else {
                    Some(AnsiCode::Reset)
                }
            );
            assert_eq!(
                first_activity.styles.foreground,
                Some(
                    if state == AgentState::Waiting {
                        colors.emphasis_1
                    } else {
                        colors.base
                    }
                    .into()
                )
            );
            for row in rows {
                assert_eq!(
                    row[layout.border].styles.background,
                    if selected {
                        Some(colors.background.into())
                    } else {
                        Some(AnsiCode::Reset)
                    }
                );
            }
        }
    }
}

#[test]
fn live_agents_wrap_without_losing_words_and_cap_main_before_activity() {
    let mut palette = palette(1);
    assert_eq!(palette.entry_line_limit(0, 20), 5);
    let presentation = palette
        .frame
        .agent_presentations
        .get_mut("agent:0")
        .unwrap();
    presentation.project = "project".into();
    presentation.branch = "topic".into();
    presentation.provider = "codex".into();
    presentation.host = None;
    presentation.activity =
        "one two 三四 e\u{301} six seven eight nine ten eleven twelve thirteen fourteen".into();
    let lines = palette.entry_lines(0, 24, 5);
    assert_eq!(
        texts(&lines),
        [
            "project · topic",
            "● codex  working  [42]",
            "  one two 三四 e\u{301} six",
            "  seven eight nine ten",
            "  eleven twelve…"
        ]
    );
    assert!(lines[3..].iter().all(|line| line.text.starts_with("  ")));
    // A wrapped main row consumes the budget before activity does.
    let lines = palette.entry_lines(0, 13, 5);
    assert_eq!(
        texts(&lines),
        [
            "project · …",
            "● codex",
            "  working",
            "  [42]",
            "  one two…"
        ]
    );
    palette
        .frame
        .agent_presentations
        .get_mut("agent:0")
        .unwrap()
        .activity = "三四 e\u{301} abcdefghijklmnop".into();
    let lines = palette.entry_lines(0, 22, 5);
    assert_eq!(
        texts(&lines),
        [
            "project · topic",
            "● codex  working",
            "  [42]",
            "  三四 e\u{301}",
            "  abcdefghijklmnop"
        ]
    );
    let presentation = palette
        .frame
        .agent_presentations
        .get_mut("agent:0")
        .unwrap();
    presentation.provider = "provider with a name longer than four whole display lines".into();
    let lines = palette.entry_lines(0, 13, 5);
    assert_eq!(lines.len(), 5);
    assert!(lines[4].text.ends_with('…'));
    assert!(!lines.iter().any(|line| line.text.contains("one")));
    for width in 0..30 {
        let lines = palette.entry_lines(0, width, 5);
        assert!(lines.len() <= 5);
        assert!(
            lines.iter().all(|line| line.text.width() <= width),
            "width={width}: {lines:?}"
        );
        assert!(lines
            .iter()
            .all(|line| line.styles.len() == line.text.chars().count()));
    }
}

#[test]
fn live_agent_continuations_share_click_navigation_scroll_and_refresh_identity() {
    for picker in [false, true] {
        let mut palette = palette(5);
        if !picker {
            palette.back();
            palette.set_query("alias".into());
        }
        for selected in 0..5 {
            palette.select_id(&format!("agent:{selected}"));
            for cols in 0..40 {
                for rows in [1, 4, 8, 12, 24, 40] {
                    let layout = palette.layout(Viewport {
                        cols,
                        rows,
                        ..Default::default()
                    });
                    let chunks = palette.chunks(&layout, &Style::default());
                    assert!(chunks.iter().all(|chunk| chunk.width() == layout.rect.cols));
                    if layout.rect.is_empty() {
                        continue;
                    }
                    if layout.options_rows > 0 {
                        assert!(
                            layout
                                .result_rows
                                .iter()
                                .any(|row| palette.row_selected(row)),
                            "picker={picker}, {cols}x{rows}"
                        );
                    }
                    for (row, result) in layout.result_rows.iter().enumerate() {
                        if let ResultRow::Entry(index, _) = result {
                            let painted =
                                &chunks[layout.options_y + row - layout.rect.y].terminal_characters;
                            if *index == selected
                                || layout.rect.cols.saturating_sub(2 * layout.border) >= 2
                            {
                                assert_eq!(
                                    painted[layout.border].styles.background,
                                    if *index == selected {
                                        Some(Style::default().colors.text_selected.background.into())
                                    } else {
                                        Some(AnsiCode::Reset)
                                    },
                                    "picker={picker}, {cols}x{rows}, selected={selected}, row={index}"
                                );
                            }
                            palette.click(
                                &layout,
                                Position::new(
                                    (layout.options_y + row) as i32,
                                    (layout.rect.x + layout.border) as u16,
                                ),
                            );
                            let id = format!("agent:{index}");
                            assert_eq!(palette.selected_entry().unwrap().id, id);
                            assert_eq!(
                                palette.handle_key(KeyWithModifier::new(BareKey::Enter)),
                                Outcome::Activate(id.clone())
                            );
                            assert_eq!(
                                palette.handle_key(
                                    KeyWithModifier::new(BareKey::Enter).with_ctrl_modifier()
                                ),
                                Outcome::FocusAgent(id)
                            );
                        }
                    }
                    palette.select_id(&format!("agent:{selected}"));
                }
            }
        }
        palette.select_id("agent:2");
        let mut entries = palette.frame.native_entries.clone();
        entries.swap(0, 2);
        palette
            .frame
            .agent_presentations
            .get_mut("agent:2")
            .unwrap()
            .activity = "refreshed activity that wraps onto several display lines".into();
        palette.set_entries(entries);
        assert_eq!(palette.selected_entry().unwrap().id, "agent:2");
        let layout = palette.layout(Viewport {
            cols: 30,
            rows: 20,
            ..Default::default()
        });
        assert!(layout
            .result_rows
            .iter()
            .any(|row| palette.row_selected(row)));
        palette.handle_key(KeyWithModifier::new(BareKey::Down));
        assert_eq!(palette.selected_entry().unwrap().id, "agent:1");
        palette.handle_key(KeyWithModifier::new(BareKey::Up));
        assert_eq!(palette.selected_entry().unwrap().id, "agent:2");
        palette.handle_key(KeyWithModifier::new(BareKey::PageDown));
        assert_ne!(palette.selected_entry().unwrap().id, "agent:2");
    }
}

#[test]
fn live_agents_rank_by_relevance_and_preserve_selection_across_refreshes() {
    for picker in [false, true] {
        let mut palette = palette(3);
        if !picker {
            palette.back();
        }
        let mut entries = palette.frame.native_entries.clone();
        // The last agent has the strongest match; the first two match less directly.
        entries[0].label = "a long unrelated phrase followed by z".into();
        entries[1].label = "a shorter z".into();
        entries[2].label = "az".into();
        for (index, entry) in entries.iter().enumerate() {
            palette.frame.agent_metadata.insert(
                entry.id.clone(),
                std::collections::BTreeMap::from([
                    ("provider".into(), "codex".into()),
                    (
                        "state".into(),
                        if index == 2 { "idle" } else { "busy" }.into(),
                    ),
                ]),
            );
        }
        entries.push(Entry {
            id: "agent-filters".into(),
            label: "Filters".into(),
            description: String::new(),
            aliases: vec![],
            shortcut: String::new(),
            kind: EntryKind::Command,
        });
        palette.set_entries(entries);
        palette.set_query("provider:codex az".into());
        let ids = |palette: &CommandPalette| {
            palette
                .frame
                .matches
                .iter()
                .map(|i| palette.frame.entries[*i].id.as_str())
                .filter(|id| id.starts_with("agent:"))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&palette), ["agent:2", "agent:1", "agent:0"]);
        if picker {
            assert_eq!(
                palette.frame.entries[palette.frame.matches[0]].id,
                "agent-filters"
            );
        }
        palette.select_id("agent:1");
        let mut entries = palette.frame.native_entries.clone();
        entries.swap(0, 1);
        palette.set_entries(entries);
        assert_eq!(ids(&palette), ["agent:2", "agent:1", "agent:0"]);
        assert_eq!(palette.selected_entry().unwrap().id, "agent:1");
        let layout = palette.layout(Viewport {
            cols: 40,
            rows: 40,
            ..Default::default()
        });
        let mut continuations = 0;
        for (row, result) in layout.result_rows.iter().enumerate() {
            if let ResultRow::Entry(index, continuation) = result {
                if *continuation == 0 {
                    continue;
                }
                continuations += 1;
                let id = palette.frame.entries[palette.frame.matches[*index]]
                    .id
                    .clone();
                palette.click(
                    &layout,
                    Position::new(
                        (layout.options_y + row) as i32,
                        (layout.rect.x + layout.border) as u16,
                    ),
                );
                assert_eq!(palette.selected_entry().unwrap().id, id);
            }
        }
        assert!(continuations > 0);
        palette.set_query("state:busy az".into());
        assert_eq!(ids(&palette), ["agent:1", "agent:0"]);
    }
}

#[test]
fn hook_flash_changes_only_the_busy_dot_in_list_and_header() {
    for state in [
        AgentState::Busy,
        AgentState::Idle,
        AgentState::Waiting,
        AgentState::Exited,
    ] {
        let mut presentation = AgentPresentation::from_pane(&pane(state)).unwrap();
        let ordinary = presentation.lines(80, 1).remove(0);
        presentation.hook_flash = true;
        let flashed = presentation.lines(80, 1).remove(0);
        assert_eq!(ordinary.text, flashed.text);
        assert_eq!(&ordinary.styles[1..], &flashed.styles[1..]);
        assert_eq!(
            flashed.styles[0].color,
            if state == AgentState::Busy {
                Some(0)
            } else {
                ordinary.styles[0].color
            }
        );

        let mut palette = CommandPalette::default();
        palette.set_agent_history(
            yinz_bus::command_palette::HistoryHeader {
                live: Some(pane(state)),
                ..Default::default()
            },
            vec![],
            vec![],
            String::new(),
        );
        palette.set_agent_header_flash(Some("agent".into()), true);
        let layout = palette.layout(Viewport {
            x: 0,
            y: 0,
            cols: 100,
            rows: 40,
        });
        let line = &layout.agent.unwrap().lines[0];
        assert_eq!(line.styles[0].color, flashed.styles[0].color);
        palette.set_agent_header_flash(Some("agent".into()), false);
        let layout = palette.layout(Viewport {
            x: 0,
            y: 0,
            cols: 100,
            rows: 40,
        });
        assert_eq!(
            layout.agent.unwrap().lines[0].styles[0].color,
            ordinary.styles[0].color
        );
    }
}

#[test]
fn hook_flash_clock_ignores_filtered_and_scrolled_agents() {
    let mut palette = palette(20);
    let surface = Viewport {
        x: 0,
        y: 0,
        cols: 80,
        rows: 24,
    };
    let first = std::collections::HashSet::from(["agent:0".into()]);
    let last = std::collections::HashSet::from(["agent:19".into()]);
    assert!(palette.has_visible_flashing_agent(surface, true, &first));
    assert!(!palette.has_visible_flashing_agent(surface, true, &last));
    palette.set_query("no matching agents".into());
    assert!(!palette.has_visible_flashing_agent(surface, true, &first));
}

#[test]
fn waiting_navigation_wraps_within_matches_and_counts_only_agent_cards() {
    use AgentState::*;
    let mut picker = grouped_palette(true, &[Busy, Waiting, Idle, Waiting]);
    let mut entries = picker.frame.native_entries.clone();
    entries.push(Entry {
        id: "agent-filters".into(),
        label: "Filters".into(),
        description: String::new(),
        aliases: vec![],
        shortcut: String::new(),
        kind: EntryKind::Command,
    });
    picker.set_entries(entries);
    assert_eq!(
        picker.agents_title(70).text,
        "Agents (4)  ! 2  ● 1  ○ 1  Tab Next waiting"
    );
    assert_eq!(picker.selected_entry().unwrap().id, "agent:0");
    for (reverse, id) in [(false, 1), (false, 3), (false, 1), (true, 3)] {
        let key = KeyWithModifier::new(BareKey::Tab);
        assert_eq!(
            picker.handle_key(if reverse {
                key.with_shift_modifier()
            } else {
                key
            }),
            Outcome::None
        );
        assert_eq!(picker.selected_entry().unwrap().id, format!("agent:{id}"));
        assert_eq!(picker.query(), "alias");
    }
    picker.set_query("state:idle".into());
    picker.handle_key(KeyWithModifier::new(BareKey::Tab));
    assert_eq!(picker.selected_entry().unwrap().id, "agent:2");
    assert_eq!(picker.agents_title(70).text, "Agents (1)  ○ 1");
    assert_eq!(
        picker.frame.notice.as_deref(),
        Some("No matching agents need input")
    );
    picker.set_query("missing".into());
    assert_eq!(picker.agents_title(70).text, "Agents · No matches");
    assert_eq!(picker.selected_entry().unwrap().id, "agent-filters");
}

#[test]
fn waiting_notice_tracks_refreshed_matches_only() {
    let mut picker = grouped_palette(true, &[AgentState::Idle]);
    picker.handle_key(KeyWithModifier::new(BareKey::Tab));
    assert_eq!(picker.frame.notice.as_deref(), Some(NO_WAITING));
    let mut presentations = picker.agent_presentations().clone();
    presentations.get_mut("agent:0").unwrap().state = AgentState::Waiting;
    picker.set_agent_presentations(presentations.clone());
    assert!(picker.frame.notice.is_none());
    picker.set_notice("Other notice".into());
    picker.set_agent_presentations(presentations);
    assert_eq!(picker.frame.notice.as_deref(), Some("Other notice"));
}

pub(super) fn usage_pane(snapshot: &str) -> PaneInfo {
    let mut live = pane(AgentState::Busy);
    let agent = live.process.agent.as_mut().unwrap();
    agent.kind = "demo-agent".into();
    agent.session_id = Some("one".into());
    let hook = yinz_types::agent::AgentHook::from_json(&format!(
        r#"{{"hook_event_name":"Usage","session_id":"one","session_usage":{snapshot}}}"#
    ))
    .unwrap();
    live.process.session_usage = Some(hook.session_usage().unwrap().clone());
    live
}

#[test]
fn session_usage_follows_live_agent_info_and_clears_on_target_loss() {
    let mut palette = CommandPalette::default();
    palette.set_agent_history(Default::default(), vec![], vec![], String::new());
    let render = |palette: &mut CommandPalette| {
        let layout = palette.layout(Viewport {
            x: 0,
            y: 0,
            cols: 100,
            rows: 40,
        });
        texts(&layout.agent.unwrap().lines).join("\n")
    };
    assert!(!render(&mut palette).contains("Tokens:"));
    let priced = usage_pane(
        r#"{"input_tokens":8,"output_tokens":2,"cost":{"micros":50,"currency":"USD","estimated":false}}"#,
    );
    palette.refresh_agent_title(priced, String::new(), String::new());
    let first = render(&mut palette);
    for field in ["Tokens: 10", "In: 8", "Out: 2", "Cost: USD 0.00005"] {
        assert!(first.contains(field), "{first}");
    }
    palette.refresh_agent_title(
        usage_pane(r#"{"total_tokens":20}"#),
        String::new(),
        String::new(),
    );
    let second = render(&mut palette);
    assert!(second.contains("Tokens: 20"), "{second}");
    for field in ["Tokens: 10", "In:", "Out:", "Cost:"] {
        assert!(!second.contains(field), "{second}");
    }
    palette.set_agent_target_lost(true);
    assert!(!render(&mut palette).contains("Tokens:"));
}
