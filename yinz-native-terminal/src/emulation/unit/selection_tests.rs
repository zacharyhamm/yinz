use super::*;
use crate::testing::painter::Painter;

fn screen(paint: impl FnOnce(&mut Painter)) -> crate::emulation::terminal::TerminalState {
    Painter::state(3, 10, paint)
}

#[test]
fn a_selection_on_one_row_takes_the_cells_between_its_ends() {
    let state = screen(|p| p.text(0, 0, "hello world"));
    let selection = Selection::at(0, 2).extended_to(0, 6);
    assert_eq!(selection.text(state.screen()), "llo w");
}

#[test]
fn a_selection_dragged_backwards_reads_the_same_as_forwards() {
    let state = screen(|p| p.text(0, 0, "hello world"));
    assert_eq!(
        Selection::at(0, 6).extended_to(0, 2).text(state.screen()),
        "llo w"
    );
}

#[test]
fn a_selection_over_rows_flows_like_text_and_drops_trailing_blanks() {
    let state = screen(|p| {
        p.text(0, 0, "Tab #1  x");
        p.text(1, 0, "│ ls   │");
        p.text(2, 0, "status");
    });
    let selection = Selection::at(0, 4).extended_to(2, 2);
    assert_eq!(selection.text(state.screen()), "#1  x\n│ ls   │\nsta");
}

#[test]
fn the_right_half_of_a_wide_character_is_not_copied_twice() {
    let state = screen(|p| {
        p.text(0, 0, "a");
        p.wide(0, 1, '漢');
        p.text(0, 3, "b");
    });
    assert_eq!(
        Selection::at(0, 0).extended_to(0, 3).text(state.screen()),
        "a漢b"
    );
    assert_eq!(
        Selection::at(0, 2).extended_to(0, 3).text(state.screen()),
        "漢b"
    );
}

#[test]
fn hidden_cells_are_copied_as_blanks() {
    let mut state = screen(|p| {
        p.text(0, 0, "abcdefgh");
        p.text(1, 0, "ab");
        p.wide(1, 2, '漢');
        p.text(1, 4, "efgh");
        p.text(2, 0, "abcdefgh");
    });
    let range = Selection::at(0, 1).extended_to(2, 7);
    let mut local = selected(&state, range);
    // The wide character is only half hidden, and cannot be copied in part.
    local.hide(state.screen(), vec![(1..3, 3..6)]);
    let text = "bcdefgh\nab    gh\nabc   gh";
    assert_eq!(local.text(state.screen()).as_deref(), Some(text));
    // A resize keeps the text of the old frame, with what was hidden there.
    local.resizing(&state, 3, 12);
    local.hide(state.screen(), Vec::new());
    assert_eq!(local.text(state.screen()).as_deref(), Some(text));
    local.start(&state, 0, 0);
    local.extend(0, 1);
    assert_eq!(local.text(state.screen()).as_deref(), Some("ab"));
    local.hide(state.screen(), vec![(0..1, 0..1)]);
    local
        .apply_frame(&mut state, &wrapped_frame(3, 12, "other"))
        .unwrap();
    assert_eq!(local.text(state.screen()).as_deref(), Some(" b"));
}

#[test]
fn a_selection_that_never_moved_covers_and_copies_nothing() {
    let state = screen(|p| p.text(0, 0, "hello"));
    let selection = Selection::at(0, 1);
    assert!(selection.is_empty());
    assert!(!selection.covers(0, 1));
    assert_eq!(selection.text(state.screen()), "");
}

#[test]
fn coverage_follows_the_flow_of_text() {
    let selection = Selection::at(0, 5).extended_to(2, 1);
    assert!(!selection.covers(0, 4));
    assert!(selection.covers(0, 5));
    assert!(selection.covers(0, 9));
    assert!(selection.covers(1, 0));
    assert!(selection.covers(2, 1));
    assert!(!selection.covers(2, 2));
    assert_eq!(selection.rows(), 0..=2);
}

#[test]
fn a_selection_beyond_a_shrunken_screen_reads_only_what_is_there() {
    let state = screen(|p| p.text(2, 0, "end"));
    assert_eq!(
        Selection::at(2, 0).extended_to(9, 40).text(state.screen()),
        "end"
    );
}

const FAMILY: [(&str, usize); 3] = [
    ("\u{1f468}\u{200d}", 2),
    ("\u{1f469}\u{200d}", 2),
    ("\u{1f467}", 2),
];
const FAMILY_TEXT: &str = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";

#[test]
fn a_copied_cluster_keeps_every_code_point() {
    let state = screen(|p| {
        p.text(0, 0, "a");
        p.cluster(0, 1, "e\u{301}", 1);
        p.cluster(0, 2, "\u{26a0}\u{fe0f}", 1);
        p.text(0, 3, "b");
    });
    assert_eq!(
        Selection::at(0, 0).extended_to(0, 3).text(state.screen()),
        "ae\u{301}\u{26a0}\u{fe0f}b"
    );
}

#[test]
fn a_copied_group_is_its_whole_text_once() {
    let state = screen(|p| {
        p.text(0, 0, "a");
        p.group(0, 1, &FAMILY);
        p.text(0, 7, "b");
    });
    assert_eq!(
        Selection::at(0, 0).extended_to(0, 7).text(state.screen()),
        format!("a{}b", FAMILY_TEXT)
    );
}

#[test]
fn a_selection_edge_inside_a_group_takes_the_whole_group() {
    let state = screen(|p| {
        p.text(0, 0, "a");
        p.group(0, 1, &FAMILY);
        p.text(0, 7, "b");
    });
    assert_eq!(
        Selection::at(0, 4).extended_to(0, 7).text(state.screen()),
        format!("{}b", FAMILY_TEXT)
    );
    assert_eq!(
        Selection::at(0, 0).extended_to(0, 3).text(state.screen()),
        format!("a{}", FAMILY_TEXT)
    );
}

#[test]
fn a_mode_2027_cluster_cell_is_copied_once_with_its_tail_skipped() {
    let state = screen(|p| {
        p.cluster(0, 0, FAMILY_TEXT, 2);
        p.text(0, 2, "x");
    });
    assert_eq!(
        Selection::at(0, 0).extended_to(0, 2).text(state.screen()),
        format!("{}x", FAMILY_TEXT)
    );
}

#[test]
fn a_width_three_cell_is_copied_once() {
    let state = screen(|p| {
        p.cluster(0, 0, "\u{17d8}", 3);
        p.text(0, 3, "y");
    });
    assert_eq!(
        Selection::at(0, 2).extended_to(0, 3).text(state.screen()),
        "\u{17d8}y"
    );
}

fn wrapped_frame(rows: usize, cols: usize, text: &str) -> Vec<u8> {
    assert!(text.is_ascii());
    Painter::frame(rows, cols, |p| {
        p.full_repaint();
        for (row, chunk) in text.as_bytes().chunks(cols).enumerate() {
            assert!(row < rows);
            p.text(row, 0, std::str::from_utf8(chunk).unwrap());
        }
    })
}

fn selected(state: &crate::emulation::terminal::TerminalState, range: Selection) -> LocalSelection {
    let mut local = LocalSelection::default();
    local.start(state, range.anchor.0, range.anchor.1);
    local.extend(range.head.0, range.head.1);
    assert_eq!(local.text(state.screen()), Some(range.text(state.screen())));
    local
}

#[test]
fn resize_repaint_reanchors_right_edge_selection_after_an_old_grid_frame() {
    let text = format!("{}distinctive ABCD suffix", "x".repeat(58));
    let mut state = crate::emulation::terminal::TerminalState::new(3, 80);
    state.apply_frame(&wrapped_frame(3, 80, &text)).unwrap();
    // The exact review reproduction: zero-based columns 70 through 73.
    assert_eq!(&text[70..74], "ABCD");
    let mut local = selected(&state, Selection::at(0, 70).extended_to(0, 73));
    local.resizing(&state, 3, 60);
    local
        .apply_frame(&mut state, &wrapped_frame(3, 80, &text))
        .unwrap();
    assert_eq!(local.range(), Some(Selection::at(0, 70).extended_to(0, 73)));
    local
        .apply_frame(&mut state, &wrapped_frame(3, 60, &text))
        .unwrap();
    assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
    assert_eq!(local.range(), Some(Selection::at(1, 10).extended_to(1, 13)));
    local.resizing(&state, 4, 80);
    local
        .apply_frame(&mut state, &wrapped_frame(4, 80, &text))
        .unwrap();
    assert_eq!(local.range(), Some(Selection::at(0, 70).extended_to(0, 73)));
    assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
}

#[test]
fn wrap_boundary_reverse_drag_spaces_and_original_newlines_survive() {
    let text = format!("{}AB  CD suffix", "x".repeat(58));
    for reverse in [false, true] {
        let mut state = crate::emulation::terminal::TerminalState::new(3, 80);
        state.apply_frame(&wrapped_frame(3, 80, &text)).unwrap();
        let range = if reverse {
            Selection::at(0, 63).extended_to(0, 58)
        } else {
            Selection::at(0, 58).extended_to(0, 63)
        };
        let mut local = selected(&state, range);
        local.resizing(&state, 3, 60);
        local
            .apply_frame(&mut state, &wrapped_frame(3, 60, &text))
            .unwrap();
        let forward = Selection::at(0, 58).extended_to(1, 3);
        assert_eq!(
            local.range(),
            Some(if reverse {
                Selection {
                    anchor: forward.head,
                    head: forward.anchor,
                }
            } else {
                forward
            })
        );
        assert_eq!(local.text(state.screen()).as_deref(), Some("AB  CD"));
        local.resizing(&state, 3, 80);
        local
            .apply_frame(&mut state, &wrapped_frame(3, 80, &text))
            .unwrap();
        assert_eq!(local.text(state.screen()).as_deref(), Some("AB  CD"));
    }
    let mut state = Painter::state(3, 10, |p| {
        p.text(0, 0, "0123456789");
        p.text(1, 0, "abcdefghij");
    });
    let mut local = selected(&state, Selection::at(0, 8).extended_to(1, 2));
    local.resizing(&state, 5, 5);
    local
        .apply_frame(&mut state, &wrapped_frame(5, 5, "0123456789abcdefghij"))
        .unwrap();
    assert_eq!(local.range(), Some(Selection::at(1, 3).extended_to(2, 2)));
    assert_eq!(local.text(state.screen()).as_deref(), Some("89\nabc"));
}

#[test]
fn contextual_repeats_map_but_ambiguous_or_missing_content_only_keeps_copy() {
    let text = "left-one SAME right-one left-two SAME right-two";
    let mut state = Painter::state(3, 80, |p| p.text(0, 0, text));
    let mut local = selected(&state, Selection::at(0, 9).extended_to(0, 12));
    local.resizing(&state, 3, 20);
    local
        .apply_frame(&mut state, &wrapped_frame(3, 20, text))
        .unwrap();
    assert_eq!(local.range(), Some(Selection::at(0, 9).extended_to(0, 12)));
    for replacement in ["x".repeat(120), "removed".to_owned()] {
        let mut state = Painter::state(3, 80, |p| p.text(0, 0, &"x".repeat(80)));
        let mut local = selected(&state, Selection::at(0, 30).extended_to(0, 33));
        local.resizing(&state, 3, 60);
        local
            .apply_frame(&mut state, &wrapped_frame(3, 60, &replacement))
            .unwrap();
        assert_eq!(local.range(), None);
        assert_eq!(local.text(state.screen()).as_deref(), Some("xxxx"));
    }
}

#[test]
fn unicode_units_are_relocated_whole_with_copy_bytes_intact() {
    let mut state = Painter::state(3, 40, |p| {
        p.text(0, 18, "prefix ");
        p.wide(0, 25, '漢');
        p.cluster(0, 27, "e\u{301}", 1);
        p.group(0, 28, &FAMILY);
        p.text(0, 34, " end");
    });
    let mut local = selected(&state, Selection::at(0, 26).extended_to(0, 31));
    let expected = format!("漢e\u{301}{FAMILY_TEXT}");
    local.resizing(&state, 4, 25);
    let frame = Painter::frame(4, 25, |p| {
        p.full_repaint();
        p.text(0, 18, "prefix ");
        p.wide(1, 0, '漢');
        p.cluster(1, 2, "e\u{301}", 1);
        p.group(1, 3, &FAMILY);
        p.text(1, 9, " end");
    });
    local.apply_frame(&mut state, &frame).unwrap();
    assert_eq!(local.text(state.screen()), Some(expected));
    assert_eq!(local.range(), Some(Selection::at(1, 0).extended_to(1, 8)));
}

#[test]
fn coalesced_resize_keeps_capture_and_rejected_frame_does_not_commit_mapping() {
    let text = format!("{}ABCD suffix", "x".repeat(70));
    let mut state = crate::emulation::terminal::TerminalState::new(3, 80);
    state.apply_frame(&wrapped_frame(3, 80, &text)).unwrap();
    let mut local = selected(&state, Selection::at(0, 70).extended_to(0, 73));
    local.resizing(&state, 3, 70);
    local.resizing(&state, 4, 60);
    let malformed = Painter::frame(4, 60, |p| p.text(1, 10, "wrong"));
    assert!(local.apply_frame(&mut state, &malformed).is_err());
    assert_eq!(state.size().cols, 80);
    assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
    assert_eq!(local.range(), Some(Selection::at(0, 70).extended_to(0, 73)));
    local
        .apply_frame(&mut state, &wrapped_frame(3, 70, &text))
        .unwrap();
    assert_eq!(local.range(), Some(Selection::at(1, 0).extended_to(1, 3)));
    local
        .apply_frame(&mut state, &wrapped_frame(4, 60, &text))
        .unwrap();
    assert_eq!(local.range(), Some(Selection::at(1, 10).extended_to(1, 13)));
    assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
}

#[test]
fn cancellation_cannot_be_resurrected_by_a_pending_repaint() {
    let mut state = Painter::state(3, 80, |p| p.text(0, 70, "ABCD"));
    let mut local = selected(&state, Selection::at(0, 70).extended_to(0, 73));
    local.resizing(&state, 3, 60);
    // The production clear is shared by Escape, typing and session switch.
    local.clear();
    local
        .apply_frame(&mut state, &wrapped_frame(3, 60, "new! other content"))
        .unwrap();
    assert_eq!(local.text(state.screen()), None);
    assert_eq!(local.range(), None);
}

#[test]
fn unchanged_grid_does_not_freeze_an_ordinary_selection() {
    let mut state = Painter::state(3, 80, |p| p.text(0, 0, "old!"));
    let mut local = selected(&state, Selection::at(0, 0).extended_to(0, 3));
    local.resizing(&state, 3, 80);
    local
        .apply_frame(&mut state, &wrapped_frame(3, 80, "new!"))
        .unwrap();
    assert_eq!(local.text(state.screen()).as_deref(), Some("new!"));
    assert!(local.captured.is_none());
}

/// A selection whose drag ended.
fn released(state: &TerminalState, range: Selection) -> LocalSelection {
    let mut local = selected(state, range);
    local.finalize_selection(state);
    local
}

#[test]
fn a_released_selection_keeps_its_text_and_highlights_nothing_else() {
    use yinz_types::structured_render::{FrameBuilder, ShiftEntry, ShiftRecord};
    let range = Selection::at(1, 2).extended_to(1, 5);
    let paint = |p: &mut Painter| {
        p.text(0, 0, "first");
        p.text(1, 0, "> old! <");
        p.text(2, 0, "last");
    };
    for update in [
        "rewritten",
        "scrolled",
        "cleared",
        "a repaint of other text",
        "the same text",
        "another row",
        "beside it",
    ] {
        let mut state = Painter::state(3, 10, paint);
        let mut local = released(&state, range);
        let frame = match update {
            "rewritten" => Painter::frame(3, 10, |p| p.text(1, 2, "new!")),
            "scrolled" => {
                let mut builder = FrameBuilder::new(10, 3, 1);
                builder.push_shifts(&ShiftRecord {
                    entries: vec![ShiftEntry {
                        x: 0,
                        y: 0,
                        cols: 10,
                        rows: 3,
                        lines: 1,
                    }],
                });
                builder.finish()
            },
            "cleared" => {
                let mut builder = FrameBuilder::new(10, 3, 1);
                builder.set_clear(true);
                builder.finish()
            },
            "a repaint of other text" => wrapped_frame(3, 10, "0123456789abcdefghij"),
            "the same text" => Painter::frame(3, 10, |p| {
                p.full_repaint();
                paint(p);
            }),
            "another row" => Painter::frame(3, 10, |p| p.text(2, 0, "more")),
            _ => Painter::frame(3, 10, |p| p.text(1, 0, "*")),
        };
        local.apply_frame(&mut state, &frame).unwrap();
        let kept = ["the same text", "another row", "beside it"].contains(&update);
        assert_eq!(local.range(), kept.then_some(range), "{update}");
        assert_eq!(local.text(state.screen()).as_deref(), Some("old!"));
        // A highlight that is gone does not come back by itself.
        let again = Painter::frame(3, 10, |p| {
            p.full_repaint();
            paint(p);
        });
        local.apply_frame(&mut state, &again).unwrap();
        assert_eq!(local.range(), kept.then_some(range), "{update}");
        assert_eq!(local.text(state.screen()).as_deref(), Some("old!"));
        local.clear();
        assert_eq!(local.text(state.screen()), None);
    }
}

/// Copy must not follow the output once no drag is going on, however it ended.
#[test]
fn a_cancelled_drag_keeps_its_text() {
    let mut state = Painter::state(3, 80, |p| p.text(0, 0, "old!"));
    let mut local = selected(&state, Selection::at(0, 0).extended_to(0, 3));
    local.cancel_drag(&state);
    local
        .apply_frame(&mut state, &wrapped_frame(3, 80, "new!"))
        .unwrap();
    assert_eq!(local.text(state.screen()).as_deref(), Some("old!"));
    assert_eq!(local.range(), None);
    // A later cancel has no drag to end.
    local.cancel_drag(&state);
    assert_eq!(local.text(state.screen()).as_deref(), Some("old!"));
}

#[test]
fn what_hides_cells_later_changes_only_the_highlight_of_a_released_selection() {
    let state = screen(|p| p.text(0, 0, "abcdefgh"));
    let range = Selection::at(0, 1).extended_to(0, 4);
    for (before, after, text) in [
        (vec![], vec![(0..1, 2..4)], "bcde"),
        (vec![(0..1, 2..4)], vec![], "b  e"),
    ] {
        let mut local = selected(&state, range);
        local.hide(state.screen(), before.clone());
        local.finalize_selection(&state);
        local.hide(state.screen(), before);
        assert_eq!(local.range(), Some(range));
        // Cells that are not selected make no difference.
        let mut elsewhere = local.hidden.clone();
        elsewhere.push((1..2, 0..9));
        local.hide(state.screen(), elsewhere);
        assert_eq!(local.range(), Some(range));
        local.hide(state.screen(), after);
        assert_eq!(local.range(), None);
        assert_eq!(local.text(state.screen()).as_deref(), Some(text));
    }
}

#[test]
fn a_released_selection_across_panes_is_highlighted_while_its_text_stays() {
    use yinz_types::structured_render::{GeometryRecord, PaneRect, PANE_FOCUSED, PANE_SELECTABLE};
    let panes = |focused: usize| GeometryRecord {
        panes: (0..2)
            .map(|index| PaneRect {
                x: index * 5,
                cols: 5,
                rows: 3,
                flags: PANE_SELECTABLE
                    | if usize::from(index) == focused {
                        PANE_FOCUSED
                    } else {
                        0
                    },
                ..Default::default()
            })
            .collect(),
    };
    for range in [
        Selection::at(0, 3).extended_to(1, 6),
        Selection::at(0, 1).extended_to(0, 3),
    ] {
        let mut state = Painter::state(3, 10, |p| {
            p.text(0, 0, "leftaright");
            p.text(1, 0, "LEFTARIGHT");
            p.geometry(&panes(0));
        });
        let mut local = released(&state, range);
        let text = range.text(state.screen());
        let focus = Painter::frame(3, 10, |p| {
            p.text(2, 0, "output");
            p.geometry(&panes(1));
        });
        local.apply_frame(&mut state, &focus).unwrap();
        assert_eq!(local.range(), Some(range));
        assert_eq!(local.text(state.screen()).as_ref(), Some(&text));
        let output = Painter::frame(3, 10, |p| p.text(0, 3, "!"));
        local.apply_frame(&mut state, &output).unwrap();
        assert_eq!(local.range(), None);
        assert_eq!(local.text(state.screen()).as_ref(), Some(&text));
    }
}

#[test]
fn a_resize_keeps_the_text_of_a_released_selection() {
    let text = format!("{}ABCD suffix", "x".repeat(70));
    let range = Selection::at(0, 70).extended_to(0, 73);
    for requested in [false, true] {
        for rewritten in [false, true] {
            let mut state = TerminalState::new(3, 80);
            state.apply_frame(&wrapped_frame(3, 80, &text)).unwrap();
            let mut local = released(&state, range);
            let now = if rewritten {
                text.replace("ABCD", "WXYZ")
            } else {
                text.clone()
            };
            local
                .apply_frame(&mut state, &wrapped_frame(3, 80, &now))
                .unwrap();
            if requested {
                local.resizing(&state, 3, 60);
            }
            local
                .apply_frame(&mut state, &wrapped_frame(3, 60, &now))
                .unwrap();
            let moved = Selection::at(1, 10).extended_to(1, 13);
            assert_eq!(local.range(), (!rewritten).then_some(moved));
            assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
        }
    }
}

/// A press in the session while a resize has no place for the highlight does not lose the text,
/// which is there again together with the highlight.
#[test]
fn a_press_in_the_session_ties_copy_to_the_highlight_through_a_resize() {
    let text = format!("{}ABCD suffix", "x".repeat(70));
    let range = Selection::at(0, 70).extended_to(0, 73);
    let mut state = TerminalState::new(3, 80);
    state.apply_frame(&wrapped_frame(3, 80, &text)).unwrap();
    let mut local = released(&state, range);
    let other = wrapped_frame(3, 50, "other");
    local.apply_frame(&mut state, &other).unwrap();
    assert_eq!(local.range(), None);
    assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
    local.tie_copy_to_highlight();
    assert_eq!(local.text(state.screen()), None);
    let back = wrapped_frame(3, 60, &text);
    local.apply_frame(&mut state, &back).unwrap();
    let moved = Selection::at(1, 10).extended_to(1, 13);
    assert_eq!(local.range(), Some(moved));
    assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
    // A new selection does not inherit this.
    local.retain_text("kept".into());
    assert_eq!(local.text(state.screen()).as_deref(), Some("kept"));
}

/// The press that ties Copy to the highlight can itself move the focus to another pane.
#[test]
fn a_focus_change_keeps_a_reanchored_highlight_and_its_text() {
    use yinz_types::structured_render::{
        GeometryRecord, PaneRect, PANE_FOCUSED, PANE_SELECTABLE, PANE_WANTS_MOUSE,
    };
    let panes = |cols: [u16; 2], flags: [u8; 2]| GeometryRecord {
        panes: (0..2)
            .map(|index| PaneRect {
                x: [0, cols[0]][index],
                cols: cols[index],
                rows: 3,
                flags: PANE_SELECTABLE | flags[index],
                ..Default::default()
            })
            .collect(),
    };
    let resized = |cols: u16, col: usize, flags: [u8; 2]| {
        Painter::frame(3, usize::from(cols) * 2, |p| {
            p.full_repaint();
            p.text(0, col, "ABCD");
            p.geometry(&panes([cols; 2], flags));
        })
    };
    let before = [PANE_FOCUSED, 0];
    for after in [[0, PANE_FOCUSED], [PANE_FOCUSED | PANE_WANTS_MOUSE, 0]] {
        let mut state = Painter::state(3, 80, |p| {
            p.text(0, 9, "ABCD");
            p.geometry(&panes([40; 2], before));
        });
        let mut local = released(&state, Selection::at(0, 9).extended_to(0, 12));
        local
            .apply_frame(&mut state, &resized(30, 10, before))
            .unwrap();
        let moved = Some(Selection::at(0, 10).extended_to(0, 13));
        assert_eq!(local.range(), moved);

        local.tie_copy_to_highlight();
        let input = Painter::frame(3, 60, |p| p.geometry(&panes([30; 2], after)));
        local.apply_frame(&mut state, &input).unwrap();
        assert_eq!(local.range(), moved, "{after:?}");
        assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));

        // The next resize finds the pane with the flags it has now.
        local
            .apply_frame(&mut state, &resized(35, 12, after))
            .unwrap();
        let moved = Some(Selection::at(0, 12).extended_to(0, 15));
        assert_eq!(local.range(), moved, "{after:?}");
        assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));

        let bounds = Painter::frame(3, 70, |p| p.geometry(&panes([34, 36], after)));
        local.apply_frame(&mut state, &bounds).unwrap();
        assert_eq!(local.range(), None, "{after:?}");
        assert_eq!(local.text(state.screen()), None);

        // The focus can also return while there is no highlight.
        local
            .apply_frame(&mut state, &resized(30, 10, before))
            .unwrap();
        let moved = Some(Selection::at(0, 10).extended_to(0, 13));
        assert_eq!(local.range(), moved, "{after:?}");
        assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
    }
}

#[test]
fn pane_topology_chrome_and_cross_pane_ranges_do_not_guess_highlights() {
    use yinz_types::structured_render::{GeometryRecord, PaneRect, PANE_SELECTABLE};
    for changed_topology in [false, true] {
        let pane = PaneRect {
            cols: 80,
            rows: 3,
            flags: PANE_SELECTABLE,
            ..Default::default()
        };
        let mut state = Painter::state(3, 80, |p| {
            p.text(0, 70, "ABCD");
            p.geometry(&GeometryRecord { panes: vec![pane] });
        });
        let mut local = selected(&state, Selection::at(0, 70).extended_to(0, 73));
        local.resizing(&state, 3, 60);
        let resized = PaneRect { cols: 60, ..pane };
        let frame = Painter::frame(3, 60, |p| {
            p.full_repaint();
            p.text(1, 10, "ABCD");
            p.geometry(&GeometryRecord {
                panes: if changed_topology {
                    vec![resized, resized]
                } else {
                    vec![resized]
                },
            });
        });
        local.apply_frame(&mut state, &frame).unwrap();
        // The original context is blank, and this fixture preserves it.
        assert_eq!(local.range().is_none(), changed_topology);
        assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
    }
    for panes in [
        vec![
            PaneRect {
                cols: 40,
                rows: 3,
                ..Default::default()
            };
            2
        ],
        vec![PaneRect {
            cols: 80,
            rows: 3,
            top: 1,
            ..Default::default()
        }],
    ] {
        let mut state = Painter::state(3, 80, |p| {
            p.text(0, 0, "chrome");
            p.geometry(&GeometryRecord { panes });
        });
        let mut local = selected(&state, Selection::at(0, 0).extended_to(0, 3));
        local.resizing(&state, 3, 60);
        local
            .apply_frame(&mut state, &wrapped_frame(3, 60, "chrome"))
            .unwrap();
        assert_eq!(local.range(), None);
        assert_eq!(local.text(state.screen()).as_deref(), Some("chro"));
    }
}

#[test]
fn returning_to_original_target_still_handles_late_intermediate_resize_frames() {
    let text = format!("{}ABCD end", "x".repeat(70));
    let mut state = crate::emulation::terminal::TerminalState::new(3, 80);
    state.apply_frame(&wrapped_frame(3, 80, &text)).unwrap();
    let mut local = selected(&state, Selection::at(0, 70).extended_to(0, 73));
    local.resizing(&state, 3, 60);
    local.resizing(&state, 3, 80);
    for cols in [80, 60, 80] {
        local
            .apply_frame(&mut state, &wrapped_frame(3, cols, &text))
            .unwrap();
        assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
        assert_eq!(
            local.range(),
            Some(Selection::at(70 / cols, 70 % cols).extended_to(73 / cols, 73 % cols))
        );
    }
}

#[test]
fn surviving_unique_terminal_pane_reanchors_beside_plugin_chrome() {
    use yinz_types::structured_render::{
        GeometryRecord, PaneRect, PANE_FOCUSED, PANE_PLUGIN_UI, PANE_SELECTABLE,
    };
    let terminal = PaneRect {
        y: 1,
        cols: 80,
        rows: 3,
        flags: PANE_SELECTABLE | PANE_FOCUSED,
        ..Default::default()
    };
    let chrome = PaneRect {
        cols: 80,
        rows: 1,
        flags: PANE_PLUGIN_UI,
        ..Default::default()
    };
    let mut state = Painter::state(4, 80, |p| {
        p.text(1, 70, "ABCD");
        p.geometry(&GeometryRecord {
            panes: vec![chrome, terminal],
        });
    });
    let mut local = selected(&state, Selection::at(1, 70).extended_to(1, 73));
    local.resizing(&state, 4, 60);
    let frame = Painter::frame(4, 60, |p| {
        p.full_repaint();
        p.text(2, 10, "ABCD");
        p.geometry(&GeometryRecord {
            panes: vec![
                PaneRect { cols: 60, ..chrome },
                PaneRect {
                    cols: 60,
                    ..terminal
                },
            ],
        });
    });
    local.apply_frame(&mut state, &frame).unwrap();
    assert_eq!(local.range(), Some(Selection::at(2, 10).extended_to(2, 13)));
    assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
    // Location proof uses the resized pane geometry rather than the original
    // 80-column geometry, and harmless output must retain it.
    local.apply_frame(&mut state, &frame).unwrap();
    assert_eq!(local.range(), Some(Selection::at(2, 10).extended_to(2, 13)));
    let changed_layout = Painter::frame(4, 60, |p| {
        p.geometry(&GeometryRecord {
            panes: vec![PaneRect {
                cols: 60,
                ..terminal
            }],
        })
    });
    local.apply_frame(&mut state, &changed_layout).unwrap();
    assert_eq!(local.range(), None);
    local.apply_frame(&mut state, &frame).unwrap();
    assert_eq!(local.range(), None);
    assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
}

#[test]
fn selection_scrolled_out_of_a_shorter_viewport_keeps_copy_without_highlight() {
    let mut state = Painter::state(3, 80, |p| p.text(2, 70, "ABCD"));
    let mut local = selected(&state, Selection::at(2, 70).extended_to(2, 73));
    local.resizing(&state, 1, 60);
    local
        .apply_frame(&mut state, &wrapped_frame(1, 60, "surviving row"))
        .unwrap();
    assert_eq!(local.range(), None);
    assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
}

fn reanchored() -> (
    crate::emulation::terminal::TerminalState,
    LocalSelection,
    String,
) {
    let text = format!("{}distinctive ABCD suffix", "x".repeat(58));
    let mut state = crate::emulation::terminal::TerminalState::new(3, 80);
    state.apply_frame(&wrapped_frame(3, 80, &text)).unwrap();
    let mut local = selected(&state, Selection::at(0, 70).extended_to(0, 73));
    local.resizing(&state, 3, 60);
    local
        .apply_frame(&mut state, &wrapped_frame(3, 80, &text))
        .unwrap();
    local
        .apply_frame(&mut state, &wrapped_frame(3, 60, &text))
        .unwrap();
    assert_eq!(local.range(), Some(Selection::at(1, 10).extended_to(1, 13)));
    assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
    (state, local, text)
}

#[test]
fn captured_highlight_disappears_after_delta_full_clear_or_scroll_output() {
    use yinz_types::structured_render::{FrameBuilder, ShiftEntry, ShiftRecord};
    for update in ["delta", "full", "clear", "scroll"] {
        let (mut state, mut local, text) = reanchored();
        let frame = match update {
            "delta" => Painter::frame(3, 60, |p| p.text(1, 10, "WXYZ")),
            "full" => wrapped_frame(3, 60, &text.replace("ABCD", "WXYZ")),
            "clear" => {
                let mut builder = FrameBuilder::new(60, 3, 1);
                builder.set_clear(true);
                builder.finish()
            },
            _ => {
                let mut builder = FrameBuilder::new(60, 3, 1);
                builder.push_shifts(&ShiftRecord {
                    entries: vec![ShiftEntry {
                        x: 0,
                        y: 0,
                        cols: 60,
                        rows: 3,
                        lines: 1,
                    }],
                });
                builder.finish()
            },
        };
        local.apply_frame(&mut state, &frame).unwrap();
        let current = Selection::at(1, 10).extended_to(1, 13).text(state.screen());
        if matches!(update, "delta" | "full") {
            assert_eq!(current, "WXYZ");
        } else {
            assert!(current.is_empty());
        }
        assert_eq!(local.range(), None, "{update}");
        assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
        // Same-grid output cannot resurrect the highlight, even if the entire
        // original pattern returns. A real resize can uniquely locate it again.
        local
            .apply_frame(&mut state, &wrapped_frame(3, 60, &text))
            .unwrap();
        assert_eq!(local.range(), None);
        local.resizing(&state, 3, 80);
        local
            .apply_frame(&mut state, &wrapped_frame(3, 80, &text))
            .unwrap();
        assert_eq!(local.range(), Some(Selection::at(0, 70).extended_to(0, 73)));
        local.clear();
        assert_eq!(local.text(state.screen()), None);
        local.start(&state, 0, 70);
        local.extend(0, 73);
        local
            .apply_frame(
                &mut state,
                &Painter::frame(3, 80, |p| p.text(0, 70, "WXYZ")),
            )
            .unwrap();
        assert_eq!(local.text(state.screen()).as_deref(), Some("WXYZ"));
    }
}

#[test]
fn harmless_output_preserves_captured_highlight_and_copy() {
    use crate::emulation::screen_buffer::CursorShape;
    use yinz_types::structured_render::ATTR_BOLD;
    for update in [
        "other-row",
        "other-cell",
        "cursor",
        "style",
        "identical-full",
    ] {
        let (mut state, mut local, text) = reanchored();
        let expected = local.range();
        let frame = match update {
            "other-row" => Painter::frame(3, 60, |p| p.text(2, 0, "unrelated")),
            "other-cell" => Painter::frame(3, 60, |p| p.text(1, 50, "unrelated")),
            "cursor" => Painter::frame(3, 60, |p| p.cursor(1, 12, CursorShape::Beam)),
            "style" => Painter::frame(3, 60, |p| {
                p.styled(1, 10, "ABCD", |c| {
                    c.attrs |= ATTR_BOLD;
                    c.fg = yinz_types::structured_render::WireColor::Rgb(12, 34, 56).pack();
                })
            }),
            _ => wrapped_frame(3, 60, &text),
        };
        local.apply_frame(&mut state, &frame).unwrap();
        assert_eq!(local.range(), expected, "{update}");
        assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
    }
}

#[test]
fn context_and_geometry_changes_hide_highlights_without_same_grid_resurrection() {
    use yinz_types::structured_render::{GeometryRecord, PaneRect, PANE_SELECTABLE};
    for geometry in [false, true] {
        let (mut state, mut local, text) = reanchored();
        let frame = Painter::frame(3, 60, |p| {
            if geometry {
                p.geometry(&GeometryRecord {
                    panes: vec![PaneRect {
                        cols: 60,
                        rows: 3,
                        flags: PANE_SELECTABLE,
                        ..Default::default()
                    }],
                });
            } else {
                p.text(1, 9, "!");
            }
        });
        local.apply_frame(&mut state, &frame).unwrap();
        assert_eq!(
            Selection::at(1, 10).extended_to(1, 13).text(state.screen()),
            "ABCD"
        );
        assert_eq!(local.range(), None);
        assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
        let restored = Painter::frame(3, 60, |p| {
            p.geometry(&GeometryRecord::default());
            p.text(1, 0, &text[60..]);
        });
        local.apply_frame(&mut state, &restored).unwrap();
        assert_eq!(local.range(), None);
    }
}

#[test]
fn pending_and_coalesced_resize_output_validates_the_current_location() {
    let text = format!("{}distinctive ABCD suffix", "x".repeat(58));
    let mut state = crate::emulation::terminal::TerminalState::new(3, 80);
    state.apply_frame(&wrapped_frame(3, 80, &text)).unwrap();
    let mut local = selected(&state, Selection::at(0, 70).extended_to(0, 73));
    local.resizing(&state, 3, 70);
    local.resizing(&state, 3, 60);
    local
        .apply_frame(
            &mut state,
            &Painter::frame(3, 80, |p| p.text(0, 70, "WXYZ")),
        )
        .unwrap();
    assert_eq!(local.range(), None);
    assert_eq!(local.pending, Some((3, 60)));
    local
        .apply_frame(&mut state, &wrapped_frame(3, 70, &text))
        .unwrap();
    assert_eq!(local.range(), Some(Selection::at(1, 0).extended_to(1, 3)));
    local
        .apply_frame(&mut state, &Painter::frame(3, 70, |p| p.text(1, 0, "WXYZ")))
        .unwrap();
    assert_eq!(local.range(), None);
    assert_eq!(local.pending, Some((3, 60)));
    local
        .apply_frame(&mut state, &wrapped_frame(3, 60, &text))
        .unwrap();
    let expected = local.range();
    assert_eq!(expected, Some(Selection::at(1, 10).extended_to(1, 13)));
    for frame in [
        b"invalid".to_vec(),
        Painter::frame(4, 50, |p| p.text(0, 0, "invalid reshape")),
    ] {
        assert!(local.apply_frame(&mut state, &frame).is_err());
        assert_eq!(local.range(), expected);
        assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
    }
    local
        .apply_frame(
            &mut state,
            &Painter::frame(3, 60, |p| p.text(1, 10, "WXYZ")),
        )
        .unwrap();
    assert_eq!(local.range(), None);
}

#[test]
fn wrapped_reverse_capture_keeps_original_newlines_on_identical_output() {
    for reverse in [false, true] {
        let mut state = Painter::state(3, 10, |p| {
            p.text(0, 0, "0123456789");
            p.text(1, 0, "abcdefghij");
        });
        let range = if reverse {
            Selection::at(1, 2).extended_to(0, 8)
        } else {
            Selection::at(0, 8).extended_to(1, 2)
        };
        let mut local = selected(&state, range);
        local.resizing(&state, 5, 5);
        let frame = wrapped_frame(5, 5, "0123456789abcdefghij");
        local.apply_frame(&mut state, &frame).unwrap();
        let mapped = local.range();
        assert!(mapped.is_some());
        local.apply_frame(&mut state, &frame).unwrap();
        assert_eq!(local.range(), mapped);
        assert_eq!(local.text(state.screen()).as_deref(), Some("89\nabc"));
        local
            .apply_frame(&mut state, &Painter::frame(5, 5, |p| p.text(2, 0, "XYZ")))
            .unwrap();
        assert_eq!(local.range(), None);
        assert_eq!(local.text(state.screen()).as_deref(), Some("89\nabc"));
    }
}

#[test]
fn captured_unicode_support_requires_exact_text_and_display_unit_boundaries() {
    for update in ["combining", "width", "group"] {
        let paint = |p: &mut Painter| {
            p.wide(0, 5, '漢');
            p.cluster(0, 7, "e\u{301}", 1);
            p.group(0, 8, &FAMILY);
        };
        let mut state = Painter::state(3, 30, paint);
        let mut local = selected(&state, Selection::at(0, 6).extended_to(0, 11));
        let expected = local.text(state.screen());
        local.resizing(&state, 4, 30);
        local
            .apply_frame(
                &mut state,
                &Painter::frame(4, 30, |p| {
                    p.full_repaint();
                    paint(p);
                }),
            )
            .unwrap();
        let range = local.range();
        assert!(range.is_some());
        local
            .apply_frame(&mut state, &Painter::frame(4, 30, paint))
            .unwrap();
        assert_eq!(local.range(), range);
        let frame = Painter::frame(4, 30, |p| match update {
            "combining" => p.cluster(0, 7, "e\u{300}", 1),
            // Same text and total occupied cells, different display-unit span.
            "width" => {
                p.cluster(0, 5, "漢", 1);
                p.text(0, 6, " ");
            },
            _ => {
                let mut col = 8;
                for (text, width) in FAMILY {
                    p.cluster(0, col, text, width);
                    col += width;
                }
            },
        });
        local.apply_frame(&mut state, &frame).unwrap();
        assert_eq!(local.range(), None, "{update}");
        assert_eq!(local.text(state.screen()), expected);
    }
}

fn pending_selection_text() -> String {
    let text = format!(
        "{}ABCD{}WXYZ{}",
        "x".repeat(70),
        "y".repeat(16),
        "z".repeat(46)
    );
    assert_eq!(text.len(), 140);
    assert_eq!(&text[70..74], "ABCD");
    assert_eq!(&text[90..94], "WXYZ");
    text
}

#[test]
fn new_selection_during_pending_resize_preserves_latest_phrase_and_direction() {
    let text = pending_selection_text();
    for previous in ["captured", "none", "cleared", "replaced"] {
        for reverse in [false, true] {
            let mut state = crate::emulation::terminal::TerminalState::new(3, 80);
            state.apply_frame(&wrapped_frame(3, 80, &text)).unwrap();
            let mut local = LocalSelection::default();
            if previous != "none" {
                local.start(&state, 0, 70);
                local.extend(0, 73);
            }
            local.resizing(&state, 3, 60);
            if previous == "cleared" {
                local.clear();
            }
            if previous == "replaced" {
                local.start(&state, 0, 20);
                local.extend(0, 23);
            }
            let old = if reverse {
                Selection::at(1, 13).extended_to(1, 10)
            } else {
                Selection::at(1, 10).extended_to(1, 13)
            };
            local.start(&state, old.anchor.0, old.anchor.1);
            local.extend(old.head.0, old.head.1);
            assert_eq!(local.text(state.screen()).as_deref(), Some("WXYZ"));
            local
                .apply_frame(&mut state, &wrapped_frame(3, 80, &text))
                .unwrap();
            assert_eq!(local.range(), Some(old));
            assert!(local.captured.is_none());
            local
                .apply_frame(&mut state, &wrapped_frame(3, 60, &text))
                .unwrap();
            let mapped = if reverse {
                Selection::at(1, 33).extended_to(1, 30)
            } else {
                Selection::at(1, 30).extended_to(1, 33)
            };
            assert_eq!(old.text(state.screen()), "ABCD");
            assert_eq!(mapped.text(state.screen()), "WXYZ");
            assert_eq!(local.text(state.screen()).as_deref(), Some("WXYZ"));
            assert_eq!(local.range(), Some(mapped));
            // An in-progress drag cannot extend the pre-reshape anchor.
            local.extend(2, 0);
            assert_eq!(local.range(), Some(mapped));
            local
                .apply_frame(&mut state, &Painter::frame(3, 60, |p| p.text(2, 10, "!")))
                .unwrap();
            assert_eq!(local.range(), Some(mapped));
            local
                .apply_frame(
                    &mut state,
                    &Painter::frame(3, 60, |p| p.text(1, 30, "gone")),
                )
                .unwrap();
            assert_eq!(local.range(), None);
            assert_eq!(local.text(state.screen()).as_deref(), Some("WXYZ"));
            // A real resize can restore WXYZ; canceled ABCD never returns.
            local
                .apply_frame(&mut state, &wrapped_frame(4, 80, &text))
                .unwrap();
            assert_eq!(local.text(state.screen()).as_deref(), Some("WXYZ"));
            assert_eq!(local.range().unwrap().text(state.screen()), "WXYZ");
            local.start(&state, 0, 70);
            local.extend(0, 73);
            assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
        }
    }
}

#[test]
fn new_selection_between_coalesced_resize_frames_replaces_intermediate_capture() {
    let text = pending_selection_text();
    let mut state = crate::emulation::terminal::TerminalState::new(3, 80);
    state.apply_frame(&wrapped_frame(3, 80, &text)).unwrap();
    let mut local = selected(&state, Selection::at(0, 70).extended_to(0, 73));
    local.resizing(&state, 3, 70);
    local.resizing(&state, 4, 60);
    local
        .apply_frame(&mut state, &wrapped_frame(3, 70, &text))
        .unwrap();
    assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
    local.start(&state, 1, 20);
    local.extend(1, 23);
    assert_eq!(local.text(state.screen()).as_deref(), Some("WXYZ"));
    local
        .apply_frame(&mut state, &wrapped_frame(4, 60, &text))
        .unwrap();
    assert_eq!(local.range(), Some(Selection::at(1, 30).extended_to(1, 33)));
    assert_eq!(local.text(state.screen()).as_deref(), Some("WXYZ"));
}

#[test]
fn rejected_reshape_does_not_commit_new_capture_or_cancel_an_empty_anchor() {
    use yinz_types::structured_render::FrameBuilder;
    for empty in [false, true] {
        let text = pending_selection_text();
        let mut state = crate::emulation::terminal::TerminalState::new(3, 80);
        state.apply_frame(&wrapped_frame(3, 80, &text)).unwrap();
        let mut local = LocalSelection::default();
        local.resizing(&state, 3, 60);
        local.start(&state, 1, 10);
        if !empty {
            local.extend(1, 13);
        }
        let old_range = local.range();
        let old_copy = local.text(state.screen());
        for frame in [
            b"invalid".to_vec(),
            Painter::frame(4, 60, |p| p.text(1, 30, "wrong")),
            FrameBuilder::new(0, 4, 1).finish(),
        ] {
            assert!(local.apply_frame(&mut state, &frame).is_err());
            assert_eq!(local.range(), old_range);
            assert_eq!(local.text(state.screen()), old_copy);
            assert!(local.captured.is_none());
            assert!(local.pending.is_none());
            assert_eq!((state.size().rows, state.size().cols), (3, 80));
        }
        // A rejected candidate must not freeze the old text on ordinary output.
        local
            .apply_frame(
                &mut state,
                &Painter::frame(3, 80, |p| p.text(1, 10, "LIVE")),
            )
            .unwrap();
        assert_eq!(
            local.text(state.screen()).as_deref(),
            Some(if empty { "" } else { "LIVE" })
        );
        assert!(local.captured.is_none());
        let replacement = text.replace("WXYZ", "LIVE");
        local
            .apply_frame(&mut state, &wrapped_frame(4, 60, &replacement))
            .unwrap();
        if empty {
            assert_eq!(local.range(), None);
            assert_eq!(local.text(state.screen()), None);
            local.extend(2, 5);
            assert_eq!(local.range(), None);
        } else {
            assert_eq!(local.range(), Some(Selection::at(1, 30).extended_to(1, 33)));
            assert_eq!(local.text(state.screen()).as_deref(), Some("LIVE"));
        }
    }
}

#[test]
fn lazy_capture_keeps_spaces_and_original_newlines_through_shrink_and_expansion() {
    for reverse in [false, true] {
        let text = format!("{}AB  CD end", "x".repeat(78));
        let mut state = crate::emulation::terminal::TerminalState::new(3, 80);
        state.apply_frame(&wrapped_frame(3, 80, &text)).unwrap();
        let mut local = LocalSelection::default();
        local.resizing(&state, 4, 60);
        let range = if reverse {
            Selection::at(1, 3).extended_to(0, 78)
        } else {
            Selection::at(0, 78).extended_to(1, 3)
        };
        local.start(&state, range.anchor.0, range.anchor.1);
        local.extend(range.head.0, range.head.1);
        assert_eq!(local.text(state.screen()).as_deref(), Some("AB\n  CD"));
        local
            .apply_frame(&mut state, &wrapped_frame(4, 60, &text))
            .unwrap();
        let mapped = if reverse {
            Selection::at(1, 23).extended_to(1, 18)
        } else {
            Selection::at(1, 18).extended_to(1, 23)
        };
        assert_eq!(local.range(), Some(mapped));
        assert_eq!(local.text(state.screen()).as_deref(), Some("AB\n  CD"));
        local
            .apply_frame(&mut state, &wrapped_frame(2, 100, &text))
            .unwrap();
        assert_eq!(local.text(state.screen()).as_deref(), Some("AB\n  CD"));
        assert_eq!(local.range().unwrap().text(state.screen()), "AB  CD");
    }
}

#[test]
fn lazy_capture_maps_complete_unicode_units_before_replacing_the_buffer() {
    let mut state = Painter::state(3, 40, |p| {
        p.text(0, 18, "prefix ");
        p.wide(0, 25, '漢');
        p.cluster(0, 27, "e\u{301}", 1);
        p.group(0, 28, &FAMILY);
        p.text(0, 34, " end");
    });
    let mut local = LocalSelection::default();
    local.resizing(&state, 4, 25);
    local.start(&state, 0, 26);
    local.extend(0, 31);
    let expected = format!("漢e\u{301}{FAMILY_TEXT}");
    assert_eq!(local.text(state.screen()), Some(expected.clone()));
    let frame = Painter::frame(4, 25, |p| {
        p.full_repaint();
        p.text(0, 18, "prefix ");
        p.wide(1, 0, '漢');
        p.cluster(1, 2, "e\u{301}", 1);
        p.group(1, 3, &FAMILY);
        p.text(1, 9, " end");
    });
    local.apply_frame(&mut state, &frame).unwrap();
    assert_eq!(local.range(), Some(Selection::at(1, 0).extended_to(1, 8)));
    assert_eq!(local.text(state.screen()), Some(expected));
}

#[test]
fn lazy_capture_uses_the_approved_ambiguous_offscreen_and_layout_fallback() {
    use yinz_types::structured_render::{GeometryRecord, PaneRect, PANE_SELECTABLE};
    for reason in ["ambiguous", "offscreen", "layout"] {
        let text = if reason == "ambiguous" {
            "x".repeat(140)
        } else {
            pending_selection_text()
        };
        let mut state = crate::emulation::terminal::TerminalState::new(3, 80);
        state.apply_frame(&wrapped_frame(3, 80, &text)).unwrap();
        let mut local = LocalSelection::default();
        local.resizing(&state, 3, 60);
        local.start(&state, 1, 10);
        local.extend(1, 13);
        let expected = local.text(state.screen());
        let frame = match reason {
            "offscreen" => wrapped_frame(1, 60, "remaining content"),
            "layout" => Painter::frame(3, 60, |p| {
                p.full_repaint();
                for (row, chunk) in text.as_bytes().chunks(60).enumerate() {
                    p.text(row, 0, std::str::from_utf8(chunk).unwrap());
                }
                p.geometry(&GeometryRecord {
                    panes: vec![PaneRect {
                        cols: 60,
                        rows: 3,
                        flags: PANE_SELECTABLE,
                        ..Default::default()
                    }],
                });
            }),
            _ => wrapped_frame(3, 60, &text),
        };
        local.apply_frame(&mut state, &frame).unwrap();
        assert_eq!(local.range(), None, "{reason}");
        assert_eq!(local.text(state.screen()), expected, "{reason}");
    }
}

#[test]
fn new_capture_is_invalidated_by_later_context_or_layout_changes_and_session_reset() {
    use yinz_types::structured_render::{GeometryRecord, PaneRect, PANE_SELECTABLE};
    let text = pending_selection_text();
    for layout in [false, true] {
        let mut state = crate::emulation::terminal::TerminalState::new(3, 80);
        state.apply_frame(&wrapped_frame(3, 80, &text)).unwrap();
        let mut local = LocalSelection::default();
        local.resizing(&state, 3, 60);
        local.start(&state, 1, 10);
        local.extend(1, 13);
        local
            .apply_frame(&mut state, &wrapped_frame(3, 60, &text))
            .unwrap();
        local
            .apply_frame(
                &mut state,
                &Painter::frame(3, 60, |p| {
                    if layout {
                        p.geometry(&GeometryRecord {
                            panes: vec![PaneRect {
                                cols: 60,
                                rows: 3,
                                flags: PANE_SELECTABLE,
                                ..Default::default()
                            }],
                        });
                    } else {
                        p.text(1, 29, "!");
                    }
                }),
            )
            .unwrap();
        assert_eq!(local.range(), None);
        assert_eq!(local.text(state.screen()).as_deref(), Some("WXYZ"));
        // App clears selection and creates a fresh buffer when switching sessions.
        local.clear();
        state = crate::emulation::terminal::TerminalState::new(3, 60);
        local
            .apply_frame(&mut state, &wrapped_frame(3, 80, &text))
            .unwrap();
        assert_eq!(local.range(), None);
        assert_eq!(local.text(state.screen()), None);
    }
}

#[test]
fn uncaptured_selection_survives_expansion_and_a_new_wrap_boundary() {
    for (old_rows, old_cols, rows, cols, offset, phrase) in
        [(3, 60, 2, 80, 90, "WXYZ"), (3, 80, 4, 60, 118, "AB  CD")]
    {
        let text = format!("{}{}{}", "x".repeat(offset), phrase, "z".repeat(10));
        let mut state = crate::emulation::terminal::TerminalState::new(old_rows, old_cols);
        state
            .apply_frame(&wrapped_frame(old_rows, old_cols, &text))
            .unwrap();
        let end = offset + phrase.len() - 1;
        let old = Selection::at(offset / old_cols, offset % old_cols)
            .extended_to(end / old_cols, end % old_cols);
        // Even without a request marker, the actual reshape must protect the
        // current range before replacing its cells.
        let mut local = selected(&state, old);
        assert!(local.pending.is_none());
        assert!(local.captured.is_none());
        assert_eq!(local.text(state.screen()).as_deref(), Some(phrase));
        local
            .apply_frame(&mut state, &wrapped_frame(rows, cols, &text))
            .unwrap();
        let expected =
            Selection::at(offset / cols, offset % cols).extended_to(end / cols, end % cols);
        assert_ne!(old, expected);
        assert_eq!(local.range(), Some(expected));
        assert_eq!(local.text(state.screen()).as_deref(), Some(phrase));
    }
}

/// A selection in a terminal pane beside plugin chrome, captured across a resize to 60
/// columns and reanchored there; returns the resized geometry.
fn reanchored_in_pane(
    terminal_flags: u8,
) -> (
    crate::emulation::terminal::TerminalState,
    LocalSelection,
    Vec<yinz_types::structured_render::PaneRect>,
) {
    use yinz_types::structured_render::{GeometryRecord, PaneRect, PANE_PLUGIN_UI};
    let terminal = PaneRect {
        y: 1,
        cols: 80,
        rows: 3,
        flags: terminal_flags,
        ..Default::default()
    };
    let chrome = PaneRect {
        cols: 80,
        rows: 1,
        flags: PANE_PLUGIN_UI,
        ..Default::default()
    };
    let mut state = Painter::state(4, 80, |p| {
        p.text(1, 70, "ABCD");
        p.geometry(&GeometryRecord {
            panes: vec![chrome, terminal],
        });
    });
    let mut local = selected(&state, Selection::at(1, 70).extended_to(1, 73));
    local.resizing(&state, 4, 60);
    let resized = vec![
        PaneRect { cols: 60, ..chrome },
        PaneRect {
            cols: 60,
            ..terminal
        },
    ];
    let frame = Painter::frame(4, 60, |p| {
        p.full_repaint();
        p.text(2, 10, "ABCD");
        p.geometry(&GeometryRecord {
            panes: resized.clone(),
        });
    });
    local.apply_frame(&mut state, &frame).unwrap();
    (state, local, resized)
}

#[test]
fn popups_coming_and_going_keep_a_mapped_selection() {
    use yinz_types::structured_render::{
        GeometryRecord, PaneRect, PANE_FOCUSED, PANE_POPUP, PANE_SELECTABLE,
    };
    let (mut state, mut local, panes) = reanchored_in_pane(PANE_SELECTABLE | PANE_FOCUSED);
    let mapped = Some(Selection::at(2, 10).extended_to(2, 13));
    assert_eq!(local.range(), mapped);
    let toast = PaneRect {
        x: 40,
        y: 3,
        cols: 20,
        rows: 1,
        flags: PANE_POPUP,
        ..Default::default()
    };
    let with_popup = |popup: PaneRect| {
        let mut panes = panes.clone();
        panes.push(popup);
        GeometryRecord { panes }
    };
    let arrived = Painter::frame(4, 60, |p| {
        p.text(3, 40, "toast toast toast !!");
        p.geometry(&with_popup(toast));
    });
    local.apply_frame(&mut state, &arrived).unwrap();
    assert_eq!(local.range(), mapped, "a toast elsewhere moves no pane");

    let gone = Painter::frame(4, 60, |p| {
        p.text(3, 40, &" ".repeat(20));
        p.geometry(&GeometryRecord {
            panes: panes.clone(),
        });
    });
    local.apply_frame(&mut state, &gone).unwrap();
    assert_eq!(local.range(), mapped, "nor does its removal");

    // A menu painted over the selected text hides the highlight, keeping the copy.
    let menu = PaneRect {
        x: 8,
        y: 2,
        cols: 8,
        rows: 1,
        flags: PANE_POPUP | PANE_FOCUSED,
        ..Default::default()
    };
    let covered = Painter::frame(4, 60, |p| {
        p.text(2, 8, "[ menu ]");
        p.geometry(&with_popup(menu));
    });
    local.apply_frame(&mut state, &covered).unwrap();
    assert_eq!(local.range(), None);
    assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
}

#[test]
fn a_tiled_pane_under_floating_panes_is_not_remapped() {
    use yinz_types::structured_render::{PANE_FOCUSED, PANE_SELECTABLE, PANE_UNDER_FLOATING};
    let (state, local, _) =
        reanchored_in_pane(PANE_SELECTABLE | PANE_FOCUSED | PANE_UNDER_FLOATING);
    assert_eq!(
        local.range(),
        None,
        "a covered pane gives no region to map into"
    );
    assert_eq!(local.text(state.screen()).as_deref(), Some("ABCD"));
}

#[test]
fn native_resume_selection_requires_the_finalized_supervisor_and_unique_content() {
    use yinz_types::{
        internal_ids::TerminalId,
        render_negotiation::{Agreement, PANE_ASSOCIATIONS},
        structured_render::{
            FrameBuilder, GeometryRecord, PaneAssociation, PaneRect, WireCell, PANE_POPUP,
            PANE_SELECTABLE, PANE_WANTS_MOUSE,
        },
    };
    let source = TerminalId::new(7);
    let supervisor = *b"012345abcdef";
    let bind = |terminal, supervisor| PaneAssociation {
        pane: 0,
        terminal,
        supervisor,
    };
    let frame = |seq, association, full, clear, content: &str| {
        let mut builder = FrameBuilder::new(20, 2, seq);
        builder.set_full_repaint(full);
        builder.set_clear(clear);
        builder.push_geometry(&GeometryRecord {
            panes: vec![PaneRect {
                cols: 20,
                rows: 2,
                flags: PANE_SELECTABLE,
                ..Default::default()
            }],
        });
        builder.push_pane_associations(&[association]);
        let cells: Vec<_> = content
            .chars()
            .map(|ch| WireCell {
                ch: ch as u32,
                ..WireCell::BLANK
            })
            .collect();
        builder.push_row(0, 0, &cells);
        builder.finish()
    };
    let terminal = |initial| {
        let mut state = TerminalState::new(2, 20);
        let defaults = Agreement::default();
        state.negotiate(
            Agreement {
                features: defaults.features | PANE_ASSOCIATIONS,
                ..defaults
            },
            None,
        );
        state
            .apply_frame(&frame(1, initial, true, false, "hello world"))
            .unwrap();
        state
    };
    let mut state = terminal(bind(source, supervisor));
    let mut selection = LocalSelection::default();
    selection.start(&state, 0, 1);
    selection.extend(0, 4);
    selection.finalize_selection(&state);
    assert_eq!(
        selection.source_selection(&state).unwrap().source,
        bind(source, supervisor)
    );
    selection
        .apply_frame(
            &mut state,
            &frame(
                2,
                bind(source, *b"abcdef012345"),
                false,
                false,
                "hello world",
            ),
        )
        .unwrap();
    assert!(selection.source_selection(&state).is_none());

    // Mouse reporting is an input preference. A drag still belongs to the same
    // visible pane unless the frame also changes its bounds or covers it.
    for (cols, covered) in [(20, false), (19, false), (20, true)] {
        let original = bind(source, supervisor);
        let mut state = terminal(original);
        let mut selection = selected(&state, Selection::at(0, 1).extended_to(0, 4));
        let mut update = FrameBuilder::new(20, 2, 2);
        let mut panes = vec![PaneRect {
            cols,
            rows: 2,
            flags: PANE_WANTS_MOUSE | PANE_SELECTABLE,
            ..Default::default()
        }];
        if covered {
            panes.push(PaneRect {
                cols: 5,
                rows: 1,
                flags: PANE_POPUP,
                ..Default::default()
            });
        }
        update.push_geometry(&GeometryRecord { panes });
        update.push_pane_associations(&[original]);
        selection.apply_frame(&mut state, &update.finish()).unwrap();
        selection.finalize_selection(&state);
        assert_eq!(
            selection.source_selection(&state).map(|saved| saved.source),
            (cols == 20 && !covered).then_some(original)
        );
        assert_eq!(selection.text(state.screen()).as_deref(), Some("ello"));
    }

    // Rejecting a frame preserves an in-flight drag. Actually replacing its pane
    // breaks provenance even if the original supervisor returns before release.
    for replace in [false, true] {
        let original = bind(source, supervisor);
        let mut state = terminal(original);
        let mut selection = selected(&state, Selection::at(0, 1).extended_to(0, 4));
        let replacement = frame(
            2,
            bind(source, *b"abcdef012345"),
            false,
            false,
            "hello world",
        );
        if replace {
            selection.apply_frame(&mut state, &replacement).unwrap();
        } else {
            selection
                .apply_frame(&mut state, &replacement[..8])
                .unwrap_err();
        }
        selection
            .apply_frame(
                &mut state,
                &frame(
                    if replace { 3 } else { 2 },
                    original,
                    false,
                    false,
                    "hello world",
                ),
            )
            .unwrap();
        selection.finalize_selection(&state);
        assert_eq!(selection.source_selection(&state).is_some(), !replace);
        assert_eq!(selection.text(state.screen()).as_deref(), Some("ello"));
    }

    // An accepted clear or full repaint breaks continuity even if every visible
    // cell, coordinate and supervisor is identical after the reset.
    for full in [true, false] {
        let association = bind(source, supervisor);
        let mut state = terminal(association);
        let mut selection = selected(&state, Selection::at(0, 1).extended_to(0, 4));
        selection.finalize_selection(&state);
        assert!(selection.source_selection(&state).is_some());
        let reset = frame(2, association, full, !full, "hello world");
        selection.apply_frame(&mut state, &reset[..8]).unwrap_err();
        assert!(selection.source_selection(&state).is_some());
        selection.apply_frame(&mut state, &reset).unwrap();
        assert!(selection.source_selection(&state).is_none());
        assert_eq!(selection.text(state.screen()).as_deref(), Some("ello"));
    }
}

#[test]
fn native_capture_selection_budget_counts_joined_display_units() {
    use yinz_types::{
        internal_ids::TerminalId,
        render_negotiation::{Agreement, PANE_ASSOCIATIONS},
        structured_render::{
            FrameBuilder, GeometryRecord, PaneAssociation, PaneRect, WireCell, ATTR_GROUP_CONTINUE,
            PANE_SELECTABLE,
        },
    };
    let (cols, rows) = (128, 64);
    let mut frame = FrameBuilder::new(cols, rows, 1);
    frame.set_full_repaint(true);
    frame.push_geometry(&GeometryRecord {
        panes: vec![PaneRect {
            cols,
            rows,
            flags: PANE_SELECTABLE,
            ..Default::default()
        }],
    });
    frame.push_pane_associations(&[PaneAssociation {
        pane: 0,
        terminal: TerminalId::new(4),
        supervisor: *b"012345abcdef",
    }]);
    let group = [
        WireCell {
            ch: frame.cluster("👩‍").unwrap(),
            width: 2,
            ..WireCell::BLANK
        },
        WireCell::BLANK,
        WireCell {
            ch: '👧' as u32,
            width: 2,
            attrs: ATTR_GROUP_CONTINUE,
            ..WireCell::BLANK
        },
        WireCell::BLANK,
    ];
    let row = group.repeat(usize::from(cols) / group.len());
    for y in 0..rows {
        frame.push_row(y, 0, &row);
    }
    let mut state = TerminalState::new(rows.into(), cols.into());
    let defaults = Agreement::default();
    state.negotiate(
        Agreement {
            features: defaults.features | PANE_ASSOCIATIONS,
            ..defaults
        },
        None,
    );
    state.apply_frame(&frame.finish()).unwrap();
    let mut local = LocalSelection::default();
    local.start(&state, 0, 0);
    local.extend(usize::from(rows - 1), usize::from(cols - 1));
    local.finalize_selection(&state);
    let saved = local.source_selection(&state).unwrap();
    assert_eq!(saved.selected, 2048);
    assert!(saved.pattern.iter().all(|unit| unit == "👩‍👧"));
}

#[test]
fn reopened_selection_restores_by_supervisor_and_unique_text() {
    use crate::emulation::terminal::TerminalState;
    use yinz_types::{
        internal_ids::TerminalId,
        render_negotiation::{Agreement, PANE_ASSOCIATIONS},
        structured_render::{
            FrameBuilder, GeometryRecord, PaneAssociation, PaneRect, WireCell, PANE_SELECTABLE,
        },
    };
    let supervisor = *b"012345abcdef";
    let state = |associations: &[PaneAssociation], content: &str| {
        let mut builder = FrameBuilder::new(20, 2, 1);
        builder.set_full_repaint(true);
        // One full-width pane per association, or two side by side.
        let width = 20 / associations.len() as u16;
        builder.push_geometry(&GeometryRecord {
            panes: (0..associations.len() as u16)
                .map(|index| PaneRect {
                    x: index * width,
                    cols: width,
                    rows: 2,
                    flags: PANE_SELECTABLE,
                    ..Default::default()
                })
                .collect(),
        });
        builder.push_pane_associations(associations);
        let cells: Vec<_> = content
            .chars()
            .map(|ch| WireCell {
                ch: ch as u32,
                ..WireCell::BLANK
            })
            .collect();
        builder.push_row(0, 0, &cells);
        let mut state = TerminalState::new(2, 20);
        let defaults = Agreement::default();
        state.negotiate(
            Agreement {
                features: defaults.features | PANE_ASSOCIATIONS,
                ..defaults
            },
            None,
        );
        state.apply_frame(&builder.finish()).unwrap();
        state
    };
    let bind_at = |pane: u16, terminal: u32, supervisor| PaneAssociation {
        pane,
        terminal: TerminalId::new(terminal),
        supervisor,
    };
    let bind = |terminal: u32, supervisor| PaneAssociation {
        pane: 0,
        terminal: TerminalId::new(terminal),
        supervisor,
    };
    let source = state(&[bind(7, supervisor)], "hello world");
    let mut selection = LocalSelection::default();
    selection.start(&source, 0, 1);
    selection.extend(0, 4);
    selection.finalize_selection(&source);
    let saved = selection.source_selection(&source).unwrap();

    // Migration remaps the terminal id and the text moved within the pane.
    let reopened = state(&[bind(99, supervisor)], "  hello world");
    let mut restored = LocalSelection::default();
    restored.restore(&reopened, &saved).unwrap();
    assert_eq!(
        restored.range(),
        Some(Selection::at(0, 3).extended_to(0, 6))
    );
    assert_eq!(restored.text(reopened.screen()).as_deref(), Some("ello"));
    assert!(restored.source_selection(&reopened).is_some());

    for (associations, content, reason) in [
        (
            vec![bind(99, *b"abcdef012345")],
            "hello world",
            "its pane is no longer shown",
        ),
        (
            vec![bind_at(0, 99, supervisor), bind_at(1, 98, supervisor)],
            "hello world",
            "its pane is ambiguous",
        ),
        (
            vec![bind(99, supervisor)],
            "goodbye",
            "its text no longer matches exactly once",
        ),
    ] {
        let reopened = state(&associations, content);
        let mut restored = LocalSelection::default();
        assert_eq!(restored.restore(&reopened, &saved), Err(reason));
        assert_eq!(restored.range(), None);
    }
}

#[test]
fn retained_text_is_copied_but_never_highlighted_or_extended() {
    let mut state = screen(|p| p.text(0, 0, "hello"));
    let mut selection = LocalSelection::default();
    selection.start(&state, 0, 0);
    selection.extend(0, 2);
    selection.retain_text("hello".into());
    let check = |selection: &LocalSelection, state: &crate::emulation::terminal::TerminalState| {
        assert_eq!(selection.text(state.screen()).as_deref(), Some("hello"));
        assert_eq!(selection.range(), None);
        assert!(!selection.dragging());
        assert!(selection.source_selection(state).is_none());
    };
    check(&selection, &state);
    // The rest of a drag changes nothing.
    selection.extend(1, 3);
    selection.finalize_selection(&state);
    check(&selection, &state);
    // Neither do frames that show the same text once, at the same size or after a resize.
    for (rows, cols) in [(3, 10), (4, 12), (3, 10)] {
        selection.resizing(&state, rows, cols);
        let frame = Painter::frame(rows, cols, |p| {
            p.full_repaint();
            p.text(1, 0, "hello");
        });
        selection.apply_frame(&mut state, &frame).unwrap();
        check(&selection, &state);
    }
    selection.clear();
    assert_eq!(selection.text(state.screen()), None);
}
