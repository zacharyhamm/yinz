use super::*;
use unicode_width::UnicodeWidthChar;
use yinz_types::pane_size::{Offset, Viewport};
use yinz_types::structured_render::ButtonCell;
use yinz_types::style::Style;

fn pane_frame_with(mouse_scroll_resize: bool, is_floating: bool, cols: usize) -> PaneFrame {
    PaneFrame::new(
        Viewport {
            x: 0,
            y: 0,
            cols,
            rows: 10,
        },
        (0, 0),
        "pane".into(),
        FrameParams {
            focused_client: None,
            is_main_client: true,
            other_focused_clients: vec![],
            style: Style::default(),
            color: None,
            use_frame_color_for_title: false,
            other_cursors_exist_in_session: false,
            pane_is_stacked_over: false,
            pane_is_stacked_under: false,
            pane_is_stacked: false,
            should_draw_pane_frames: true,
            titles_style: false,
            pane_is_floating: is_floating,
            show_pinned_indication: true,
            show_scroll_indication: true,
            content_offset: Offset::default(),
            mouse_is_hovering_over_pane: false,
            pane_is_selectable: true,
            show_help_text: true,
            highlight_tooltip: None,
            omit_title: false,
            frame_geom_override: None,
            stack_list_entry: None,
            blank_title: false,
            same_worktree: false,
            mouse_scroll_resize,
            dimmed: false,
            guest_choice_indicator: None,
            opening_ripple: None,
            title_density: None,
        },
    )
}

#[test]
fn subtitle_moves_the_floating_pin_hit_target_with_the_title() {
    let mut frame = pane_frame_with(false, true, 80);
    frame.title = "pane".into();
    frame.content_offset = Offset::frame(1);
    frame.subtitle = Some(("review · running".into(), 1));
    assert!(frame.clicked_on_pinned(Position::new(-2, 75)));
    assert!(!frame.clicked_on_pinned(Position::new(-1, 75)));
}

#[test]
fn pin_hit_target_matches_the_visible_checkbox() {
    for cols in [10, 20, 40, 80] {
        for show_pin in [false, true] {
            for title in ["", "pane 界", "a title that takes all available space"] {
                let mut frame = pane_frame_with(false, true, cols);
                frame.title = title.into();
                frame.content_offset = Offset::frame(1);
                frame.scroll_position = (3, 20);
                frame.show_pinned_indication = show_pin;
                let rendered = characters_to_string(&frame.render_title().unwrap());
                let checkbox = rendered.rfind(" PIN [").map(|start| {
                    let column = rendered[..start].width() + 5 - frame.content_offset.left;
                    column..column + 3
                });
                for column in 0..cols {
                    assert_eq!(
                        frame.clicked_on_pinned(Position::new(-1, column as u16)),
                        checkbox
                            .as_ref()
                            .is_some_and(|range| range.contains(&column)),
                        "column {column} of {rendered:?}"
                    );
                }
            }
        }
    }
    let mut frame = pane_frame_with(false, true, 80);
    frame.title = "pane".into();
    frame.content_offset = Offset::frame(1);
    frame.is_selectable = false;
    assert!(!frame.clicked_on_pinned(Position::new(-1, 75)));
    frame.is_selectable = true;
    frame.omit_title = true;
    assert!(!frame.clicked_on_pinned(Position::new(-1, 75)));
}

#[test]
fn narrow_agent_pin_hit_target_matches_multiplayer_title_fallback() {
    let mut frame = pane_frame_with(false, true, 21);
    frame.title = "[1] x".into();
    frame.content_offset = Offset::frame(1);
    frame.other_focused_clients = vec![None];
    frame.agent_title.state = Some(yinz_types::agent::AgentState::Busy);
    let rendered = characters_to_string(&frame.render_title().unwrap());
    let pin = rendered.rfind(" PIN [").expect("pin must be visible");
    let start = rendered[..pin].width() + 5 - frame.content_offset.left;
    for column in 0..frame.geom.cols {
        assert_eq!(
            frame.clicked_on_pinned(Position::new(-1, column as u16)),
            (start..start + 3).contains(&column),
            "column {column} of {rendered:?}"
        );
    }
}

#[test]
fn subtitle_fits_unicode_columns_without_touching_content_or_borders() {
    for full in [false, true] {
        for floating in [false, true] {
            for width in 1..12 {
                let mut frame = pane_frame_with(false, floating, width + 2);
                frame.should_draw_pane_frames = full;
                frame.content_offset = if full {
                    Offset::frame(1)
                } else {
                    Offset::shift_right_top_and_bottom(0, 1, 0)
                };
                frame.subtitle = Some(("界a\u{301} · 手順/検証 · running".into(), 1));
                let (chunks, _) = frame.render().unwrap();
                let subtitle = chunks.last().unwrap();
                assert_eq!(subtitle.x, frame.content_offset.left);
                assert_eq!(subtitle.y, 1);
                assert_eq!(
                    subtitle
                        .terminal_characters
                        .iter()
                        .map(|c| c.width())
                        .sum::<usize>(),
                    frame.geom.cols - frame.content_offset.left - frame.content_offset.right
                );
                frame.stack_list_entry = Some(StackListEntry {
                    width,
                    label: "collapsed".into(),
                    is_selected: false,
                    is_emphasized: false,
                    stack_is_focused: false,
                    border_color: None,
                });
                assert_eq!(
                    frame.render().unwrap().0.len(),
                    1,
                    "collapsed entries only render their title"
                );
            }
        }
    }
}

fn characters_to_string(chars: &[TerminalCharacter]) -> String {
    chars.iter().map(|c| c.character).collect()
}

#[test]
fn other_focused_users_fit_their_reported_columns() {
    let mut frame = pane_frame_with(false, false, 80);
    frame.is_main_client = false;
    for clients in 1..=3 {
        frame.other_focused_clients = vec![None; clients];
        for available in 0..40 {
            let indicator = frame.render_title_middle(available);
            assert_eq!(indicator.is_some(), available >= clients * 2 + 4);
            if let Some((characters, reported)) = indicator {
                let rendered = characters
                    .iter()
                    .map(TerminalCharacter::width)
                    .sum::<usize>();
                assert_eq!(rendered, reported);
                assert!(rendered <= available);
            }
        }
    }
}

#[test]
fn highlight_tooltips_fit_rendered_columns() {
    for tooltip in ["hint", "界面", "e\u{301}", "👩\u{200d}💻"] {
        let mut frame = pane_frame_with(false, false, 80);
        frame.highlight_tooltip = Some(tooltip.into());
        let text = format!(" Alt <Click> - {tooltip} ");
        let text_width = text.chars().map(|c| c.width().unwrap_or(0)).sum::<usize>();
        for available in [text_width - 1, text_width, text_width + 1] {
            frame.geom.cols = available + 2;
            let characters = frame.render_highlight_tooltip_undertitle().unwrap();
            assert_eq!(
                characters
                    .iter()
                    .map(TerminalCharacter::width)
                    .sum::<usize>(),
                frame.geom.cols,
                "tooltip {tooltip:?}, available {available}"
            );
            assert_eq!(
                characters_to_string(&characters).contains(&text),
                available >= text_width
            );
        }
    }
}

fn right_side_indicators(show_pin: bool, show_scroll: bool) -> String {
    let mut frame = pane_frame_with(false, true, 80);
    frame.scroll_position = (1, 2);
    frame.show_pinned_indication = show_pin;
    frame.show_scroll_indication = show_scroll;
    frame
        .render_title_right_side(80)
        .map(|(characters, _)| characters_to_string(&characters))
        .unwrap_or_default()
}

#[test]
fn overlay_and_modal_frame_indicators() {
    let floating = right_side_indicators(true, true);
    assert!(floating.contains("PIN"));
    assert!(floating.contains("SCROLL"));

    let overlay = right_side_indicators(false, true);
    assert!(!overlay.contains("PIN"));
    assert!(overlay.contains("SCROLL"));

    assert!(right_side_indicators(false, false).is_empty());

    let mut modal_title = pane_frame_with(false, true, 80);
    modal_title.scroll_position = (1, 2);
    modal_title.show_scroll_indication = false;
    assert!(modal_title.bracketed_scroll_indicator(80).is_none());
}

#[test]
fn a_pane_without_scroll_or_pin_indications_has_no_right_title() {
    let mut frame = pane_frame_with(false, false, 80);
    frame.show_scroll_indication = false;
    frame.show_pinned_indication = false;
    assert!(frame.render_title_right_side(80).is_none());
}

#[test]
fn help_text_full_includes_ctrl_scroll_when_enabled_for_tiled_pane() {
    let frame = pane_frame_with(true, false, 80);
    let (chars, _) = frame.help_text_version_full(80).unwrap();
    let text = characters_to_string(&chars);
    assert!(text.contains("Ctrl <MouseScroll>"));
    assert!(text.contains("<drag borders>"));
}

#[test]
fn help_text_full_omits_ctrl_scroll_when_disabled_for_tiled_pane() {
    let frame = pane_frame_with(false, false, 80);
    let (chars, _) = frame.help_text_version_full(80).unwrap();
    let text = characters_to_string(&chars);
    assert!(!text.contains("MouseScroll"));
    assert!(text.contains("<drag borders> to resize"));
}

#[test]
fn help_text_full_includes_ctrl_scroll_when_enabled_for_floating_pane() {
    let frame = pane_frame_with(true, true, 80);
    let (chars, _) = frame.help_text_version_full(80).unwrap();
    let text = characters_to_string(&chars);
    assert!(text.contains("Ctrl <MouseScroll>"));
    assert!(text.contains("Ctrl <drag borders>"));
}

#[test]
fn help_text_full_omits_ctrl_scroll_when_disabled_for_floating_pane() {
    let frame = pane_frame_with(false, true, 80);
    let (chars, _) = frame.help_text_version_full(80).unwrap();
    let text = characters_to_string(&chars);
    assert!(!text.contains("MouseScroll"));
    assert!(text.contains("Ctrl <drag borders> to resize"));
}

#[test]
fn help_text_medium_omits_ctrl_scroll_when_disabled() {
    let frame = pane_frame_with(false, false, 40);
    let (chars, _) = frame.help_text_version_medium(40).unwrap();
    let text = characters_to_string(&chars);
    assert!(!text.contains("MouseScroll"));
    assert!(text.contains("<drag borders> resize"));
}

#[test]
fn help_text_short_omits_ctrl_scroll_when_disabled() {
    let frame = pane_frame_with(false, false, 20);
    let (chars, _) = frame.help_text_version_short(20).unwrap();
    let text = characters_to_string(&chars);
    assert!(!text.contains("MouseScroll"));
    assert!(text.contains("<drag borders>"));
}
#[test]
fn opening_ripple_only_changes_border_strokes_and_handles_narrow_frames() {
    let start = std::time::Instant::now();
    for cols in [2, 3, 5, 12, 80, 120] {
        let mut frame = pane_frame_with(true, true, cols);
        frame.title = "title─∿".into();
        frame.highlight_tooltip = Some("hint─text".into());
        let normal = frame.render().unwrap().0;
        for ms in [0, 80, 160, 320, 449, 450, 900] {
            frame.opening_ripple =
                OpeningRipple::sample(start, start + std::time::Duration::from_millis(ms), 0, cols);
            let animated = frame.render().unwrap().0;
            assert_eq!(normal.len(), animated.len());
            for (plain, wave) in normal.iter().zip(&animated) {
                assert_eq!((plain.x, plain.y), (wave.x, wave.y));
                assert_eq!(
                    plain.terminal_characters.len(),
                    wave.terminal_characters.len()
                );
                for (before, after) in plain
                    .terminal_characters
                    .iter()
                    .zip(&wave.terminal_characters)
                {
                    assert_eq!(before.width(), after.width());
                    if before.character != '─'
                        || (plain.y != 0 && plain.y != 9)
                        || ms == 0
                        || ms >= 450
                    {
                        assert_eq!(before, after);
                    }
                }
            }
            if cols >= 80 {
                assert!(characters_to_string(&animated[0].terminal_characters).contains("title─∿"));
                assert!(animated
                    .iter()
                    .any(|chunk| characters_to_string(&chunk.terminal_characters)
                        .contains("hint─text")));
            }
        }
    }
    for glyph in ['∿', '∽'] {
        assert_eq!(glyph.width(), Some(1));
    }
}

#[test]
fn opening_ripple_halves_sample_the_same_travelling_wave() {
    let start = std::time::Instant::now();
    let sample = |ms| {
        OpeningRipple::sample(start, start + std::time::Duration::from_millis(ms), 3, 70).unwrap()
    };
    let first = sample(80);
    let later = sample(300);
    let active_columns = |ripple: OpeningRipple| {
        (3..73)
            .filter(|x| ripple.stroke(*x) != "─")
            .collect::<Vec<_>>()
    };
    assert!(active_columns(first).last().unwrap() < active_columns(later).first().unwrap());
    let mut left = pane_frame_with(false, true, 35);
    left.geom.x = 3;
    let mut right = pane_frame_with(false, true, 35);
    right.geom.x = 38;
    left.opening_ripple = Some(later);
    right.opening_ripple = Some(later);
    for x in 3..73 {
        assert_eq!(left.horizontal(x), right.horizontal(x));
    }
    assert!(
        OpeningRipple::sample(start, start + std::time::Duration::from_millis(450), 3, 70)
            .is_none()
    );
    assert_eq!(
        OpeningRipple::sample(start, start, 0, 0).unwrap().stroke(0),
        "─"
    );
}

#[test]
fn narrow_titles_keep_whole_clusters_and_only_show_exit_status_when_it_fits() {
    let mut frame = pane_frame_with(false, false, 80);
    frame.title = "x👩‍💻end".into();
    assert_eq!(clipped_title(&frame.title, 0), "");
    assert_eq!(clipped_title(&frame.title, 5), "x…");
    assert_eq!(clipped_title(&frame.title, 6), "x👩‍💻…");
    for status in [None, Some(123)] {
        frame.add_exit_status(status);
        for budget in 3..=40 {
            let (chars, width) = frame.bracketed_pane_title(budget).unwrap();
            assert_eq!(width, chars.iter().map(|c| c.width()).sum::<usize>());
            assert!(
                width <= budget,
                "{:?} exceeds {budget}",
                characters_to_string(&chars)
            );
        }
    }
}

#[test]
fn truncated_titles_reserve_exactly_the_cells_the_grid_will_paint() {
    let mut frame = pane_frame_with(false, false, 80);
    frame.title.clear();
    assert!(frame.render_title_text(80, None).is_none());

    for text in [
        "editor",
        "工作中のファイル",
        "café e\u{301}ditor",
        "👩\u{200d}💻 build 👩\u{200d}💻",
        "東京-🛠️-logs",
    ] {
        frame.title = text.into();
        for budget in 0..=40 {
            let Some((characters, reserved)) = frame.render_title_text(budget, None) else {
                assert!(budget <= 6, "{text:?}, {budget}");
                continue;
            };
            let drawn = characters.iter().map(|c| c.width()).sum::<usize>();
            assert_eq!(reserved, drawn, "{text:?}, budget={budget}");
            assert!(drawn <= budget, "{text:?}, {drawn} exceeds {budget}");
        }
    }
}

#[test]
fn focus_emoji_is_part_of_the_title_and_fits_available_columns() {
    let mut frame = pane_frame_with(false, false, 80);
    assert_eq!(frame.title, "👇 pane");
    for full in [false, true] {
        frame.should_draw_pane_frames = full;
        for cols in 7..80 {
            frame.geom.cols = cols;
            let title = frame.render_one_line_title().unwrap();
            assert_eq!(title.iter().map(|c| c.width()).sum::<usize>(), cols);
        }
    }
    frame.stack_list_entry = Some(StackListEntry {
        width: 10,
        label: "pane".into(),
        is_selected: true,
        is_emphasized: false,
        stack_is_focused: true,
        border_color: None,
    });
    for focused in [false, true] {
        frame.is_main_client = focused;
        for width in 0..20 {
            let indicator = frame.bracketed_focus_indicator(width);
            assert_eq!(indicator.is_some(), focused && width >= 4);
            if let Some((characters, length)) = indicator {
                assert_eq!(characters_to_string(&characters), " 👇 ");
                assert_eq!(length, characters.iter().map(|c| c.width()).sum::<usize>());
            }
        }
    }
}

#[test]
fn agent_title_marker_and_flash_colors_leave_the_border_unchanged() {
    use crate::ui::agent_title::AgentTitle;
    use yinz_types::agent::AgentState;
    for floating in [false, true] {
        for focused in [false, true] {
            for state in [
                AgentState::Busy,
                AgentState::Idle,
                AgentState::Waiting,
                AgentState::Exited,
            ] {
                let mut frame = pane_frame_with(false, floating, 80);
                frame.focused_client = focused.then_some(ClientId::new(1));
                frame.title = "🔔 👯 [7] work [!]".into();
                frame.color = Some(PaletteColor::EightBit(99));
                frame.agent_title = AgentTitle {
                    state: Some(state),
                    hook_flash: false,
                };
                let colors = frame.style.colors.text_unselected;
                let (glyph, _, emphasis) = crate::ui::agent_title::status(state);
                let before = frame.render_title().unwrap();
                let marker = before
                    .iter()
                    .find(|ch| ch.character.to_string() == glyph)
                    .unwrap();
                assert_eq!(
                    marker.styles.foreground,
                    Some(crate::ui::agent_title::color(colors, emphasis).into())
                );
                let saved_title = frame.title.clone();
                let text = characters_to_string(&before);
                assert!(text.contains(&saved_title));
                frame.agent_title.hook_flash = true;
                let after = frame.render_title().unwrap();
                assert_eq!(frame.title, saved_title);
                assert_eq!(before.first(), after.first());
                assert_eq!(before.last(), after.last());
                let highlight = Some(colors.emphasis_0.into());
                for ch in after
                    .iter()
                    .filter(|ch| ch.character.to_string() == glyph || ch.character == 'w')
                {
                    assert_eq!(ch.styles.foreground, highlight);
                }
                frame.agent_title.state = None;
                let cleared = characters_to_string(&frame.render_title().unwrap());
                assert_eq!(
                    cleared.matches(glyph).count(),
                    saved_title.matches(glyph).count()
                );
                assert!(cleared.contains("work"));
            }
        }
    }
}

#[test]
fn agent_title_marker_survives_narrow_frames_and_participates_in_cache_equality() {
    use crate::ui::agent_title::AgentTitle;
    use yinz_types::agent::AgentState;
    for full in [false, true] {
        for width in 1..40 {
            let mut frame = pane_frame_with(false, false, width + 2);
            frame.should_draw_pane_frames = full;
            frame.title = "long title with 界 and a tail".into();
            frame.agent_title = AgentTitle {
                state: Some(AgentState::Busy),
                hook_flash: false,
            };
            let (chars, length) = if full {
                frame.render_title_left_side(width)
            } else {
                frame.bracketed_pane_title(width)
            }
            .unwrap();
            assert!(length <= width);
            assert_eq!(
                chars.iter().map(TerminalCharacter::width).sum::<usize>(),
                length
            );
            assert!(characters_to_string(&chars).contains('●'));
        }
    }
    for width in 1..40 {
        let mut frame = pane_frame_with(false, false, width + 2);
        frame.agent_title.state = Some(AgentState::Exited);
        frame.add_exit_status(Some(1));
        frame.pane_is_stacked_under = true;
        assert!(characters_to_string(&frame.render_title().unwrap()).contains('×'));
        let (characters, length) = frame.bracketed_pane_title(width).unwrap();
        assert!(length <= width);
        assert!(characters_to_string(&characters).contains('×'));
    }
    let frame = pane_frame_with(false, false, 80);
    let mut changed = pane_frame_with(false, false, 80);
    assert!(frame == changed);
    changed.agent_title.state = Some(AgentState::Idle);
    assert!(frame != changed);
    changed.agent_title.state = None;
    changed.agent_title.hook_flash = true;
    assert!(frame != changed);
}

#[test]
fn agent_title_stack_list_marker_survives_truncation_and_flash_preserves_borders() {
    use crate::ui::agent_title::AgentTitle;
    use yinz_types::agent::AgentState;
    let mut frame = pane_frame_with(false, false, 40);
    frame.agent_title = AgentTitle {
        state: Some(AgentState::Busy),
        hook_flash: false,
    };
    let mut entry = StackListEntry {
        width: 24,
        label: "agent with a long title".into(),
        is_selected: false,
        is_emphasized: false,
        stack_is_focused: false,
        border_color: Some(PaletteColor::EightBit(99)),
    };
    for width in 1..30 {
        entry.width = width;
        frame.agent_title.hook_flash = false;
        let before = frame.render_stack_list_entry(&entry);
        assert_eq!(
            before.iter().map(TerminalCharacter::width).sum::<usize>(),
            40
        );
        assert!(characters_to_string(&before).contains('●'));
        frame.agent_title.hook_flash = true;
        let after = frame.render_stack_list_entry(&entry);
        assert_eq!(characters_to_string(&before), characters_to_string(&after));
        for (old, new) in before.iter().zip(&after) {
            if new.character == '│' {
                assert_eq!(old, new);
            }
            if new.character == '●' || new.character == 'a' {
                assert_eq!(
                    new.styles.foreground,
                    Some(frame.style.colors.text_unselected.emphasis_0.into())
                );
            }
        }
    }
}

#[test]
fn focused_idle_agent_title_marker_uses_normal_background_palette() {
    for (name, source) in [
        (
            "ansi",
            include_str!("../../../../yinz-config/assets/themes/ansi.kdl"),
        ),
        (
            "catppuccin-macchiato",
            include_str!("../../../../yinz-config/assets/themes/catppuccin-macchiato.kdl"),
        ),
    ] {
        let themes = yinz_config::theme::Themes::from_string(source, false).unwrap();
        let theme = themes.get_theme(name).unwrap();
        for focused in [false, true] {
            for full in [false, true] {
                let mut frame = pane_frame_with(false, false, 40);
                frame.style.colors = theme.palette;
                frame.focused_client = focused.then_some(ClientId::new(1));
                frame.should_draw_pane_frames = full;
                frame.agent_title.state = Some(yinz_types::agent::AgentState::Idle);
                let characters = frame.render_one_line_title().unwrap();
                let marker = characters.iter().find(|ch| ch.character == '○').unwrap();
                assert_eq!(
                    marker.styles.foreground,
                    Some(frame.style.colors.text_unselected.base.into())
                );
                assert_ne!(
                    marker.styles.foreground,
                    Some(frame.style.colors.text_unselected.background.into())
                );
            }
        }
    }
}

#[test]
fn titles_style_fills_the_entire_row_with_the_viewing_clients_ribbon_colors() {
    for (name, source) in ribbon_theme_sources() {
        let themes = yinz_config::theme::Themes::from_string(source, false).unwrap();
        let theme = themes.get_theme(name).unwrap();
        for floating in [false, true] {
            for focused in [false, true] {
                for width in [0, 1, 2, 8, 40, 80] {
                    for stacked in [false, true] {
                        let mut frame = pane_frame_with(false, floating, width);
                        frame.style.colors = theme.palette;
                        frame.style.terminal = theme.terminal;
                        frame.should_draw_pane_frames = false;
                        frame.is_main_client = focused;
                        // Another client's focus must not select this client's ribbon.
                        frame.focused_client = Some(ClientId::new(2));
                        frame.title = "pane 界 with a long title".into();
                        if stacked {
                            frame.stack_list_entry = Some(StackListEntry {
                                width: 12,
                                label: "pane 界".into(),
                                is_selected: focused,
                                is_emphasized: false,
                                stack_is_focused: focused,
                                border_color: None,
                            });
                        }
                        let (before, _) = frame.render().unwrap();
                        frame.titles_style = true;
                        let (after, _) = frame.render().unwrap();
                        let colors = if focused {
                            theme.palette.ribbon_selected
                        } else {
                            theme.palette.ribbon_unselected
                        };
                        assert_ne!(colors.base, colors.background);
                        assert_eq!(before.len(), after.len());
                        for (before, after) in before.iter().zip(&after) {
                            assert_eq!(
                                characters_to_string(&before.terminal_characters),
                                characters_to_string(&after.terminal_characters)
                            );
                            for character in &after.terminal_characters {
                                assert_eq!(
                                    character.styles.background,
                                    Some(colors.background.into())
                                );
                                assert_eq!(character.styles.foreground, Some(colors.base.into()));
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn titles_style_agent_status_uses_ribbon_emphasis_colors() {
    use yinz_types::agent::AgentState;
    for (name, source) in ribbon_theme_sources() {
        let themes = yinz_config::theme::Themes::from_string(source, false).unwrap();
        let theme = themes.get_theme(name).unwrap();
        for focused in [false, true] {
            for stacked in [false, true] {
                for state in [
                    AgentState::Busy,
                    AgentState::Waiting,
                    AgentState::Idle,
                    AgentState::Exited,
                ] {
                    for flash in [false, true] {
                        let mut frame = pane_frame_with(false, false, 80);
                        frame.titles_style = true;
                        frame.should_draw_pane_frames = false;
                        frame.is_main_client = focused;
                        frame.agent_title.state = Some(state);
                        frame.agent_title.hook_flash = flash;
                        if stacked {
                            frame.stack_list_entry = Some(StackListEntry {
                                width: 20,
                                label: "pane".into(),
                                is_selected: focused,
                                is_emphasized: false,
                                stack_is_focused: focused,
                                border_color: None,
                            });
                        }
                        frame.style.colors = theme.palette;
                        let colors = frame.title_colors();
                        let (chunks, _) = frame.render().unwrap();
                        let marker = chunks[0]
                            .terminal_characters
                            .iter()
                            .find(|c| {
                                c.character.to_string() == frame.agent_title.marker().unwrap()
                            })
                            .unwrap();
                        assert_eq!(
                            marker.styles.foreground,
                            Some(frame.agent_title.marker_color(colors).into())
                        );
                        assert_eq!(marker.styles.background, Some(colors.background.into()));
                        assert_ribbon_contrast(marker);
                    }
                }
            }
        }
    }
}

#[test]
fn titles_style_leaves_the_subtitle_unchanged() {
    let mut frame = pane_frame_with(false, true, 40);
    frame.should_draw_pane_frames = false;
    frame.subtitle = Some(("review · running".into(), 1));
    let (before, _) = frame.render().unwrap();
    frame.titles_style = true;
    let (after, _) = frame.render().unwrap();
    assert_eq!(
        before.last().unwrap().terminal_characters,
        after.last().unwrap().terminal_characters
    );
}

#[test]
fn titles_style_preserves_multiplayer_cursor_swatches() {
    let mut frame = pane_frame_with(false, false, 80);
    frame.titles_style = true;
    frame.should_draw_pane_frames = false;
    frame.other_cursors_exist_in_session = true;
    frame.other_focused_clients = vec![ColorSlot::new(2)];
    let cursor_color = PaletteColor::Rgb((90, 130, 200));
    frame.style.colors.multiplayer_user_colors.player_2 = cursor_color;
    let (chunks, _) = frame.render().unwrap();
    assert!(chunks[0]
        .terminal_characters
        .iter()
        .any(|c| c.styles.background == Some(cursor_color.into())));
    assert!(chunks[0]
        .terminal_characters
        .iter()
        .any(|c| c.styles.background == Some(frame.title_colors().background.into())));

    // An explicitly styled swatch still owns its colors when its background
    // happens to match the ribbon's background.
    let mut swatch = styled_characters(" ", |styles| {
        styles.background = Some(frame.title_colors().background.into());
        styles.foreground = styles.background;
        styles.dim = Some(AnsiCode::On);
    });
    let mut before = swatch.clone();
    for character in &mut before {
        // It is a part of the title's button all the same.
        character
            .styles
            .update(|styles| styles.button = Some(ButtonCell::default()));
    }
    frame.fill_titlebar(&mut swatch);
    assert_eq!(swatch, before);
}

#[test]
fn only_titles_style_makes_the_whole_title_a_raised_button() {
    for (titles, floating) in [(false, false), (true, false), (true, true)] {
        for focused in [false, true] {
            let mut frame = pane_frame_with(false, false, 40);
            frame.titles_style = titles;
            frame.is_floating = floating;
            frame.is_main_client = focused;
            frame.should_draw_pane_frames = false;
            let expected = titles.then_some(ButtonCell {
                alternate: floating,
                ..Default::default()
            });
            let (chunks, _) = frame.render().unwrap();
            assert!(chunks[0]
                .terminal_characters
                .iter()
                .all(|character| character.styles.button == expected));
        }
    }
}

#[test]
fn inline_exit_status_stays_visible_on_ribbons_without_changing_undertitles() {
    for (name, source) in ribbon_theme_sources() {
        let themes = yinz_config::theme::Themes::from_string(source, false).unwrap();
        let theme = themes.get_theme(name).unwrap();
        for focused in [false, true] {
            for status in [Some(0), Some(1), None] {
                for stacked in [false, true] {
                    let mut frame = pane_frame_with(false, false, 100);
                    frame.style.colors = theme.palette;
                    frame.color = Some(theme.palette.frame_selected.base);
                    frame.is_main_client = focused;
                    frame.add_exit_status(status);
                    let before = frame.render_held_undertitle().unwrap();
                    frame.titles_style = true;
                    assert_eq!(before, frame.render_held_undertitle().unwrap());
                    frame.should_draw_pane_frames = false;
                    if stacked {
                        frame.stack_list_entry = Some(StackListEntry {
                            width: 12,
                            label: "pane".into(),
                            is_selected: focused,
                            is_emphasized: false,
                            stack_is_focused: focused,
                            border_color: None,
                        });
                    }
                    let (chunks, _) = frame.render().unwrap();
                    let row = &chunks[0].terminal_characters;
                    let text = characters_to_string(row);
                    assert!(text.contains("EXIT"), "{text}");
                    for character in row.iter().filter(|c| !c.character.is_whitespace()) {
                        assert_ribbon_contrast(character);
                    }
                }
            }
        }
    }
}

fn ribbon_theme_sources() -> [(&'static str, &'static str); 2] {
    [
        (
            "catppuccin-latte",
            include_str!("../../../../yinz-config/assets/themes/catppuccin-latte.kdl"),
        ),
        (
            "catppuccin-macchiato",
            include_str!("../../../../yinz-config/assets/themes/catppuccin-macchiato.kdl"),
        ),
    ]
}

fn assert_ribbon_contrast(character: &TerminalCharacter) {
    let luminance = |color| {
        let (r, g, b) = match color {
            Some(AnsiCode::RgbCode(rgb)) => rgb,
            Some(AnsiCode::ColorIndex(index)) => yinz_types::colors::eightbit_to_rgb(index),
            other => panic!("expected explicit ribbon color, got {other:?}"),
        };
        let linear = |channel: u8| {
            let value = f64::from(channel) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
    };
    let fg = luminance(character.styles.foreground);
    let bg = luminance(character.styles.background);
    let ratio = (fg.max(bg) + 0.05) / (fg.min(bg) + 0.05);
    assert!(ratio >= 4.5, "{character:?}: contrast {ratio:.2}:1 < 4.5:1");
}

#[test]
fn a_ribbon_effect_stays_on_its_side_when_both_extremes_are_readable() {
    let gray = |v| PaletteColor::Rgb((v, v, v));
    let background = gray(118);
    for value in [108, 128] {
        let color = gray(value);
        let adjusted = readable_ribbon_effect(color, background);
        assert!(contrast_ratio(adjusted, background) >= 4.5);
        assert_eq!(
            palette_luminance(adjusted) > palette_luminance(background),
            value > 118,
        );
    }
}

#[test]
fn readable_ribbon_effect_keeps_readable_colors_and_adjusts_the_rest_without_losing_them() {
    let contrast = contrast_ratio;
    let pulse = PaletteColor::Rgb((127, 142, 157));
    for background in [
        PaletteColor::Rgb((255, 255, 255)),
        PaletteColor::Rgb((0, 0, 0)),
        PaletteColor::Rgb((118, 118, 118)),
        PaletteColor::EightBit(2),
        PaletteColor::EightBit(8),
    ] {
        for color in [
            pulse,
            PaletteColor::EightBit(196),
            PaletteColor::Rgb((20, 0, 40)),
        ] {
            let adjusted = readable_ribbon_effect(color, background);
            assert!(
                contrast(adjusted, background) >= 4.5,
                "{color:?} on {background:?} -> {adjusted:?}"
            );
            if contrast(color, background) >= 4.5 {
                assert_eq!(adjusted, color);
            }
        }
    }
    // A mid gray that is unreadable on green is shaded, not replaced: it stays distinct from
    // the extremes `ribbon_foreground` falls back to, so a pulse still shows on the title.
    let green = PaletteColor::EightBit(2);
    let adjusted = readable_ribbon_effect(pulse, green);
    assert_ne!(adjusted, pulse);
    assert_ne!(adjusted, PaletteColor::Rgb((0, 0, 0)));
    assert_ne!(adjusted, PaletteColor::Rgb((255, 255, 255)));
}

#[test]
fn titles_style_preserves_readable_state_colors_and_returns_to_ribbon_defaults() {
    for (name, source) in ribbon_theme_sources() {
        let themes = yinz_config::theme::Themes::from_string(source, false).unwrap();
        let theme = themes.get_theme(name).unwrap();
        for focused in [false, true] {
            for stacked in [false, true] {
                let mut frame = pane_frame_with(false, false, 80);
                frame.style.colors = theme.palette;
                frame.titles_style = true;
                frame.should_draw_pane_frames = false;
                frame.is_main_client = focused;
                if stacked {
                    frame.stack_list_entry = Some(StackListEntry {
                        width: 20,
                        label: "pane".into(),
                        is_selected: focused,
                        is_emphasized: true,
                        stack_is_focused: focused,
                        border_color: None,
                    });
                }
                let ribbon = frame.title_colors();
                // Pulse samples, group highlights, and explicit overrides must
                // remain readable against this client's ribbon background.
                for color in [
                    PaletteColor::Rgb((127, 142, 157)),
                    theme.palette.frame_highlight.emphasis_0,
                    PaletteColor::EightBit(196),
                ] {
                    frame.color = Some(color);
                    for active in [true, false] {
                        frame.use_frame_color_for_title = active;
                        let (chunks, _) = frame.render().unwrap();
                        let text = &chunks[0].terminal_characters;
                        let title = text.iter().find(|c| c.character == 'p').unwrap();
                        assert_eq!(
                            title.styles.foreground,
                            Some(
                                if active {
                                    readable_ribbon_effect(color, ribbon.background)
                                } else {
                                    ribbon.base
                                }
                                .into()
                            )
                        );
                        assert_eq!(title.styles.background, Some(ribbon.background.into()));
                        for character in text {
                            assert_ribbon_contrast(character);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn ribbon_highlights_and_stack_decorations_use_readable_final_colors() {
    for floating in [false, true] {
        for focused in [false, true] {
            for stacked in [false, true] {
                for background in [
                    PaletteColor::Rgb((255, 255, 255)),
                    PaletteColor::EightBit(16),
                ] {
                    let readable = if background == PaletteColor::EightBit(16) {
                        PaletteColor::Rgb((255, 255, 255))
                    } else {
                        PaletteColor::Rgb((0, 0, 0))
                    };
                    let accent = if background == PaletteColor::EightBit(16) {
                        PaletteColor::Rgb((220, 220, 220))
                    } else {
                        PaletteColor::Rgb((30, 30, 30))
                    };
                    for highlight in [background, accent] {
                        let mut frame = pane_frame_with(false, floating, 80);
                        frame.titles_style = true;
                        frame.should_draw_pane_frames = false;
                        frame.is_main_client = focused;
                        for colors in [
                            &mut frame.style.colors.ribbon_selected,
                            &mut frame.style.colors.ribbon_unselected,
                        ] {
                            colors.background = background;
                            colors.base = readable;
                        }
                        frame.color = Some(highlight);
                        frame.use_frame_color_for_title = true;
                        if stacked {
                            frame.stack_list_entry = Some(StackListEntry {
                                width: 20,
                                label: "pane".into(),
                                is_selected: focused,
                                is_emphasized: false,
                                stack_is_focused: focused,
                                border_color: Some(background),
                            });
                        }
                        let (chunks, _) = frame.render().unwrap();
                        let row = &chunks[0].terminal_characters;
                        assert!(characters_to_string(row).contains("pane"));
                        let title = row.iter().find(|c| c.character == 'p').unwrap();
                        assert_eq!(
                            title.styles.foreground,
                            // A highlight matching the ribbon is shaded until it reads, not
                            // replaced by the ribbon base.
                            Some(
                                if highlight == background {
                                    readable_ribbon_effect(background, background)
                                } else {
                                    accent
                                }
                                .into()
                            )
                        );
                        for character in row {
                            assert_ne!(character.styles.dim, Some(AnsiCode::On));
                            assert_ribbon_contrast(character);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn ribbon_statuses_fall_back_when_both_emphasis_and_base_are_unreadable() {
    use yinz_types::{agent::AgentState, style::StyleDeclaration};
    for background in [
        PaletteColor::Rgb((0, 0, 0)),
        PaletteColor::Rgb((255, 255, 255)),
        PaletteColor::Rgb((100, 100, 100)),
        PaletteColor::EightBit(244),
    ] {
        let unreadable = StyleDeclaration {
            base: background,
            background,
            emphasis_0: background,
            emphasis_1: background,
            emphasis_2: background,
            emphasis_3: background,
        };
        for status in [Some(0), Some(1), None] {
            let mut frame = pane_frame_with(false, false, 80);
            frame.titles_style = true;
            frame.should_draw_pane_frames = false;
            frame.agent_title.state = Some(AgentState::Waiting);
            frame.style.colors.ribbon_selected = unreadable;
            frame.style.colors.exit_code_error.base = background;
            frame.style.colors.exit_code_success.base = background;
            frame.add_exit_status(status);
            let (chunks, _) = frame.render().unwrap();
            let row = &chunks[0].terminal_characters;
            assert!(characters_to_string(row).contains("EXIT"));
            for character in row {
                assert_ribbon_contrast(character);
            }
        }
    }
}

/// Title cells of 8 by 16 pixels in a window with normal ones of 10 by 20.
fn with_title_cells(mut frame: PaneFrame) -> PaneFrame {
    frame.title_density = Some(CellDensity {
        normal: (10, 20),
        cell: (8, 16),
    });
    frame
}

fn title_text(title: &ScaledTitle) -> String {
    let text = characters_to_string(&title.chunk.terminal_characters);
    assert_eq!(text.width(), title.width, "{text:?}");
    text
}

#[test]
fn scaled_titles_fill_the_same_columns_with_more_text() {
    let long = "a title that needs more columns than the pane has at normal size";
    // Without borders, the title leaves a column for the divider.
    for (offset, cols, width) in [(0, 40, 50), (1, 39, 49)] {
        let mut frame = with_title_cells(pane_frame_with(false, false, 40));
        frame.should_draw_pane_frames = false;
        frame.titles_style = true;
        frame.content_offset = Offset::shift_right_top_and_bottom(offset, 1, 0);
        frame.title = long.into();
        frame.geom.x = 3;
        frame.geom.y = 2;
        let normal = frame.render().unwrap().0;
        let normal = characters_to_string(&normal[0].terminal_characters);
        let [title] = frame.scaled_titles() else {
            panic!("one title")
        };
        assert_eq!(
            (title.x, title.y, title.cols, title.width),
            (3, 2, cols, width)
        );
        assert!(title_text(title).trim().width() > normal.trim().width());
        // Its ribbon goes from edge to edge.
        assert!(title
            .chunk
            .terminal_characters
            .iter()
            .all(|character| character.styles.background.is_some()));
    }

    // In a border it goes from corner to corner, and has neither.
    let mut frame = with_title_cells(pane_frame_with(false, false, 42));
    frame.title = "pane".into();
    let [title] = frame.scaled_titles() else {
        panic!("one title")
    };
    assert_eq!((title.x, title.y, title.cols, title.width), (1, 0, 40, 50));
    let text = title_text(title);
    assert!(!text.contains(['┌', '┐', '╭', '╮']), "{text:?}");
    assert!(text.contains(" pane ") && text.ends_with("──"), "{text:?}");

    // Where whole cells end short of the corner, the border goes on in one that is cut off.
    let mut frame = with_title_cells(pane_frame_with(false, false, 41));
    frame.title = "pane".into();
    let [title] = frame.scaled_titles() else {
        panic!("one title")
    };
    assert_eq!((title.cols, title.width), (39, 49));
    assert!(title_text(title).ends_with("──"));

    // Normal cells, and an omitted title, need none.
    assert!(pane_frame_with(false, false, 42).scaled_titles().is_empty());
    let mut omitted = with_title_cells(pane_frame_with(false, false, 42));
    omitted.omit_title = true;
    assert!(omitted.scaled_titles().is_empty());
    // One row has no room for larger text.
    let mut large = pane_frame_with(false, false, 42);
    large.title_density = Some(CellDensity {
        normal: (8, 16),
        cell: (10, 20),
    });
    assert!(large.scaled_titles().is_empty());
}

#[test]
fn scaled_subtitles_and_stack_entries_have_rows_of_their_own() {
    let mut frame = with_title_cells(pane_frame_with(false, false, 42));
    frame.content_offset = Offset::frame(1);
    frame.subtitle = Some(("review · running".into(), 1));
    let [_, subtitle] = frame.scaled_titles() else {
        panic!("a title and a subtitle")
    };
    assert_eq!(
        (subtitle.x, subtitle.y, subtitle.cols, subtitle.width),
        (1, 1, 40, 50)
    );
    assert_eq!(title_text(subtitle).trim(), "review · running");

    let mut entry = with_title_cells(pane_frame_with(false, false, 40));
    entry.stack_list_entry = Some(StackListEntry {
        width: 6,
        label: "member".into(),
        is_selected: true,
        is_emphasized: false,
        stack_is_focused: true,
        border_color: None,
    });
    let [title] = entry.scaled_titles() else {
        panic!("one entry")
    };
    assert_eq!((title.cols, title.width), (40, 50));
    assert!(title_text(title).contains("> │ member │"));
}

#[test]
fn pin_hit_target_follows_a_scaled_title() {
    for cols in [20, 41, 80] {
        let mut frame = with_title_cells(pane_frame_with(false, true, cols));
        frame.title = "pane".into();
        frame.content_offset = Offset::frame(1);
        let [title] = frame.scaled_titles() else {
            panic!("one title")
        };
        let text = title_text(title);
        let pin = text.rfind(" PIN [").map(|at| text[..at].width() + 5);
        // Every normal cell that shows a pixel of the checkbox takes the click.
        let hit = pin.map(|start| start * 8..(start + 3) * 8);
        for column in 0..cols - 2 {
            let shown = hit
                .as_ref()
                .is_some_and(|hit| column * 10 < hit.end && hit.start < (column + 1) * 10);
            assert_eq!(
                frame.clicked_on_pinned(Position::new(-1, column as u16)),
                shown,
                "column {column} of {text:?}"
            );
        }
        assert!(cols < 41 || hit.is_some());
    }
}
