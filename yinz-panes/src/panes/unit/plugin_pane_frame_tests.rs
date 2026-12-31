use super::tests::{frame_params, test_plugin_pane};
use crate::pane::Pane;
use crate::pane::PluginPaneControl;
use yinz_types::data::InputMode;
use yinz_types::internal_ids::ClientId;
use yinz_types::pane_size::Offset;

#[test]
fn plugin_control_capability_reports_loading_errors_without_terminal_io() {
    let mut plugin = test_plugin_pane(5, 60, Offset::default());
    let pane: &mut dyn Pane = &mut plugin;
    let client = ClientId::new(1);
    pane.add_client(client);
    assert!(pane.terminal().is_none());
    assert!(pane.plugin_control().is_some());
    assert!(pane.terminal_mut().is_none());
    let mut loading = crate::ui::loading_indication::LoadingIndication::default();
    loading.indicate_loading_error("capability loading error".into());
    pane.plugin_control_mut()
        .unwrap()
        .update_loading_indication(loading);
    assert!(pane
        .dump_screen(false, Some(client))
        .contains("capability loading error"));
}

#[test]
fn removing_a_client_only_clears_its_own_frame_override() {
    let client = ClientId::new(1);
    let other = ClientId::new(2);
    let mut pane = test_plugin_pane(5, 60, Offset::default());
    pane.add_client(other);
    for owner in [None, Some(other), Some(client)] {
        pane.add_client(client);
        pane.add_highlight_pane_frame_color_override(Some("highlight".into()), owner);
        assert_eq!(
            pane.frame_color_override(client),
            (owner != Some(other)).then_some((pane.style.colors.frame_highlight.base, 1.0))
        );
        let previous_override = pane.pane_frame_color_override.clone();
        pane.set_should_render(false);
        pane.remove_client(client);
        assert_eq!(
            pane.pane_frame_color_override,
            if owner == Some(client) {
                None
            } else {
                previous_override
            }
        );
        assert_eq!(pane.should_render(), owner == Some(client));
        assert_eq!(
            pane.should_render.get(&other),
            Some(&(owner == Some(client)))
        );
    }
}

#[test]
fn attaching_a_client_initializes_loading_without_restarting_completed_loads() {
    let mut pane = test_plugin_pane(5, 60, Offset::default());
    // No start timestamp: the loading text is visible without waiting for its grace period.
    pane.loading_indication = Default::default();
    let loading = ClientId::new(1);
    pane.add_client(loading);
    assert!(pane.dump_screen(false, Some(loading)).contains("Loading"));
    pane.loading_indication.ended = true;
    let loaded = ClientId::new(2);
    pane.add_client(loaded);
    assert!(pane.grids.contains_key(&loaded));
    assert!(pane.dump_screen(false, Some(loaded)).trim().is_empty());
}

#[test]
fn frames_are_cached_per_client_but_pinned_frames_redraw() {
    let client = ClientId::new(1);
    let other = ClientId::new(2);
    let mut pane = test_plugin_pane(5, 60, Offset::frame(1));
    let render = |pane: &mut super::PluginPane, client| {
        pane.render_frame(client, frame_params(), InputMode::Normal)
            .unwrap()
            .is_some()
    };
    assert!(render(&mut pane, client));
    assert!(!render(&mut pane, client));
    assert!(render(&mut pane, other));
    pane.invalidate_frame(client);
    assert!(!render(&mut pane, other));
    assert!(render(&mut pane, client));
    assert!(!render(&mut pane, client));
    pane.invalidate_all_frames();
    for id in [client, other] {
        assert!(render(&mut pane, id));
        assert!(!render(&mut pane, id));
    }
    pane.set_borderless(true);
    pane.update_name("renamed");
    assert!(!render(&mut pane, client));
    pane.set_borderless(false);
    assert!(render(&mut pane, client));
    assert!(!render(&mut pane, client));
    pane.toggle_pinned();
    assert!(render(&mut pane, client));
    assert!(render(&mut pane, client));
}

#[test]
fn mixed_kitty_and_text_in_a_plugin_frame_preserve_placement_order() {
    use crate::panes::kitty_graphics::{test_support::apc_b64, KittyHostSupport};
    use yinz_types::pane_size::SizeInPixels;

    let client = ClientId::new(1);
    let mut pane = test_plugin_pane(5, 40, Offset::default());
    *pane.character_cell_size.borrow_mut() = Some(SizeInPixels {
        width: 8,
        height: 21,
    });
    pane.update_kitty_host_support(KittyHostSupport::Supported);
    let mut frame = b"\x1b[31ma\x1b[m\x1b[2;3H\x1b]10;?\x07".to_vec();
    frame.extend(apc_b64("a=T,f=32,s=1,v=1,i=1,C=1", &[255; 4]));
    frame.extend_from_slice(b"\x1b[32mB\x1b[mC");
    pane.handle_plugin_bytes(client, frame);

    let grid = pane.grids.get_mut(&client).unwrap();
    let placement = &grid.kitty_placements()[0];
    assert_eq!(
        (placement.display_rect.x, placement.display_rect.y),
        (16, 21)
    );
    let screen = grid.dump_screen(false);
    let lines: Vec<_> = screen.lines().collect();
    assert_eq!(lines[0].trim_end(), "a");
    assert_eq!(lines[1].trim_end(), "  BC");
    // The OSC 10 query is answered locally from the application baseline; plugin
    // panes have no PTY, so the reply is discarded like any other.
    assert!(grid.take_pending_messages_to_pty().is_empty());
    assert!(!grid.has_pending_forwarded_queries());
}

#[test]
fn snapshots_use_the_requested_client_and_disconnect_forgets_parser_state() {
    let mut pane = test_plugin_pane(5, 60, Offset::default());
    let low = ClientId::new(1);
    let high = ClientId::new(2);
    pane.handle_plugin_bytes(high, b"higher".to_vec());
    pane.handle_plugin_bytes(low, b"\x1b[31mlower".to_vec());
    assert!(pane.pane_contents(None, false, None).viewport.is_empty());
    for ansi in [false, true] {
        let contents = if ansi {
            pane.pane_contents_with_ansi(Some(low), false, None)
        } else {
            pane.pane_contents(Some(low), false, None)
        };
        assert!(contents.viewport.concat().contains("lower"));
    }
    pane.handle_plugin_bytes(low, b"\x1b[".to_vec());
    pane.remove_client(low);
    assert!(!pane.vte_parsers.contains_key(&low));
    assert!(!pane.kitty_interceptors.contains_key(&low));
    assert!(!pane.should_render.contains_key(&low));
    assert!(pane
        .pane_contents(Some(high), false, None)
        .viewport
        .concat()
        .contains("higher"));
    assert!(pane
        .pane_contents_with_ansi(Some(high), false, None)
        .viewport
        .concat()
        .contains("higher"));
    pane.handle_plugin_bytes(low, b"reused".to_vec());
    assert!(pane
        .pane_contents(Some(low), false, None)
        .viewport
        .concat()
        .contains("reused"));
    pane.remove_client(low);
    pane.remove_client(high);
    // Painting a frame must not recreate a disconnected client's empty grid.
    pane.render_frame(low, frame_params(), InputMode::Normal)
        .unwrap();
    assert!(pane.grids.is_empty());
    assert!(pane
        .pane_contents(Some(low), false, None)
        .viewport
        .is_empty());
    assert!(pane
        .pane_contents_with_ansi(Some(low), false, None)
        .viewport
        .is_empty());
}

#[test]
fn runs_and_reconstructed_prefixes_preserve_plugin_output() {
    let client = ClientId::new(1);
    let prefix = b"\x1b_Xignored\x1b\\";
    for split in 0..=2 {
        let mut pane = test_plugin_pane(10, 40, Offset::default());
        pane.handle_plugin_bytes(client, prefix[..split].to_vec());
        let mut frame = prefix[split..].to_vec();
        frame.extend_from_slice(b"head\x1b_Xignored\x1b\\tail\x1b_Gq=2,a=d,d=A\x1b\\end");
        pane.handle_plugin_bytes(client, frame);

        let grid = pane.grids.get_mut(&client).expect("plugin grid");
        assert_eq!(grid.dump_screen(false).trim_end(), "headtailend");
        assert_eq!(grid.kitty_commands_handled(), 1);
        assert!(grid.take_pending_messages_to_pty().is_empty());
        assert!(!grid.has_pending_forwarded_queries());
    }
}

fn terminal_theme(shade: u8) -> yinz_types::style::TerminalTheme {
    yinz_types::style::TerminalTheme {
        foreground: (shade, 2, 3),
        background: (shade, 5, 6),
        ansi: [(shade, 8, 9); 16],
    }
}

/// The default foreground and background and the red that a client's content has now.
fn painted_colors(
    pane: &mut super::PluginPane,
    client: ClientId,
) -> Vec<[Option<crate::panes::terminal_character::AnsiCode>; 3]> {
    let (chunks, ..) = pane.render(Some(client)).unwrap().unwrap();
    assert!(!chunks.is_empty());
    let mut colors: Vec<_> = chunks
        .iter()
        .map(|chunk| {
            assert_eq!(chunk.theme_background, chunk.pane_default_bg.is_some());
            [
                chunk.pane_default_fg,
                chunk.pane_default_bg,
                chunk.changed_colors.and_then(|colors| colors[1]),
            ]
        })
        .collect();
    colors.dedup();
    colors
}

#[test]
fn plugin_output_takes_the_session_terminal_theme() {
    use crate::panes::terminal_character::AnsiCode::RgbCode;
    let expected = |theme: yinz_types::style::TerminalTheme| {
        vec![[theme.foreground, theme.background, theme.ansi[1]].map(|rgb| Some(RgbCode(rgb)))]
    };
    let client = ClientId::new(1);
    let mut pane = test_plugin_pane(5, 60, Offset::default());
    pane.style.terminal = Some(terminal_theme(10));
    pane.handle_plugin_frame(client, b"\x1b[31mplugin".to_vec(), None);
    assert_eq!(
        painted_colors(&mut pane, client),
        expected(terminal_theme(10))
    );

    // A changed theme recolors what the plugin already drew, without another frame from it.
    pane.update_terminal_theme(Some(terminal_theme(20)));
    assert_eq!(
        painted_colors(&mut pane, client),
        expected(terminal_theme(20))
    );
    let later = ClientId::new(2);
    pane.handle_plugin_frame(later, b"\x1b[31mplugin".to_vec(), None);
    assert_eq!(
        painted_colors(&mut pane, later),
        expected(terminal_theme(20))
    );

    // Without a terminal block each viewer's own colors show.
    pane.update_terminal_theme(None);
    for client in [client, later] {
        assert_eq!(painted_colors(&mut pane, client), vec![[None; 3]]);
    }
}

#[test]
fn a_theme_change_recolors_loading_errors_but_not_plugin_frames() {
    use crate::panes::terminal_character::AnsiCode;
    use yinz_types::data::PaletteColor;
    let (failed, drawn) = (ClientId::new(1), ClientId::new(2));
    let mut pane = test_plugin_pane(5, 60, Offset::default());
    pane.add_client(failed);
    let mut loading = crate::ui::loading_indication::LoadingIndication::default();
    loading.indicate_loading_error("broken".into());
    pane.update_loading_indication(loading);
    pane.handle_plugin_frame(drawn, b"frame".to_vec(), None);

    let mut theme = pane.style.colors;
    theme.exit_code_error.base = PaletteColor::Rgb((9, 8, 7));
    pane.update_theme(theme);
    let (chunks, ..) = pane.render(Some(failed)).unwrap().unwrap();
    let error = chunks
        .iter()
        .flat_map(|chunk| &chunk.terminal_characters)
        .find(|character| character.character == 'E')
        .unwrap();
    assert_eq!(error.styles.foreground, Some(AnsiCode::RgbCode((9, 8, 7))));
    assert_eq!(pane.dump_screen(false, Some(drawn)).trim(), "frame");
}

#[test]
fn plugin_frames_keep_the_calculated_fade_color() {
    use crate::panes::terminal_character::AnsiCode;
    use yinz_types::data::PaletteColor;

    let mut pane = test_plugin_pane(5, 60, Offset::frame(1));
    pane.flash_pane_frame_color_override(std::time::Instant::now());
    for color in [Some(PaletteColor::Rgb((30, 40, 50))), None] {
        let mut params = frame_params();
        params.color = color;
        let (frame, _) = pane
            .render_frame(ClientId::new(1), params, InputMode::Normal)
            .unwrap()
            .unwrap();
        assert!(!frame.is_empty());
        assert!(frame
            .iter()
            .flat_map(|chunk| &chunk.terminal_characters)
            .all(|character| character.styles.foreground
                == Some(color.map(Into::into).unwrap_or(AnsiCode::Reset))));
    }
}

#[test]
fn tab_bar_ribbon_arrows_apply_only_to_the_selected_frame() {
    let mut pane = test_plugin_pane(1, 10, Offset::default());
    let a = ClientId::new(1);
    let b = ClientId::new(2);
    let frame = || b"|\x1bPyribbon;x66,65,83,69\x1b\\|".to_vec();
    let expected = |arrows| if arrows { "| BASE |" } else { "| BASE |" };
    for default in [true, false] {
        pane.update_arrow_fonts(default);
        pane.handle_plugin_frame(a, frame(), Some(!default));
        pane.handle_plugin_frame(b, frame(), Some(default));
        assert_eq!(
            pane.dump_screen(false, Some(a)).trim_end(),
            expected(!default)
        );
        assert_eq!(
            pane.dump_screen(false, Some(b)).trim_end(),
            expected(default)
        );
        pane.handle_plugin_bytes(a, frame());
        assert_eq!(
            pane.dump_screen(false, Some(a)).trim_end(),
            expected(default)
        );
        pane.remove_client(b);
        pane.handle_plugin_frame(b, frame(), Some(!default));
        assert_eq!(
            pane.dump_screen(false, Some(b)).trim_end(),
            expected(!default)
        );
        assert_eq!(
            pane.dump_screen(false, Some(a)).trim_end(),
            expected(default)
        );
    }
}
