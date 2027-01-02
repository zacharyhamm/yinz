use super::super::TerminalPane;
use crate::pane::PaneGeometry;
use crate::pane::TerminalPaneOps;
use crate::pane::TiledGridPane;
use crate::pane::{Pane, TerminalPaneIo};
use crate::panes::sixel::SixelImageStore;
use crate::panes::PaneEnvironment;
use crate::ui::pane_boundaries_frame::FrameParams;
use insta::assert_snapshot;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use unicode_width::UnicodeWidthStr;
use yinz_types::internal_ids::ClientId;
use yinz_types::position::Position;
use yinz_types::style::{Palette, Style};
use yinz_types::{
    agent::{AgentInfo, AgentSettings, AgentSource, AgentState},
    pane_size::{Offset, PaneGeom, SizeInPixels},
};
use {
    yinz_types::data::{InputMode, PaletteColor},
    yinz_types::input::command::RunCommand,
};

use std::fmt::Write;

fn read_fixture(fixture_name: &str) -> Vec<u8> {
    let mut path_to_file = std::path::PathBuf::new();
    path_to_file.push("../src");
    path_to_file.push("tests");
    path_to_file.push("fixtures");
    path_to_file.push(fixture_name);
    std::fs::read(path_to_file)
        .unwrap_or_else(|_| panic!("could not read fixture {:?}", fixture_name))
}

#[test]
pub fn scrolling_inside_a_pane() {
    let mut fake_win_size = PaneGeom::default();
    fake_win_size.cols.set_inner(121);
    fake_win_size.rows.set_inner(20);

    let pid = 1;
    let style = Style::default();
    let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
    let terminal_emulator_colors = Rc::new(RefCell::new(Palette::default()));
    let terminal_emulator_color_codes = Rc::new(RefCell::new(HashMap::new()));
    let debug = false;
    let arrow_fonts = true;
    let styled_underlines = true;
    let osc8_hyperlinks = true;
    let explicitly_disable_kitty_keyboard_protocol = false;
    let mut terminal_pane = TerminalPane::new(
        crate::TerminalId::new(pid),
        fake_win_size,
        style,
        0,
        String::new(),
        None,
        None,
        None,
        &PaneEnvironment {
            sixel_image_store,
            terminal_emulator_colors,
            terminal_emulator_color_codes,
            debug,
            arrow_fonts,
            styled_underlines,
            osc8_hyperlinks,
            explicitly_disable_kitty_keyboard_protocol,
            ..PaneEnvironment::default()
        },
    ); // 0 is the pane index
    let mut text_to_fill_pane = String::new();
    for i in 0..30 {
        writeln!(&mut text_to_fill_pane, "\rline {}", i + 1).unwrap();
    }
    terminal_pane.handle_pty_bytes(text_to_fill_pane.into_bytes());
    terminal_pane.scroll_up(10);
    assert_snapshot!(format!("{:?}", terminal_pane.grid));
    terminal_pane.scroll_down(3);
    assert_snapshot!(format!("{:?}", terminal_pane.grid));
    terminal_pane.clear_scroll();
    assert_snapshot!(format!("{:?}", terminal_pane.grid));
}

#[test]
pub fn sixel_image_inside_terminal_pane() {
    let mut fake_win_size = PaneGeom::default();
    fake_win_size.cols.set_inner(121);
    fake_win_size.rows.set_inner(20);

    let pid = 1;
    let style = Style::default();
    let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
    let terminal_emulator_colors = Rc::new(RefCell::new(Palette::default()));
    let terminal_emulator_color_codes = Rc::new(RefCell::new(HashMap::new()));
    let character_cell_size = Rc::new(RefCell::new(Some(SizeInPixels {
        width: 8,
        height: 21,
    })));
    let debug = false;
    let arrow_fonts = true;
    let styled_underlines = true;
    let osc8_hyperlinks = true;
    let explicitly_disable_kitty_keyboard_protocol = false;
    let mut terminal_pane = TerminalPane::new(
        crate::TerminalId::new(pid),
        fake_win_size,
        style,
        0,
        String::new(),
        None,
        None,
        None,
        &PaneEnvironment {
            character_cell_size,
            sixel_image_store,
            terminal_emulator_colors,
            terminal_emulator_color_codes,
            debug,
            arrow_fonts,
            styled_underlines,
            osc8_hyperlinks,
            explicitly_disable_kitty_keyboard_protocol,
            ..PaneEnvironment::default()
        },
    ); // 0 is the pane index
    let sixel_image_bytes = "\u{1b}Pq
        #0;2;0;0;0#1;2;100;100;0#2;2;0;100;0
        #1~~@@vv@@~~@@~~$
        #2??}}GG}}??}}??-
        #1!14@
        \u{1b}\\";

    terminal_pane.handle_pty_bytes(Vec::from(sixel_image_bytes.as_bytes()));
    assert_snapshot!(format!("{:?}", terminal_pane.grid));
}

#[test]
pub fn partial_sixel_image_inside_terminal_pane() {
    // here we test to make sure we partially render an image that is partially hidden in the
    // scrollbuffer
    let mut fake_win_size = PaneGeom::default();
    fake_win_size.cols.set_inner(121);
    fake_win_size.rows.set_inner(20);

    let pid = 1;
    let style = Style::default();
    let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
    let terminal_emulator_colors = Rc::new(RefCell::new(Palette::default()));
    let terminal_emulator_color_codes = Rc::new(RefCell::new(HashMap::new()));
    let character_cell_size = Rc::new(RefCell::new(Some(SizeInPixels {
        width: 8,
        height: 21,
    })));
    let debug = false;
    let arrow_fonts = true;
    let styled_underlines = true;
    let osc8_hyperlinks = true;
    let explicitly_disable_kitty_keyboard_protocol = false;
    let mut terminal_pane = TerminalPane::new(
        crate::TerminalId::new(pid),
        fake_win_size,
        style,
        0,
        String::new(),
        None,
        None,
        None,
        &PaneEnvironment {
            character_cell_size,
            sixel_image_store,
            terminal_emulator_colors,
            terminal_emulator_color_codes,
            debug,
            arrow_fonts,
            styled_underlines,
            osc8_hyperlinks,
            explicitly_disable_kitty_keyboard_protocol,
            ..PaneEnvironment::default()
        },
    ); // 0 is the pane index
    let pane_content = read_fixture("sixel-image-500px.six");
    terminal_pane.handle_pty_bytes(pane_content);
    assert_snapshot!(format!("{:?}", terminal_pane.grid));
}

#[test]
pub fn overflowing_sixel_image_inside_terminal_pane() {
    // here we test to make sure we properly render an image that overflows both in the width and
    // height of the pane
    let mut fake_win_size = PaneGeom::default();
    fake_win_size.cols.set_inner(50);
    fake_win_size.rows.set_inner(20);

    let pid = 1;
    let style = Style::default();
    let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
    let terminal_emulator_colors = Rc::new(RefCell::new(Palette::default()));
    let terminal_emulator_color_codes = Rc::new(RefCell::new(HashMap::new()));
    let character_cell_size = Rc::new(RefCell::new(Some(SizeInPixels {
        width: 8,
        height: 21,
    })));
    let debug = false;
    let arrow_fonts = true;
    let styled_underlines = true;
    let osc8_hyperlinks = true;
    let explicitly_disable_kitty_keyboard_protocol = false;
    let mut terminal_pane = TerminalPane::new(
        crate::TerminalId::new(pid),
        fake_win_size,
        style,
        0,
        String::new(),
        None,
        None,
        None,
        &PaneEnvironment {
            character_cell_size,
            sixel_image_store,
            terminal_emulator_colors,
            terminal_emulator_color_codes,
            debug,
            arrow_fonts,
            styled_underlines,
            osc8_hyperlinks,
            explicitly_disable_kitty_keyboard_protocol,
            ..PaneEnvironment::default()
        },
    ); // 0 is the pane index
    let pane_content = read_fixture("sixel-image-500px.six");
    terminal_pane.handle_pty_bytes(pane_content);
    assert_snapshot!(format!("{:?}", terminal_pane.grid));
}

#[test]
pub fn scrolling_through_a_sixel_image() {
    let mut fake_win_size = PaneGeom::default();
    fake_win_size.cols.set_inner(121);
    fake_win_size.rows.set_inner(20);

    let pid = 1;
    let style = Style::default();
    let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
    let terminal_emulator_colors = Rc::new(RefCell::new(Palette::default()));
    let terminal_emulator_color_codes = Rc::new(RefCell::new(HashMap::new()));
    let character_cell_size = Rc::new(RefCell::new(Some(SizeInPixels {
        width: 8,
        height: 21,
    })));
    let debug = false;
    let arrow_fonts = true;
    let styled_underlines = true;
    let osc8_hyperlinks = true;
    let explicitly_disable_kitty_keyboard_protocol = false;
    let mut terminal_pane = TerminalPane::new(
        crate::TerminalId::new(pid),
        fake_win_size,
        style,
        0,
        String::new(),
        None,
        None,
        None,
        &PaneEnvironment {
            character_cell_size,
            sixel_image_store,
            terminal_emulator_colors,
            terminal_emulator_color_codes,
            debug,
            arrow_fonts,
            styled_underlines,
            osc8_hyperlinks,
            explicitly_disable_kitty_keyboard_protocol,
            ..PaneEnvironment::default()
        },
    ); // 0 is the pane index
    let mut text_to_fill_pane = String::new();
    for i in 0..30 {
        writeln!(&mut text_to_fill_pane, "\rline {}", i + 1).unwrap();
    }
    writeln!(&mut text_to_fill_pane, "\r").unwrap();
    let pane_sixel_content = read_fixture("sixel-image-500px.six");
    terminal_pane.handle_pty_bytes(text_to_fill_pane.into_bytes());
    terminal_pane.handle_pty_bytes(pane_sixel_content);
    terminal_pane.scroll_up(10);
    assert_snapshot!(format!("{:?}", terminal_pane.grid));
    terminal_pane.scroll_down(3);
    assert_snapshot!(format!("{:?}", terminal_pane.grid));
    terminal_pane.clear_scroll();
    assert_snapshot!(format!("{:?}", terminal_pane.grid));
}

#[test]
pub fn multiple_sixel_images_in_pane() {
    let mut fake_win_size = PaneGeom::default();
    fake_win_size.cols.set_inner(121);
    fake_win_size.rows.set_inner(20);

    let pid = 1;
    let style = Style::default();
    let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
    let terminal_emulator_colors = Rc::new(RefCell::new(Palette::default()));
    let terminal_emulator_color_codes = Rc::new(RefCell::new(HashMap::new()));
    let character_cell_size = Rc::new(RefCell::new(Some(SizeInPixels {
        width: 8,
        height: 21,
    })));
    let debug = false;
    let arrow_fonts = true;
    let styled_underlines = true;
    let osc8_hyperlinks = true;
    let explicitly_disable_kitty_keyboard_protocol = false;
    let mut terminal_pane = TerminalPane::new(
        crate::TerminalId::new(pid),
        fake_win_size,
        style,
        0,
        String::new(),
        None,
        None,
        None,
        &PaneEnvironment {
            character_cell_size,
            sixel_image_store,
            terminal_emulator_colors,
            terminal_emulator_color_codes,
            debug,
            arrow_fonts,
            styled_underlines,
            osc8_hyperlinks,
            explicitly_disable_kitty_keyboard_protocol,
            ..PaneEnvironment::default()
        },
    ); // 0 is the pane index
    let mut text_to_fill_pane = String::new();
    for i in 0..5 {
        writeln!(&mut text_to_fill_pane, "\rline {}", i + 1).unwrap();
    }
    writeln!(&mut text_to_fill_pane, "\r").unwrap();
    let pane_sixel_content = read_fixture("sixel-image-500px.six");
    terminal_pane.handle_pty_bytes(pane_sixel_content.clone()); // one image above text
    terminal_pane.handle_pty_bytes(text_to_fill_pane.into_bytes());
    terminal_pane.handle_pty_bytes(pane_sixel_content); // one image below text
    terminal_pane.scroll_up(20); // scroll up to see both images
    assert_snapshot!(format!("{:?}", terminal_pane.grid));
}

#[test]
pub fn resizing_pane_with_sixel_images() {
    // here we test, for example, that sixel images don't wrap with other lines
    let mut fake_win_size = PaneGeom::default();
    fake_win_size.cols.set_inner(121);
    fake_win_size.rows.set_inner(20);

    let pid = 1;
    let style = Style::default();
    let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
    let terminal_emulator_colors = Rc::new(RefCell::new(Palette::default()));
    let terminal_emulator_color_codes = Rc::new(RefCell::new(HashMap::new()));
    let character_cell_size = Rc::new(RefCell::new(Some(SizeInPixels {
        width: 8,
        height: 21,
    })));
    let debug = false;
    let arrow_fonts = true;
    let styled_underlines = true;
    let osc8_hyperlinks = true;
    let explicitly_disable_kitty_keyboard_protocol = false;
    let mut terminal_pane = TerminalPane::new(
        crate::TerminalId::new(pid),
        fake_win_size,
        style,
        0,
        String::new(),
        None,
        None,
        None,
        &PaneEnvironment {
            character_cell_size,
            sixel_image_store,
            terminal_emulator_colors,
            terminal_emulator_color_codes,
            debug,
            arrow_fonts,
            styled_underlines,
            osc8_hyperlinks,
            explicitly_disable_kitty_keyboard_protocol,
            ..PaneEnvironment::default()
        },
    ); // 0 is the pane index
    let mut text_to_fill_pane = String::new();
    for i in 0..5 {
        writeln!(&mut text_to_fill_pane, "\rline {}", i + 1).unwrap();
    }
    writeln!(&mut text_to_fill_pane, "\r").unwrap();
    let pane_sixel_content = read_fixture("sixel-image-500px.six");
    terminal_pane.handle_pty_bytes(pane_sixel_content.clone());
    terminal_pane.handle_pty_bytes(text_to_fill_pane.into_bytes());
    terminal_pane.handle_pty_bytes(pane_sixel_content);
    let mut new_win_size = PaneGeom::default();
    new_win_size.cols.set_inner(100);
    new_win_size.rows.set_inner(20);
    terminal_pane.set_geom(new_win_size);
    terminal_pane.scroll_up(20); // scroll up to see both images
    assert_snapshot!(format!("{:?}", terminal_pane.grid));
}

#[test]
pub fn changing_character_cell_size_with_sixel_images() {
    let mut fake_win_size = PaneGeom::default();
    fake_win_size.cols.set_inner(121);
    fake_win_size.rows.set_inner(20);

    let pid = 1;
    let style = Style::default();
    let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
    let terminal_emulator_colors = Rc::new(RefCell::new(Palette::default()));
    let terminal_emulator_color_codes = Rc::new(RefCell::new(HashMap::new()));
    let character_cell_size = Rc::new(RefCell::new(Some(SizeInPixels {
        width: 8,
        height: 21,
    })));
    let debug = false;
    let arrow_fonts = true;
    let styled_underlines = true;
    let osc8_hyperlinks = true;
    let explicitly_disable_kitty_keyboard_protocol = false;
    let mut terminal_pane = TerminalPane::new(
        crate::TerminalId::new(pid),
        fake_win_size,
        style,
        0,
        String::new(),
        None,
        None,
        None,
        &PaneEnvironment {
            character_cell_size: character_cell_size.clone(),
            sixel_image_store,
            terminal_emulator_colors,
            terminal_emulator_color_codes,
            debug,
            arrow_fonts,
            styled_underlines,
            osc8_hyperlinks,
            explicitly_disable_kitty_keyboard_protocol,
            ..PaneEnvironment::default()
        },
    ); // 0 is the pane index
    let mut text_to_fill_pane = String::new();
    for i in 0..5 {
        writeln!(&mut text_to_fill_pane, "\rline {}", i + 1).unwrap();
    }
    writeln!(&mut text_to_fill_pane, "\r").unwrap();
    let pane_sixel_content = read_fixture("sixel-image-500px.six");
    terminal_pane.handle_pty_bytes(pane_sixel_content.clone());
    terminal_pane.handle_pty_bytes(text_to_fill_pane.into_bytes());
    terminal_pane.handle_pty_bytes(pane_sixel_content);
    // here the new_win_size is the same as the old one, we just update the character_cell_size
    // which will be picked up upon resize (which is why we're doing set_geom below)
    let mut new_win_size = PaneGeom::default();
    new_win_size.cols.set_inner(121);
    new_win_size.rows.set_inner(20);
    *character_cell_size.borrow_mut() = Some(SizeInPixels {
        width: 8,
        height: 18,
    });
    terminal_pane.set_geom(new_win_size);
    terminal_pane.scroll_up(10); // scroll up to see both images
    assert_snapshot!(format!("{:?}", terminal_pane.grid));
}

#[test]
pub fn keep_working_after_corrupted_sixel_image() {
    let mut fake_win_size = PaneGeom::default();
    fake_win_size.cols.set_inner(121);
    fake_win_size.rows.set_inner(20);

    let pid = 1;
    let style = Style::default();
    let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
    let terminal_emulator_colors = Rc::new(RefCell::new(Palette::default()));
    let terminal_emulator_color_codes = Rc::new(RefCell::new(HashMap::new()));
    let character_cell_size = Rc::new(RefCell::new(Some(SizeInPixels {
        width: 8,
        height: 21,
    })));
    let debug = false;
    let arrow_fonts = true;
    let styled_underlines = true;
    let osc8_hyperlinks = true;
    let explicitly_disable_kitty_keyboard_protocol = false;
    let mut terminal_pane = TerminalPane::new(
        crate::TerminalId::new(pid),
        fake_win_size,
        style,
        0,
        String::new(),
        None,
        None,
        None,
        &PaneEnvironment {
            character_cell_size,
            sixel_image_store,
            terminal_emulator_colors,
            terminal_emulator_color_codes,
            debug,
            arrow_fonts,
            styled_underlines,
            osc8_hyperlinks,
            explicitly_disable_kitty_keyboard_protocol,
            ..PaneEnvironment::default()
        },
    ); // 0 is the pane index

    let sixel_image_bytes = "\u{1b}PI AM CORRUPTED BWAHAHAq
        #0;2;0;0;0#1;2;100;100;0#2;2;0;100;0
        #1~~@@vv@@~~@@~~$
        #2??}}GG}}??}}??-
        #1!14@
        \u{1b}\\";

    terminal_pane.handle_pty_bytes(Vec::from(sixel_image_bytes.as_bytes()));
    let mut text_to_fill_pane = String::new();
    for i in 0..5 {
        writeln!(&mut text_to_fill_pane, "\rline {}", i + 1).unwrap();
    }
    terminal_pane.handle_pty_bytes(text_to_fill_pane.into_bytes());
    assert_snapshot!(format!("{:?}", terminal_pane.grid));
}

#[test]
pub fn pane_with_frame_position_is_on_frame() {
    let mut fake_win_size = PaneGeom {
        x: 10,
        y: 10,
        ..PaneGeom::default()
    };
    fake_win_size.cols.set_inner(121);
    fake_win_size.rows.set_inner(20);

    let pid = 1;
    let style = Style::default();
    let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
    let terminal_emulator_colors = Rc::new(RefCell::new(Palette::default()));
    let terminal_emulator_color_codes = Rc::new(RefCell::new(HashMap::new()));
    let character_cell_size = Rc::new(RefCell::new(Some(SizeInPixels {
        width: 8,
        height: 21,
    })));
    let debug = false;
    let arrow_fonts = true;
    let styled_underlines = true;
    let osc8_hyperlinks = true;
    let explicitly_disable_kitty_keyboard_protocol = false;
    let mut terminal_pane = TerminalPane::new(
        crate::TerminalId::new(pid),
        fake_win_size,
        style,
        0,
        String::new(),
        None,
        None,
        None,
        &PaneEnvironment {
            character_cell_size,
            sixel_image_store,
            terminal_emulator_colors,
            terminal_emulator_color_codes,
            debug,
            arrow_fonts,
            styled_underlines,
            osc8_hyperlinks,
            explicitly_disable_kitty_keyboard_protocol,
            ..PaneEnvironment::default()
        },
    ); // 0 is the pane index

    terminal_pane.set_content_offset(Offset::frame(1));

    // row above pane: no border
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 9)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 10)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 11)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 70)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 129)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 130)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 131)));

    // first row:  border for 10 <= col <= 130
    assert!(!terminal_pane.position_is_on_frame(&Position::new(10, 9)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(10, 10)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(10, 11)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(10, 70)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(10, 129)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(10, 130)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(10, 131)));

    // second row: border only at col=10,130
    assert!(!terminal_pane.position_is_on_frame(&Position::new(11, 9)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(11, 10)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(11, 11)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(11, 70)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(11, 130)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(11, 131)));

    // row in the middle: border only at col=10,130
    assert!(!terminal_pane.position_is_on_frame(&Position::new(15, 9)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(15, 10)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(15, 11)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(15, 70)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(15, 130)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(15, 131)));

    // last row: border for 10 <= col <= 130
    assert!(!terminal_pane.position_is_on_frame(&Position::new(29, 9)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(29, 10)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(29, 11)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(29, 70)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(29, 130)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(29, 131)));

    // row below pane: no border
    assert!(!terminal_pane.position_is_on_frame(&Position::new(30, 10)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(30, 11)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(30, 70)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(30, 130)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(30, 131)));
}

#[test]
pub fn pane_with_bottom_and_right_borders_position_is_on_frame() {
    let mut fake_win_size = PaneGeom {
        x: 10,
        y: 10,
        ..PaneGeom::default()
    };
    fake_win_size.cols.set_inner(121);
    fake_win_size.rows.set_inner(20);

    let pid = 1;
    let style = Style::default();
    let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
    let terminal_emulator_colors = Rc::new(RefCell::new(Palette::default()));
    let terminal_emulator_color_codes = Rc::new(RefCell::new(HashMap::new()));
    let character_cell_size = Rc::new(RefCell::new(Some(SizeInPixels {
        width: 8,
        height: 21,
    })));
    let debug = false;
    let arrow_fonts = true;
    let styled_underlines = true;
    let osc8_hyperlinks = true;
    let explicitly_disable_kitty_keyboard_protocol = false;
    let mut terminal_pane = TerminalPane::new(
        crate::TerminalId::new(pid),
        fake_win_size,
        style,
        0,
        String::new(),
        None,
        None,
        None,
        &PaneEnvironment {
            character_cell_size,
            sixel_image_store,
            terminal_emulator_colors,
            terminal_emulator_color_codes,
            debug,
            arrow_fonts,
            styled_underlines,
            osc8_hyperlinks,
            explicitly_disable_kitty_keyboard_protocol,
            ..PaneEnvironment::default()
        },
    ); // 0 is the pane index

    terminal_pane.set_content_offset(Offset::shift(1, 1));

    // row above pane: no border
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 9)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 10)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 11)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 70)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 129)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 130)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 131)));

    // first row: border only at col=130
    assert!(!terminal_pane.position_is_on_frame(&Position::new(10, 9)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(10, 10)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(10, 11)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(10, 70)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(10, 129)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(10, 130)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(10, 131)));

    // second row: border only at col=130
    assert!(!terminal_pane.position_is_on_frame(&Position::new(11, 9)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(11, 10)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(11, 11)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(11, 70)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(11, 130)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(11, 131)));

    // row in the middle: border only at col=130
    assert!(!terminal_pane.position_is_on_frame(&Position::new(15, 9)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(15, 10)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(15, 11)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(15, 70)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(15, 130)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(15, 131)));

    // last row: border for 10 <= col <= 130
    assert!(!terminal_pane.position_is_on_frame(&Position::new(29, 9)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(29, 10)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(29, 11)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(29, 70)));
    assert!(terminal_pane.position_is_on_frame(&Position::new(29, 130)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(29, 131)));

    // row below pane: no border
    assert!(!terminal_pane.position_is_on_frame(&Position::new(30, 10)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(30, 11)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(30, 70)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(30, 130)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(30, 131)));
}

fn make_terminal_pane_for_bell() -> TerminalPane {
    let mut fake_win_size = PaneGeom::default();
    fake_win_size.cols.set_inner(121);
    fake_win_size.rows.set_inner(20);
    let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
    let terminal_emulator_colors = Rc::new(RefCell::new(Palette::default()));
    let terminal_emulator_color_codes = Rc::new(RefCell::new(HashMap::new()));
    TerminalPane::new(
        crate::TerminalId::new(1),
        fake_win_size,
        Style::default(),
        0,
        String::new(),
        None,
        None,
        None,
        &PaneEnvironment {
            sixel_image_store,
            terminal_emulator_colors,
            terminal_emulator_color_codes,
            arrow_fonts: true,
            styled_underlines: true,
            osc8_hyperlinks: true,
            ..PaneEnvironment::default()
        },
    )
}

#[test]
fn migration_preserves_parser_continuations_at_every_byte_boundary() {
    // CSI subparameters/ignore states, OSC terminators, DCS payloads, UTF-8,
    // intercepted ESC prefixes, cancellation, and synchronized output.
    let samples: &[&[u8]] = &[
        b"hello\x1b[38:2::10:20:30mred\x1b[?2004hafter",
        b"hello\x1b]2;a title\x1b\\after",
        b"hello\x1b]2;a title\x07after",
        b"hello\x1bP+q544e\x1b\\after",
        b"hello\x1bP1;2:3zignored\x1b\\after",
        b"hello\x1b[?2026hframe\x1b[?2026lafter",
        b"hello\x1b[1:2;3\x18after",
        b"hello\x1b_Xignored\x1b\\after",
        "hello é中😀after".as_bytes(),
    ];
    for sample in samples {
        for split in 0..sample.len() {
            let mut source = make_terminal_pane_for_bell();
            source.handle_pty_bytes(sample[..split].to_vec());
            // Tab normally drains these after each PTY chunk.
            source.drain_messages_to_pty();
            let snapshot = source.migration_state().unwrap();
            let mut target = make_terminal_pane_for_bell();
            target.restore_migration_state(snapshot.clone()).unwrap();
            let mut rollback = make_terminal_pane_for_bell();
            rollback.restore_migration_state(snapshot).unwrap();
            for pane in [&mut source, &mut target, &mut rollback] {
                pane.handle_pty_bytes(sample[split..].to_vec());
            }
            let output = source.dump_screen_with_ansi(true, None);
            assert_eq!(
                target.dump_screen_with_ansi(true, None),
                output,
                "destination split {split}: {sample:?}"
            );
            assert_eq!(
                rollback.dump_screen_with_ansi(true, None),
                output,
                "rollback split {split}: {sample:?}"
            );
            let replies = source.drain_messages_to_pty();
            assert_eq!(target.drain_messages_to_pty(), replies);
            assert_eq!(rollback.drain_messages_to_pty(), replies);
            assert_eq!(
                target.grid.migration_state().unwrap(),
                source.grid.migration_state().unwrap()
            );
        }
    }
}

/// A replacement server places each adopted pane from the migrated layout at its own screen
/// size before restoring the pane's state. Restoring the source's rectangle over that placement
/// left the tab's panes not tiling the display, and the solver then refused every resize.
#[test]
fn migration_redraws_a_first_run_banner_at_the_destination_size() {
    let command = RunCommand {
        command: "/usr/bin/true".into(),
        ..Default::default()
    };
    let mut source = make_terminal_pane_for_bell();
    source.hold(None, true, command.clone());
    let mut placed = source.position_and_size();
    placed.cols.set_inner(80);
    placed.rows.set_inner(32);

    let mut fresh = make_terminal_pane_for_bell();
    fresh.set_geom(placed);
    fresh.hold(None, true, command);
    let mut restored = make_terminal_pane_for_bell();
    restored.set_geom(placed);
    restored
        .restore_migration_state(source.migration_state().unwrap())
        .unwrap();

    // A centered banner has different padding after a resize. Wrapping its old
    // text keeps the old padding even if the grid itself has the right size.
    let expected = fresh.dump_screen(true, None);
    assert!(!expected.trim().is_empty());
    assert_ne!(source.dump_screen(true, None), expected);
    assert_eq!(restored.dump_screen(true, None), expected);
}

#[test]
fn migration_keeps_destination_geometry_and_reflows_into_it() {
    let mut source = make_terminal_pane_for_bell();
    source.set_content_offset(Offset::frame(1));
    source.handle_pty_bytes(b"first line\r\nsecond line".to_vec());
    source.drain_messages_to_pty();
    let snapshot = source.migration_state().unwrap();

    let mut target = make_terminal_pane_for_bell();
    let mut placed = PaneGeom {
        x: 7,
        y: 2,
        ..Default::default()
    };
    placed.cols.set_inner(60);
    placed.rows.set_inner(12);
    target.set_geom(placed);
    target.set_borderless(true);
    let offset = target.get_content_offset();

    target.restore_migration_state(snapshot).unwrap();

    assert_eq!(target.position_and_size(), placed);
    assert_eq!(target.get_content_offset(), offset);
    assert!(target.borderless());
    assert_eq!(
        (target.grid.width(), target.grid.height()),
        (target.get_content_columns(), target.get_content_rows()),
        "restored grid must be reflowed into the destination's content rectangle"
    );
    let screen = target.dump_screen(true, None);
    assert!(
        screen.contains("first line") && screen.contains("second line"),
        "{screen}"
    );
}

#[test]
fn pane_metadata_survives_migration_and_starts_empty_on_reuse() {
    let mut source = make_terminal_pane_for_bell();
    source
        .metadata_mut()
        .insert("yinz.issue".into(), serde_json::json!({"id": 17}));
    let mut target = make_terminal_pane_for_bell();
    target
        .restore_migration_state(source.migration_state().unwrap())
        .unwrap();
    assert_eq!(target.metadata(), source.metadata());
    let fresh = make_terminal_pane_for_bell();
    assert_eq!(fresh.pid(), source.pid());
    assert!(fresh.metadata().is_empty());
}

#[test]
fn migration_resumes_a_legacy_osc_and_preserves_discard_after_overflow() {
    let mut source = make_terminal_pane_for_bell();
    source.handle_pty_bytes(b"\x1b]52;c;".to_vec());
    let mut snapshot = source.migration_state().unwrap();
    snapshot["parser"]
        .as_object_mut()
        .unwrap()
        .remove("osc_limit");
    let mut target = make_terminal_pane_for_bell();
    target.restore_migration_state(snapshot).unwrap();
    target.handle_pty_bytes(b"YQ==\x07".to_vec());
    assert_eq!(target.drain_clipboard_updates(), ["a"]);

    source.handle_pty_bytes(vec![b'A'; 16 * 1024 * 1024]);
    let snapshot = source.migration_state().unwrap();
    assert_eq!(snapshot["parser"]["osc_raw"], serde_json::json!([]));
    target.restore_migration_state(snapshot).unwrap();
    target.handle_pty_bytes(b"\x1b[0m".to_vec());
    assert!(target.terminal_state().is_err());
    target.handle_pty_bytes(b"52;c;Yg==\x1b\\ok\x1b]52;c;Yw==\x07".to_vec());
    assert_eq!(target.drain_clipboard_updates(), ["c"]);
    target.terminal_state().unwrap();
    assert!(target.dump_screen(true, None).contains("ok"));
}

#[test]
fn osc_overflow_owns_intercepted_terminators_before_and_after_migration() {
    let kitty = b"\x1b_Ga=d,d=A,q=2\x1b\\";
    let theme = theme_marker("job", JobMarker::Start);
    for tail in [
        b"\x1b_G\x07".as_slice(),
        kitty,
        b"\x1b]777;yinz-agent-theme;YQ==\x1b\\",
        &theme,
    ] {
        let mut live = make_pane_for_ingest();
        let first = live.web_terminal_frame(None).unwrap();
        live.handle_pty_bytes(b"before\x1b]52;c;".to_vec());
        let mut cursor = live.web_terminal_frame(Some(&first.cursor)).unwrap().cursor;
        for _ in 0..255 {
            live.handle_pty_bytes(vec![b'A'; 65536]);
            cursor = live.web_terminal_frame(Some(&cursor)).unwrap().cursor;
        }
        live.handle_pty_bytes(vec![b'A'; 65536]);
        assert!(live.web_terminal_frame(Some(&cursor)).is_none());
        let mut restored = make_pane_for_ingest();
        restored
            .restore_migration_state(live.migration_state().unwrap())
            .unwrap();

        let suffix = [b"DONE\x1b]52;c;bmV3\x07".as_slice(), kitty, &theme].concat();
        let ahead = live.full_dump(&[[tail, &suffix].concat()], false);
        live.handle_pty_bytes([tail, &suffix].concat());
        assert!(live.web_terminal_frame(Some(&cursor)).unwrap().snapshot);
        for &byte in tail {
            restored.handle_pty_bytes(vec![byte]);
        }
        restored.terminal_state().unwrap();
        assert!(restored.drain_clipboard_updates().is_empty());
        assert!(restored.drain_agent_theme_updates().is_empty());
        assert_eq!(restored.grid.kitty_commands_handled(), 0);
        restored.handle_pty_bytes(suffix);

        for pane in [&mut live, &mut restored] {
            assert_eq!(pane.dump_screen(true, None).trim(), "beforeDONE");
            assert_eq!(pane.full_dump(&[], false), ahead);
            assert_eq!(pane.drain_clipboard_updates(), ["new"]);
            assert_eq!(pane.grid.kitty_commands_handled(), 1);
            assert_eq!(pane.drain_agent_theme_updates().len(), 1);
            pane.handle_pty_bytes(b"\x1b]52;c;b2s=\x1b\\".to_vec());
            assert_eq!(pane.drain_clipboard_updates(), ["ok"]);
            pane.terminal_state().unwrap();
        }
    }
}

#[test]
fn osc_overflow_restore_releases_an_already_captured_kitty_prefix() {
    let mut source = make_pane_for_ingest();
    source.handle_pty_bytes(b"\x1b]52;c;".to_vec());
    source.handle_pty_bytes(vec![b'A'; 16 * 1024 * 1024]);
    // Older panes started capturing graphics even inside an oversized OSC.
    for (bytes, end) in [(b"\x1b_G".as_slice(), b'\x07'), (b"a=d,d=A,q=2\x1b", b'\\')] {
        for &byte in bytes {
            source.kitty_interceptor.advance(byte);
        }
        let mut target = make_pane_for_ingest();
        target
            .restore_migration_state(source.migration_state().unwrap())
            .unwrap();
        target.handle_pty_bytes(vec![end, b'x']);
        assert_eq!(target.dump_screen(true, None).trim(), "x");
        assert_eq!(target.grid.kitty_commands_handled(), 0);
        target.terminal_state().unwrap();
    }
}

#[test]
fn migration_rejects_invalid_parser_indices_before_mutating_the_grid() {
    let mut source = make_terminal_pane_for_bell();
    source.handle_pty_bytes(b"source\x1b[31".to_vec());
    let mut snapshot = source.migration_state().unwrap();
    snapshot["parser"]["intermediate_idx"] = serde_json::json!(100);
    let mut target = make_terminal_pane_for_bell();
    target.handle_pty_bytes(b"original target".to_vec());
    let before = target.dump_screen(true, None);
    assert!(target
        .restore_migration_state(snapshot)
        .unwrap_err()
        .contains("invalid terminal parser"));
    assert_eq!(target.dump_screen(true, None), before);
}

#[test]
fn migration_retains_held_terminal_exit_status_and_command() {
    let mut source = make_terminal_pane_for_bell();
    let command = RunCommand {
        command: "/usr/bin/true".into(),
        args: vec!["saved-argument".into()],
        cwd: Some("/tmp".into()),
        originating_plugin: Some(yinz_types::data::OriginatingPlugin::new(
            yinz_types::internal_ids::PluginId::new(2),
            ClientId::new(1),
            Default::default(),
        )),
        ..Default::default()
    };
    // Holding the process must record its command even if the pane opened as a shell.
    assert!(source.invoked_with().is_none());
    source.hold(Some(23), false, command.clone());
    let mut target = make_terminal_pane_for_bell();
    target
        .restore_migration_state(source.migration_state().unwrap())
        .unwrap();
    assert!(target.is_held() && target.exited());
    assert_eq!(target.exit_status(), Some(23));
    assert_eq!(
        target.dump_screen(true, None),
        source.dump_screen(true, None)
    );
    let mut restored_command = command.clone();
    restored_command.originating_plugin = None;
    assert_eq!(
        target.invoked_with(),
        &Some(super::Run::Command(restored_command.clone()))
    );
    assert_eq!(
        target.respawn(None, false),
        None,
        "input stays blocked until migration commit"
    );
    target.set_warp_pending(false);
    assert_eq!(target.respawn(None, false), Some(restored_command));
    assert_eq!(source.invoked_with(), &Some(super::Run::Command(command)));
}

#[test]
pub fn bell_notification_state_set_and_cleared() {
    let mut terminal_pane = make_terminal_pane_for_bell();

    assert!(
        !terminal_pane.get_bell_notification(),
        "Initially no bell notification"
    );

    terminal_pane.set_bell_notification(true);
    assert!(
        terminal_pane.get_bell_notification(),
        "Bell notification should be set"
    );

    terminal_pane.set_bell_notification(false);
    assert!(
        !terminal_pane.get_bell_notification(),
        "Bell notification should be cleared"
    );
}

#[test]
fn removing_a_client_only_clears_its_own_frame_override() {
    let client = ClientId::new(1);
    let other = ClientId::new(2);
    let mut pane = make_terminal_pane_for_bell();
    for owner in [None, Some(other), Some(client)] {
        pane.add_highlight_pane_frame_color_override(Some("highlight".into()), owner);
        assert_eq!(
            pane.frame_color_override(client),
            (owner != Some(other)).then_some((pane.style.colors.frame_highlight.emphasis_0, 1.0))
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
    }
}

#[test]
fn automatic_program_titles_follow_manual_then_osc_precedence() {
    let mut pane = make_terminal_pane_for_bell();
    let raw_title = pane.current_title();
    pane.set_title_prefix(Some("yinz:topic".to_owned()));
    assert!(pane.can_lend_title());
    pane.set_running_program(Some("/bin/-zsh".to_owned()));
    assert_eq!(pane.display_title(), "yinz:topic: zsh");
    assert_eq!(pane.current_title(), raw_title);
    assert!(!pane.has_explicit_title());
    pane.set_should_render(false);
    pane.set_running_program(Some("/usr/bin/vim".to_owned()));
    assert!(pane.should_render());
    assert_eq!(pane.display_title(), "yinz:topic: vim");
    pane.set_should_render(false);
    pane.set_running_program(Some("/usr/bin/vim".to_owned()));
    assert!(!pane.should_render());
    pane.handle_pty_bytes(b"\x1b]2;editing main.rs\x07".to_vec());
    assert_eq!(pane.display_title(), "yinz:topic: editing main.rs");
    pane.rename(b"manual".to_vec());
    pane.set_running_program(Some("-zsh".to_owned()));
    assert_eq!(pane.display_title(), "yinz:topic: manual");
    pane.rename(vec![]);
    assert_eq!(pane.display_title(), "yinz:topic: editing main.rs");
    // The parser cannot clear an OSC title, so continue from a pane in the same state with
    // none: the prefix and program above, and no manual name.
    let mut pane = make_terminal_pane_for_bell();
    pane.set_title_prefix(Some("yinz:topic".to_owned()));
    pane.set_running_program(Some("-zsh".to_owned()));
    pane.set_remote_host(Some("build-box".to_owned()));
    assert_eq!(pane.display_title(), "build-box yinz:topic: zsh");
    for unknown in [None, Some("".to_owned()), Some("/".to_owned())] {
        pane.set_running_program(unknown);
        assert_eq!(pane.display_title(), "build-box yinz:topic");
    }
    pane.set_title_prefix(None);
    pane.set_remote_host(None);
    assert!(!pane.can_lend_title());
    pane.set_running_program(Some("/opt/my editor".to_owned()));
    assert_eq!(pane.display_title(), "my editor");
    assert!(pane.can_lend_title());
}

#[test]
pub fn display_title_is_unaffected_for_a_non_remote_pane() {
    let terminal_pane = make_terminal_pane_for_bell();
    assert_eq!(terminal_pane.display_title(), terminal_pane.current_title());
}

#[test]
pub fn display_title_is_bare_hostname_when_no_explicit_title_is_set() {
    let mut terminal_pane = make_terminal_pane_for_bell();
    terminal_pane.set_remote_host(Some("myhost".to_owned()));
    assert_eq!(terminal_pane.display_title(), "myhost");
}

#[test]
pub fn changing_the_remote_host_marks_the_pane_for_render() {
    let mut terminal_pane = make_terminal_pane_for_bell();
    terminal_pane.set_should_render(false);

    terminal_pane.set_remote_host(Some("myhost".to_owned()));
    assert!(terminal_pane.should_render());

    terminal_pane.set_should_render(false);
    terminal_pane.set_remote_host(Some("myhost".to_owned()));
    assert!(
        !terminal_pane.should_render(),
        "an unchanged host is not news"
    );
}

#[test]
pub fn display_title_prefixes_an_osc_title_with_the_hostname() {
    let mut terminal_pane = make_terminal_pane_for_bell();
    terminal_pane.set_remote_host(Some("myhost".to_owned()));
    terminal_pane.handle_pty_bytes(b"\x1b]2;my-shell\x07".to_vec());
    assert_eq!(terminal_pane.display_title(), "myhost: my-shell");
}

#[test]
pub fn display_title_prefixes_a_custom_rename_pane_name_with_the_hostname() {
    let mut terminal_pane = make_terminal_pane_for_bell();
    terminal_pane.set_remote_host(Some("myhost".to_owned()));
    terminal_pane.rename(b"custom-name".to_vec());
    assert_eq!(terminal_pane.display_title(), "myhost: custom-name");
}

/// The whole point of the prefix: it is not the pane's name, so it outlives every
/// writer of the name — the user's rename, the pane's own OSC title, and the idle
/// summary agent-service writes there.
#[test]
pub fn a_title_prefix_survives_every_kind_of_title() {
    let mut terminal_pane = make_terminal_pane_for_bell();
    terminal_pane.set_title_prefix(Some("yinz:topic".to_owned()));
    assert_eq!(terminal_pane.display_title(), "yinz:topic");
    terminal_pane.handle_pty_bytes(b"\x1b]2;running the tests\x07".to_vec());
    assert_eq!(
        terminal_pane.display_title(),
        "yinz:topic: running the tests"
    );
    terminal_pane.rename(b"custom-name".to_vec());
    assert_eq!(terminal_pane.display_title(), "yinz:topic: custom-name");
}

/// And the prefix does not become a name either: `current_title` is what the pane
/// manifest carries, and agent detection reads that title. A prefix that leaked
/// into it would let the daemon re-detect its own decoration.
#[test]
pub fn a_title_prefix_stays_out_of_the_raw_title() {
    let mut terminal_pane = make_terminal_pane_for_bell();
    let before = terminal_pane.current_title();
    terminal_pane.set_title_prefix(Some("yinz:topic".to_owned()));
    assert_eq!(terminal_pane.current_title(), before);
    assert_eq!(terminal_pane.custom_title(), None);
    assert!(!terminal_pane.has_explicit_title());
}

#[test]
pub fn a_title_prefix_can_be_dropped() {
    let mut terminal_pane = make_terminal_pane_for_bell();
    terminal_pane.handle_pty_bytes(b"\x1b]2;running the tests\x07".to_vec());
    terminal_pane.set_title_prefix(Some("yinz:topic".to_owned()));
    terminal_pane.set_title_prefix(None);
    assert_eq!(terminal_pane.display_title(), "running the tests");
}

/// Both decorations at once, in the order they answer "where is this pane": the
/// machine, then the checkout on it.
#[test]
pub fn a_title_prefix_follows_the_hostname() {
    let mut terminal_pane = make_terminal_pane_for_bell();
    terminal_pane.set_remote_host(Some("myhost".to_owned()));
    terminal_pane.set_title_prefix(Some("yinz:topic".to_owned()));
    assert_eq!(terminal_pane.display_title(), "myhost yinz:topic");
    terminal_pane.handle_pty_bytes(b"\x1b]2;running the tests\x07".to_vec());
    assert_eq!(
        terminal_pane.display_title(),
        "myhost yinz:topic: running the tests"
    );
}

/// The frame is the one place the pane's id is written, so it leads whatever the
/// title turns out to be — placeholder, OSC title, or an address and a title.
#[test]
pub fn a_framed_title_leads_with_the_pane_id() {
    let mut terminal_pane = make_terminal_pane_for_bell();
    assert_eq!(terminal_pane.framed_title(), "[1] Pane #0");
    terminal_pane.set_title_prefix(Some("yinz:topic".to_owned()));
    assert_eq!(terminal_pane.framed_title(), "[1] yinz:topic");
    terminal_pane.handle_pty_bytes(b"\x1b]2;my-shell\x07".to_vec());
    assert_eq!(terminal_pane.framed_title(), "[1] yinz:topic: my-shell");
}

/// `display_title` is also a tab's name when the tab holds one pane, so the id
/// stays out of it.
#[test]
pub fn a_pane_id_stays_out_of_the_display_title() {
    let mut terminal_pane = make_terminal_pane_for_bell();
    terminal_pane.set_title_prefix(Some("yinz:topic".to_owned()));
    assert_eq!(terminal_pane.display_title(), "yinz:topic");
}

#[test]
pub fn has_bell_reflects_grid_ring_bell() {
    let mut terminal_pane = make_terminal_pane_for_bell();

    assert!(
        !terminal_pane.has_bell(),
        "Initially has_bell should be false"
    );

    terminal_pane.handle_pty_bytes(vec![7u8]);
    assert!(
        terminal_pane.has_bell(),
        "has_bell should be true after pty bell byte"
    );

    terminal_pane.consume_bell();
    assert!(
        !terminal_pane.has_bell(),
        "has_bell should be false after consume_bell"
    );
}

#[test]
pub fn osc7_payload_survives_the_decoded_cwd_update() {
    let mut terminal_pane = make_terminal_pane_for_bell();
    assert_eq!(terminal_pane.osc7_payload(), None);

    terminal_pane.handle_pty_bytes(b"\x1b]7;file://localhost/path%20with%20spaces\x1b\\".to_vec());

    assert_eq!(
        terminal_pane.drain_osc7_cwd(),
        Some(PathBuf::from("/path with spaces")),
    );
    assert_eq!(terminal_pane.drain_osc7_cwd(), None);
    assert_eq!(
        terminal_pane.osc7_payload(),
        Some("file://localhost/path%20with%20spaces"),
    );
}

#[test]
pub fn osc7_payload_updates_and_preserves_semicolons_with_either_terminator() {
    let mut terminal_pane = make_terminal_pane_for_bell();
    terminal_pane.handle_pty_bytes(b"\x1b]7;file://localhost/first\x1b\\".to_vec());
    assert_eq!(terminal_pane.osc7_payload(), Some("file://localhost/first"));

    terminal_pane.handle_pty_bytes(b"\x1b]7;file://localhost/a;b;c\x07".to_vec());
    assert_eq!(terminal_pane.osc7_payload(), Some("file://localhost/a;b;c"));
}

#[test]
pub fn osc7_payload_rejects_empty_non_utf8_and_control_character_payloads() {
    use vte::Perform;

    let mut terminal_pane = make_terminal_pane_for_bell();
    terminal_pane.handle_pty_bytes(b"\x1b]7;file://localhost/tmp\x1b\\".to_vec());

    // Dispatch directly because VTE strips some controls before OSC dispatch.
    let rejected: &[&[u8]] = &[
        b"",
        b"file://host/path\x01bad",
        b"file://host/path\x7fbad",
        "file://host/path\u{9c}bad".as_bytes(),
        b"file://host/\xff\xfe",
    ];
    for payload in rejected {
        terminal_pane.grid.osc_dispatch(&[b"7", payload], false);
        assert_eq!(
            terminal_pane.osc7_payload(),
            Some("file://localhost/tmp"),
            "rejected payload {payload:?} must retain the previous URI",
        );
    }
    terminal_pane
        .grid
        .osc_dispatch(&[b"7", b"file://host/valid", b"\xff"], false);
    assert_eq!(terminal_pane.osc7_payload(), Some("file://localhost/tmp"));
}

#[test]
pub fn osc7_payload_is_cleared_by_terminal_resets() {
    let mut terminal_pane = make_terminal_pane_for_bell();
    let report = b"\x1b]7;file://localhost/tmp\x1b\\";

    terminal_pane.handle_pty_bytes(report.to_vec());
    terminal_pane.handle_pty_bytes(b"\x1bc".to_vec());
    assert_eq!(terminal_pane.osc7_payload(), None);

    terminal_pane.handle_pty_bytes(report.to_vec());
    terminal_pane
        .grid
        .reset_terminal_state_preserving_scrollback();
    assert_eq!(terminal_pane.osc7_payload(), None);
}

#[test]
pub fn frameless_pane_position_is_on_frame() {
    let mut fake_win_size = PaneGeom {
        x: 10,
        y: 10,
        ..PaneGeom::default()
    };
    fake_win_size.cols.set_inner(121);
    fake_win_size.rows.set_inner(20);

    let pid = 1;
    let style = Style::default();
    let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
    let terminal_emulator_colors = Rc::new(RefCell::new(Palette::default()));
    let terminal_emulator_color_codes = Rc::new(RefCell::new(HashMap::new()));
    let character_cell_size = Rc::new(RefCell::new(Some(SizeInPixels {
        width: 8,
        height: 21,
    })));
    let debug = false;
    let arrow_fonts = true;
    let styled_underlines = true;
    let osc8_hyperlinks = true;
    let explicitly_disable_kitty_keyboard_protocol = false;
    let mut terminal_pane = TerminalPane::new(
        crate::TerminalId::new(pid),
        fake_win_size,
        style,
        0,
        String::new(),
        None,
        None,
        None,
        &PaneEnvironment {
            character_cell_size,
            sixel_image_store,
            terminal_emulator_colors,
            terminal_emulator_color_codes,
            debug,
            arrow_fonts,
            styled_underlines,
            osc8_hyperlinks,
            explicitly_disable_kitty_keyboard_protocol,
            ..PaneEnvironment::default()
        },
    ); // 0 is the pane index

    terminal_pane.set_content_offset(Offset::default());

    // row above pane: no border
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 9)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 10)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 11)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 70)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 129)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 130)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(9, 131)));

    // first row: no border
    assert!(!terminal_pane.position_is_on_frame(&Position::new(10, 9)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(10, 10)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(10, 11)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(10, 70)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(10, 129)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(10, 130)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(10, 131)));

    // second row: no border
    assert!(!terminal_pane.position_is_on_frame(&Position::new(11, 9)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(11, 10)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(11, 11)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(11, 70)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(11, 130)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(11, 131)));

    // random row in the middle: no border
    assert!(!terminal_pane.position_is_on_frame(&Position::new(15, 9)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(15, 10)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(15, 11)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(15, 70)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(15, 130)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(15, 131)));

    // last row: no border
    assert!(!terminal_pane.position_is_on_frame(&Position::new(29, 9)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(29, 10)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(29, 11)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(29, 70)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(29, 130)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(29, 131)));

    // row below pane: no border
    assert!(!terminal_pane.position_is_on_frame(&Position::new(30, 10)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(30, 11)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(30, 70)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(30, 130)));
    assert!(!terminal_pane.position_is_on_frame(&Position::new(30, 131)));
}

fn geom_at(x: usize, y: usize, cols: usize, rows: usize) -> PaneGeom {
    let mut geom = PaneGeom {
        x,
        y,
        ..Default::default()
    };
    geom.cols.set_inner(cols);
    geom.rows.set_inner(rows);
    geom
}

/// (x, y, cols, rows) of the pane, then of its content.
fn pane_and_content_geometry(pane: &TerminalPane) -> [usize; 8] {
    [
        pane.x(),
        pane.y(),
        pane.cols(),
        pane.rows(),
        pane.get_content_x(),
        pane.get_content_y(),
        pane.get_content_columns(),
        pane.get_content_rows(),
    ]
}

#[test]
pub fn pane_geometry_follows_override_until_reset() {
    let mut terminal_pane = make_terminal_pane_for_bell();
    terminal_pane.set_geom(geom_at(2, 3, 40, 10));
    terminal_pane.set_content_offset(Offset::frame(1));
    assert_eq!(
        pane_and_content_geometry(&terminal_pane),
        [2, 3, 40, 10, 3, 4, 38, 8],
        "the frame takes one cell off each side"
    );

    terminal_pane.set_subtitle(Some("subtitle".into()));
    assert_eq!(
        pane_and_content_geometry(&terminal_pane),
        [2, 3, 40, 10, 3, 5, 38, 7],
        "the subtitle takes a row off the top of the content"
    );

    terminal_pane.set_geom_override(geom_at(5, 6, 30, 12));
    assert_eq!(terminal_pane.current_geom(), geom_at(5, 6, 30, 12));
    assert!(terminal_pane.contains(&Position::new(6, 5)));
    assert!(!terminal_pane.contains(&Position::new(3, 2)));
    assert_eq!(
        pane_and_content_geometry(&terminal_pane),
        [5, 6, 30, 12, 6, 8, 28, 9],
        "every getter follows the override"
    );
    assert_eq!(
        (terminal_pane.grid.width(), terminal_pane.grid.height()),
        (28, 9),
        "the grid is resized to the override's content area"
    );

    terminal_pane.reset_size_and_position_override();
    assert_eq!(terminal_pane.current_geom(), geom_at(2, 3, 40, 10));
    assert!(terminal_pane.contains(&Position::new(3, 2)));
    assert_eq!(
        pane_and_content_geometry(&terminal_pane),
        [2, 3, 40, 10, 3, 5, 38, 7],
        "every getter is back on the pane's own geometry"
    );
    assert_eq!(
        (terminal_pane.grid.width(), terminal_pane.grid.height()),
        (38, 7)
    );
}

#[test]
fn pane_overlap_counts_shared_layout_spans() {
    let mut first = make_terminal_pane_for_bell();
    first.set_geom(geom_at(10, 20, 10, 10));
    let mut second = make_terminal_pane_for_bell();
    for (geom, rows, columns) in [
        (geom_at(30, 40, 5, 5), 0, 0),
        (geom_at(20, 30, 5, 5), 0, 0),
        (geom_at(12, 23, 4, 3), 3, 4),
        (geom_at(5, 15, 30, 30), 10, 10),
        (geom_at(18, 29, 4, 3), 1, 2),
        (geom_at(15, 25, 0, 0), 0, 0),
        (geom_at(10, 20, 0, 0), 0, 0),
        (geom_at(20, 30, 0, 0), 0, 0),
        (geom_at(10, 20, 10, 10), 10, 10),
    ] {
        second.set_geom(geom);
        for (pane, other) in [(&first, &second), (&second, &first)] {
            assert_eq!(
                pane.get_horizontal_overlap_with(other.current_geom()),
                rows,
                "{geom:?}"
            );
            assert_eq!(
                pane.get_vertical_overlap_with(other.current_geom()),
                columns,
                "{geom:?}"
            );
            assert_eq!(
                pane.horizontally_overlaps_with(other.current_geom()),
                rows > 0,
                "{geom:?}"
            );
            assert_eq!(
                pane.vertically_overlaps_with(other.current_geom()),
                columns > 0,
                "{geom:?}"
            );
        }
    }
}

#[test]
fn pane_width_cap_keeps_layout_but_limits_mouse_edges() {
    use crate::pane::PaneEdge;

    let mut pane = make_terminal_pane_for_bell();
    let requested = geom_at(0, 0, 121, 20);
    pane.set_geom(requested);
    pane.set_content_offset(Offset::frame(1));
    pane.set_max_content_width(80);

    assert_eq!(pane.current_geom(), requested);
    assert_eq!(
        (pane.x(), pane.cols(), pane.right_boundary_x_coords()),
        (0, 121, 121)
    );
    assert_eq!(pane.render_geom(), geom_at(19, 0, 82, 20));
    assert_eq!((pane.get_content_x(), pane.get_content_columns()), (20, 80));
    assert_eq!((pane.grid.width(), pane.grid.height()), (80, 18));
    for column in [0, 18, 101, 120] {
        let position = Position::new(2, column);
        assert!(!pane.contains(&position));
        assert!(!pane.position_is_on_frame(&position));
        assert_eq!(pane.get_edge_at_position(&position), None);
    }
    for (position, edge) in [
        (Position::new(0, 19), PaneEdge::TopLeft),
        (Position::new(0, 100), PaneEdge::TopRight),
        (Position::new(19, 19), PaneEdge::BottomLeft),
        (Position::new(19, 100), PaneEdge::BottomRight),
    ] {
        assert!(pane.position_is_on_frame(&position));
        assert_eq!(pane.get_edge_at_position(&position), Some(edge));
    }
    for row in [-1, isize::MIN] {
        let mut position = Position::new(0, 19);
        position.change_line(row);
        assert!(!pane.contains(&position));
        assert!(!pane.position_is_on_frame(&position));
        assert_eq!(pane.get_edge_at_position(&position), None);
    }
    pane.set_max_content_width(0);
    assert_eq!(pane.current_geom(), requested);
    assert_eq!(pane.render_geom(), requested);
    assert_eq!(pane.grid.width(), 119);
}

#[test]
fn resize_pty_clamps_dimensions_without_wrapping() {
    use crate::panes::PaneId;
    use crate::plugins::PluginInstruction;
    use crate::thread_bus::ThreadSenders;
    use crate::PtyWriteInstruction;
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    use yinz_runtime::errors::prelude::*;

    let mut pane = make_terminal_pane_for_bell();
    let (tx, rx) = unbounded();
    let mut senders = ThreadSenders::default();
    senders.replace_to_pty_writer(SenderWithContext::new(tx));
    let max = u16::MAX as usize;
    for (cols, rows, cell, expected_cols, expected_rows, expected_pixels) in [
        (121, 20, None, 121, 20, None),
        (121, 20, Some((8, 21)), 121, 20, Some((968, 420))),
        (3, 5, Some((21845, 13107)), 3, 5, Some((u16::MAX, u16::MAX))),
        (4, 6, Some((21845, 13107)), 4, 6, Some((u16::MAX, u16::MAX))),
        (
            121,
            20,
            Some((usize::MAX, usize::MAX)),
            121,
            20,
            Some((u16::MAX, u16::MAX)),
        ),
        (max, max, None, u16::MAX, u16::MAX, None),
        (max + 1, max + 1, None, u16::MAX, u16::MAX, None),
        (0, 0, Some((usize::MAX, usize::MAX)), 0, 0, Some((0, 0))),
    ] {
        // Exercise PTY serialization without allocating a grid at these synthetic sizes.
        pane.geom = geom_at(0, 0, cols, rows);
        let cell = RefCell::new(cell.map(|(width, height)| SizeInPixels { width, height }));
        crate::resize_pty!(pane, senders, cell).unwrap();
        let (instruction, _) = rx.try_recv().unwrap();
        let PtyWriteInstruction::ResizePty(id, cols, rows, width, height) = instruction else {
            panic!("unexpected instruction: {instruction:?}");
        };
        assert_eq!(id, crate::TerminalId::new(1));
        assert_eq!((cols, rows), (expected_cols, expected_rows));
        assert_eq!(width, expected_pixels.map(|(width, _)| width));
        assert_eq!(height, expected_pixels.map(|(_, height)| height));
    }
}

fn create_guest_modal_pane() -> TerminalPane {
    let mut fake_win_size = PaneGeom::default();
    fake_win_size.cols.set_inner(80);
    fake_win_size.rows.set_inner(24);
    let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
    let terminal_emulator_colors = Rc::new(RefCell::new(Palette::default()));
    let terminal_emulator_color_codes = Rc::new(RefCell::new(HashMap::new()));
    TerminalPane::new(
        crate::TerminalId::new(1),
        fake_win_size,
        Style::default(),
        0,
        String::new(),
        None,
        None,
        None,
        &PaneEnvironment {
            sixel_image_store,
            terminal_emulator_colors,
            terminal_emulator_color_codes,
            arrow_fonts: true,
            styled_underlines: true,
            osc8_hyperlinks: true,
            ..PaneEnvironment::default()
        },
    )
}

fn press_key(
    pane: &mut TerminalPane,
    bare_key: yinz_types::keys::BareKey,
    client_id: ClientId,
) -> Option<crate::pane::AdjustedInput> {
    let key = yinz_types::keys::KeyWithModifier::new(bare_key);
    pane.adjust_input_to_terminal(&Some(key), vec![], false, Some(client_id))
}

#[test]
fn legacy_keyboard_input_preserves_layout_resolved_text_and_binding_modifiers() {
    use crate::pane::AdjustedInput;
    use yinz_types::keys::{BareKey, KeyModifier, KeyWithModifier};

    let mut pane = create_guest_modal_pane();
    for character in ['a', 'A', 'é', 'É', 'ß', '中', '+', ' '] {
        for shift in [false, true] {
            let mut key = KeyWithModifier::new(BareKey::Char(character));
            if shift {
                key = key.with_shift_modifier();
            }
            let key = Some(key);
            let raw_bytes = yinz_key_codec::keys::serialize_native_key(key.as_ref().unwrap())
                .unwrap()
                .into_bytes();
            assert!(
                matches!(
                    pane.adjust_input_to_terminal(&key, raw_bytes, true, Some(ClientId::new(1))),
                    Some(AdjustedInput::WriteBytesToTerminal(bytes))
                        if bytes == character.to_string().as_bytes()
                ),
                "{key:?}"
            );
            assert_eq!(
                key.as_ref()
                    .unwrap()
                    .key_modifiers
                    .contains(&KeyModifier::Shift),
                shift,
            );
        }
    }
}

#[test]
fn legacy_keyboard_input_still_converts_sequences_modifiers_and_control_characters() {
    use crate::pane::AdjustedInput;
    use yinz_types::keys::{BareKey, KeyWithModifier};

    let mut pane = create_guest_modal_pane();
    let a = KeyWithModifier::new(BareKey::Char('a'));
    for key in [
        a.clone().with_ctrl_modifier(),
        a.clone().with_alt_modifier(),
        a.clone().with_super_modifier(),
        a.clone().with_shift_modifier().with_ctrl_modifier(),
        a.clone().with_shift_modifier().with_alt_modifier(),
        a.clone().with_shift_modifier().with_super_modifier(),
        a.with_ctrl_modifier().with_alt_modifier(),
        KeyWithModifier::new(BareKey::Char('\n')),
        KeyWithModifier::new(BareKey::Char('\u{7f}')).with_shift_modifier(),
        KeyWithModifier::new(BareKey::Enter),
        KeyWithModifier::new(BareKey::Tab).with_shift_modifier(),
        KeyWithModifier::new(BareKey::Up).with_shift_modifier(),
    ] {
        // Even matching character bytes are not resolved text with Ctrl/Alt/Super held.
        for raw_bytes in [
            yinz_key_codec::keys::serialize_native_key(&key)
                .unwrap()
                .into_bytes(),
            match key.bare_key {
                BareKey::Char(character) => character.to_string().into_bytes(),
                _ => vec![],
            },
        ] {
            let expected = yinz_key_codec::keys::serialize_non_kitty(&key).map(String::into_bytes);
            let adjusted = pane.adjust_input_to_terminal(
                &Some(key.clone()),
                raw_bytes,
                true,
                Some(ClientId::new(1)),
            );
            match (adjusted, expected) {
                (Some(AdjustedInput::WriteBytesToTerminal(actual)), Some(expected)) => {
                    assert_eq!(actual, expected, "{key:?}");
                },
                (None, None) => {},
                other => panic!("unexpected legacy conversion for {key:?}: {other:?}"),
            }
        }
    }
    let key = Some(KeyWithModifier::new(BareKey::Char('a')).with_shift_modifier());
    for raw_bytes in [
        b"\x1b[97;2u".to_vec(),
        b"ab".to_vec(),
        b"A".to_vec(),
        vec![0xff],
    ] {
        assert!(matches!(
            pane.adjust_input_to_terminal(&key, raw_bytes, true, Some(ClientId::new(1))),
            Some(AdjustedInput::WriteBytesToTerminal(bytes)) if bytes == b"A"
        ));
    }
}

#[test]
fn kitty_keyboard_input_keeps_native_bytes_unchanged() {
    use crate::pane::AdjustedInput;
    use yinz_types::keys::{BareKey, KeyWithModifier};

    let mut pane = create_guest_modal_pane();
    pane.handle_pty_bytes(b"\x1b[>1u".to_vec());
    assert!(pane.grid.supports_kitty_keyboard_protocol());
    // Keyless reports such as a mouse click are already encoded for the pane.
    let click = b"\x1b[<0;42;7M";
    assert!(matches!(
        pane.adjust_input_to_terminal(&None, click.to_vec(), false, Some(ClientId::new(1))),
        Some(AdjustedInput::WriteBytesToTerminal(bytes)) if bytes == click
    ));
    for key in [
        KeyWithModifier::new(BareKey::Char('a')).with_shift_modifier(),
        KeyWithModifier::new(BareKey::Char('É')),
        KeyWithModifier::new(BareKey::Char('v'))
            .with_ctrl_modifier()
            .with_shift_modifier(),
        KeyWithModifier::new(BareKey::Up).with_alt_modifier(),
    ] {
        let raw_bytes = yinz_key_codec::keys::serialize_native_key(&key)
            .unwrap()
            .into_bytes();
        assert!(matches!(
            pane.adjust_input_to_terminal(&Some(key), raw_bytes.clone(), true, Some(ClientId::new(1))),
            Some(AdjustedInput::WriteBytesToTerminal(bytes)) if bytes == raw_bytes
        ));
    }
}

#[test]
fn an_ordinary_held_command_still_drops_to_a_shell_on_escape() {
    use crate::pane::AdjustedInput;
    use yinz_types::keys::BareKey;

    let mut pane = create_guest_modal_pane();
    pane.hold(
        Some(0),
        false,
        RunCommand {
            command: "make".into(),
            cwd: Some(PathBuf::from("/work")),
            ..Default::default()
        },
    );
    assert!(matches!(
        press_key(&mut pane, BareKey::Esc, crate::ClientId::new(1)),
        Some(AdjustedInput::DropToShellInThisPane { .. })
    ));
}

#[test]
fn dropping_a_held_agent_to_shell_clears_agent_identity_and_command() {
    use crate::pane::AdjustedInput;
    use yinz_types::keys::BareKey;

    for session_end_reported in [false, true] {
        let command = RunCommand {
            command: "env".into(),
            args: vec!["YINZ_AGENT_PANE=1".into(), "claude".into()],
            cwd: Some(PathBuf::from("/work")),
            ..Default::default()
        };
        let mut pane = agent_pane_with_run(Some(super::Run::Command(command.clone())));
        let mut agent = pane.agent_info().unwrap().clone();
        agent.session_id = Some("old-session".into());
        agent.run_id = Some("old-run".into());
        pane.set_agent_info(Some(agent));
        pane.set_detected_agent(true);
        pane.record_agent_input(true);
        pane.last_hook_at_ms = Some(123);
        if session_end_reported {
            pane.set_agent_info(None);
        }
        pane.hold(Some(0), false, command);
        assert!(pane.was_an_agent());

        assert!(matches!(
            press_key(&mut pane, BareKey::Esc, ClientId::new(1)),
            Some(AdjustedInput::DropToShellInThisPane { working_dir })
                if working_dir == Some(PathBuf::from("/work"))
        ));

        let info = crate::pane::pane_info_for_pane(&pane.pid(), &pane, &HashMap::new());
        assert!(info.process.agent.is_none());
        assert!(info.process.last_agent_session_id.is_none());
        assert!(!pane.was_an_agent());
        assert!(!pane.is_detected_agent());
        assert!(pane.last_agent_kind().is_none());
        assert!(pane.last_agent_cwd().is_none());
        assert!(pane.invoked_with().is_none());
        assert!(pane.last_hook_at_ms.is_none());
        assert_eq!(pane.agent_input_revision(), 0);
        assert_eq!(pane.agent_enter_revision(), 0);
        assert!(pane.agent_input_at().is_none());
        assert!(!pane.is_held());
    }
}

#[test]
pub fn guest_modal_navigation_wraps() {
    use yinz_types::keys::BareKey;
    let mut pane = create_guest_modal_pane();
    let client_id = ClientId::new(1);
    pane.set_guest_modal(&[client_id]);
    assert_eq!(pane.guest_modal_selection(client_id), Some(0));
    press_key(&mut pane, BareKey::Up, client_id);
    assert_eq!(pane.guest_modal_selection(client_id), Some(1));
    press_key(&mut pane, BareKey::Down, client_id);
    assert_eq!(pane.guest_modal_selection(client_id), Some(0));
    press_key(&mut pane, BareKey::Down, client_id);
    assert_eq!(pane.guest_modal_selection(client_id), Some(1));
    press_key(&mut pane, BareKey::Up, client_id);
    assert_eq!(pane.guest_modal_selection(client_id), Some(0));
}

#[test]
pub fn guest_modal_tab_is_ignored() {
    use {yinz_types::data::BareKey, yinz_types::data::KeyWithModifier};
    let mut pane = create_guest_modal_pane();
    let client_id = ClientId::new(1);
    pane.set_guest_modal(&[client_id]);
    press_key(&mut pane, BareKey::Tab, client_id);
    assert_eq!(pane.guest_modal_selection(client_id), Some(0));
    let key = KeyWithModifier::new(BareKey::Tab).with_shift_modifier();
    pane.adjust_input_to_terminal(&Some(key), vec![], false, Some(client_id));
    assert_eq!(pane.guest_modal_selection(client_id), Some(0));
}

#[test]
pub fn guest_modal_enter_confirms_selection() {
    use crate::pane::AdjustedInput;
    use yinz_types::keys::BareKey;
    let mut pane = create_guest_modal_pane();
    let client_id = ClientId::new(1);

    pane.set_guest_modal(&[client_id]);
    let outcome = press_key(&mut pane, BareKey::Enter, client_id);
    assert!(matches!(outcome, Some(AdjustedInput::GuestModalZoom)));

    pane.set_guest_modal(&[client_id]);
    press_key(&mut pane, BareKey::Down, client_id);
    let outcome = press_key(&mut pane, BareKey::Enter, client_id);
    assert!(matches!(outcome, Some(AdjustedInput::GuestModalDescend)));
}

#[test]
pub fn guest_modal_digit_shortcuts() {
    use crate::pane::AdjustedInput;
    use yinz_types::keys::BareKey;
    let mut pane = create_guest_modal_pane();
    let client_id = ClientId::new(1);

    pane.set_guest_modal(&[client_id]);
    let outcome = press_key(&mut pane, BareKey::Char('1'), client_id);
    assert!(matches!(outcome, Some(AdjustedInput::GuestModalZoom)));

    pane.set_guest_modal(&[client_id]);
    let outcome = press_key(&mut pane, BareKey::Char('2'), client_id);
    assert!(matches!(outcome, Some(AdjustedInput::GuestModalDescend)));
}

#[test]
pub fn guest_modal_esc_descends() {
    use crate::pane::AdjustedInput;
    use yinz_types::keys::BareKey;
    let mut pane = create_guest_modal_pane();
    let client_id = ClientId::new(1);
    pane.set_guest_modal(&[client_id]);
    let outcome = press_key(&mut pane, BareKey::Esc, client_id);
    assert!(matches!(outcome, Some(AdjustedInput::GuestModalDescend)));
}

#[test]
pub fn guest_modal_swallows_other_input() {
    use yinz_types::keys::BareKey;
    let mut pane = create_guest_modal_pane();
    let client_id = ClientId::new(1);
    pane.set_guest_modal(&[client_id]);
    let outcome = press_key(&mut pane, BareKey::Char('x'), client_id);
    assert!(outcome.is_none());
    assert_eq!(pane.guest_modal_selection(client_id), Some(0));
}

#[test]
pub fn guest_modal_is_per_client() {
    use yinz_types::keys::BareKey;
    let mut pane = create_guest_modal_pane();
    let client_a = 1;
    let client_b = 2;
    pane.set_guest_modal(&[
        crate::ClientId::new(client_a),
        crate::ClientId::new(client_b),
    ]);
    press_key(&mut pane, BareKey::Down, crate::ClientId::new(client_a));
    assert_eq!(
        pane.guest_modal_selection(crate::ClientId::new(client_a)),
        Some(1)
    );
    assert_eq!(
        pane.guest_modal_selection(crate::ClientId::new(client_b)),
        Some(0)
    );
}

#[test]
pub fn guest_modal_no_modal_passes_input_through() {
    use yinz_types::keys::BareKey;
    let mut pane = create_guest_modal_pane();
    let client_id = ClientId::new(1);
    let outcome = press_key(&mut pane, BareKey::Char('x'), client_id);
    assert!(matches!(
        outcome,
        Some(crate::pane::AdjustedInput::WriteBytesToTerminal(_))
    ));
}

// -- pty ingest batching ----------------------------------------------------------------------
//
// `handle_pty_bytes` forwards whole runs of non-escape bytes at once while the kitty interceptor
// is between sequences, instead of driving the state machine a byte at a time. The result has to
// be identical no matter where a pty read happens to be cut, so these feed the same bytes at
// every chunk size and compare the pane that comes out.

fn make_pane_for_ingest() -> TerminalPane {
    make_pane_for_ingest_with_cell_size(Rc::new(RefCell::new(Some(SizeInPixels {
        width: 8,
        height: 21,
    }))))
}

#[test]
fn clearing_or_switching_screens_never_paints_over_the_pane_frame() {
    let mut pane = make_pane_for_ingest();
    pane.set_content_offset(Offset::frame(1));
    let x = pane.get_content_x();
    let y = pane.get_content_y();
    let rows = pane.get_content_rows();
    let cols = pane.get_content_columns();
    assert!(x > 0 && y > 0 && rows > 0 && cols > 0);
    for operation in ["text", "\x1b[2J", "\x1b[?1049h", "\x1b[?1049l"] {
        pane.handle_pty_bytes(operation.as_bytes().to_vec());
        let (chunks, ..) = pane.render(None).unwrap().unwrap();
        assert_eq!(chunks.len(), rows, "{operation:?}");
        for (row, chunk) in chunks.iter().enumerate() {
            assert_eq!((chunk.x, chunk.y), (x, y + row), "{operation:?}");
            assert_eq!(chunk.terminal_characters.len(), cols, "{operation:?}");
        }
    }
}

#[test]
fn terminal_repaints_only_the_rows_written_since_the_last_render() {
    let mut pane = make_pane_for_ingest();
    pane.handle_pty_bytes(b"one\r\ntwo\r\nthree".to_vec());
    let (first, ..) = pane.render(None).unwrap().unwrap();
    assert_eq!(first.len(), pane.get_content_rows());
    assert!(pane.render(None).unwrap().is_none());

    // A pane may not be drawn for many writes. Replacing the same cells
    // must cost one row in the next frame, including a double-width glyph.
    for _ in 0..128 {
        pane.handle_pty_bytes(b"\x1b[2;1Hprogress".to_vec());
    }
    pane.handle_pty_bytes("\x1b[2;1H界!".as_bytes().to_vec());
    assert!(pane.should_render());
    let (changed, ..) = pane.render(None).unwrap().unwrap();
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].y, pane.get_content_y() + 1);
    assert_eq!(changed[0].terminal_characters[0].character, '界');
    assert_eq!(changed[0].terminal_characters[1].character, '!');
    assert!(!pane.should_render());
    assert!(pane.render(None).unwrap().is_none());

    pane.render_full_viewport();
    let (repaint, ..) = pane.render(None).unwrap().unwrap();
    assert_eq!(repaint.len(), first.len());
    assert_eq!(
        repaint[1].terminal_characters,
        changed[0].terminal_characters
    );
}

#[test]
fn terminal_io_capability_drains_replies_without_plugin_controls() {
    let mut terminal = make_pane_for_ingest();
    let pane: &mut dyn Pane = &mut terminal;
    assert!(pane.plugin_control().is_none());
    assert!(pane.terminal().is_some());
    assert!(pane.plugin_control_mut().is_none());
    pane.terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"\x1b[5n".to_vec());
    assert_eq!(
        pane.terminal_mut().unwrap().drain_messages_to_pty(),
        vec![b"\x1b[0n".to_vec()]
    );
    assert!(pane
        .terminal_mut()
        .unwrap()
        .drain_messages_to_pty()
        .is_empty());
}

fn make_pane_for_ingest_with_cell_size(
    character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
) -> TerminalPane {
    let mut fake_win_size = PaneGeom::default();
    fake_win_size.cols.set_inner(121);
    fake_win_size.rows.set_inner(20);
    TerminalPane::new(
        crate::TerminalId::new(1),
        fake_win_size,
        Style::default(),
        0,
        String::new(),
        None,
        None,
        None,
        &PaneEnvironment {
            character_cell_size,
            arrow_fonts: true,
            styled_underlines: true,
            osc8_hyperlinks: true,
            ..PaneEnvironment::default()
        },
    )
}

#[test]
fn a_character_cell_size_change_rescales_kitty_images_without_a_geometry_change() {
    let character_cell_size = Rc::new(RefCell::new(Some(SizeInPixels {
        width: 8,
        height: 21,
    })));
    let mut pane = make_pane_for_ingest_with_cell_size(character_cell_size.clone());
    pane.handle_pty_bytes(apc_b64(
        "a=T,f=32,s=1,v=1,i=1,c=2,r=2,q=2",
        &[255, 255, 255, 255],
    ));
    let before = pane
        .render(None)
        .expect("TEST")
        .expect("kitty image render")
        .3;
    assert_eq!(before[0].scaled_px, Some((16, 42)));

    *character_cell_size.borrow_mut() = Some(SizeInPixels {
        width: 10,
        height: 20,
    });
    pane.character_cell_size_possibly_changed();

    let after = pane
        .render(None)
        .expect("TEST")
        .expect("rescaled kitty image render")
        .3;
    assert_eq!(after[0].scaled_px, Some((20, 40)));
}

/// Everything that distinguishes one ingested stream from another: what landed on the grid, how
/// many kitty commands were taken, and whether anything was left queued for a later drain.
fn ingest(bytes: &[u8], chunk_size: usize) -> (String, u64, Vec<u8>) {
    let mut pane = make_pane_for_ingest();
    for chunk in bytes.chunks(chunk_size) {
        pane.handle_pty_bytes(Vec::from(chunk));
    }
    (
        pane.grid.dump_screen(false),
        pane.grid.kitty_commands_handled(),
        pane.pending_pty_input.iter().copied().collect(),
    )
}

const INGEST_CORPUS: &[u8] = b"plain text \x1b[31mred\x1b[0m more text\r\n\
        \x1b_Gq=2,a=d,d=A\x1b\\ after the apc\r\n\
        \x1b]0;a title\x07 and an osc\r\n\
        \x1b\x1b[1mbold after a doubled escape\x1b[0m\r\n\
        \x1b_Xnot a kitty sequence\x1b\\ tail";

#[test]
pub fn pty_ingest_puts_the_expected_text_on_the_grid() {
    // The absolute oracle for the tests below, which only compare chunkings against each other:
    // a mistake in the batch loop that fires at every chunk size would be invisible to them.
    let (screen, kitty_commands_handled, pending) = ingest(INGEST_CORPUS, INGEST_CORPUS.len());

    let lines: Vec<&str> = screen.lines().map(|line| line.trim_end()).collect();
    assert_eq!(
        &lines[..5],
        &[
            "plain text red more text",
            " after the apc",
            " and an osc",
            "bold after a doubled escape",
            " tail",
        ],
        "the escape sequences should have been consumed, not printed"
    );
    assert_eq!(
        kitty_commands_handled, 1,
        "the kitty sequence should have been captured rather than forwarded to vte"
    );
    assert!(pending.is_empty(), "nothing should be left queued");
}

#[test]
pub fn pty_ingest_is_identical_however_the_bytes_are_chunked() {
    let whole = ingest(INGEST_CORPUS, INGEST_CORPUS.len());
    for chunk_size in [1, 2, 3, 5, 13, 64, INGEST_CORPUS.len()] {
        assert_eq!(
            ingest(INGEST_CORPUS, chunk_size),
            whole,
            "chunk size {}",
            chunk_size
        );
    }
}

#[test]
pub fn pty_ingest_handles_escapes_at_the_edges_of_a_read() {
    // the batch loop finds the run of ordinary bytes before the next escape; these are the inputs
    // where that run is empty, is the whole buffer, or ends the buffer
    let inputs: Vec<&[u8]> = vec![
        b"\x1b",
        b"\x1bA",
        b"A\x1b",
        b"\x1b\x1b",
        b"\x1b\x1b\x1b\x1b",
        b"no escapes here at all",
        b"\x1b_Gq=2,a=d,d=A\x1b\\",
        b"A\x1b_Gq=2,a=d,d=A\x1b\\B\x1b_Gq=2,a=d,d=B\x1b\\C",
    ];
    // two captured sequences, and only the surrounding letters reach the grid
    let (screen, kitty_commands_handled, _) = ingest(inputs[7], usize::MAX);
    assert_eq!(screen.lines().next().unwrap().trim_end(), "ABC");
    assert_eq!(kitty_commands_handled, 2);

    for input in inputs {
        let whole = ingest(input, input.len().max(1));
        for chunk_size in 1..=input.len().max(1) {
            assert_eq!(
                ingest(input, chunk_size),
                whole,
                "input {:?} at chunk size {}",
                input,
                chunk_size
            );
        }
    }
}

#[test]
fn ordinary_escape_runs_preserve_every_read_split() {
    for prefix in [b"\x1b".as_slice(), b"\x1b_"] {
        let mut stream = INGEST_CORPUS.to_vec();
        // Repeated ESCs before both ordinary controls and APC candidates, including non-Kitty APCs.
        stream.extend_from_slice(b"\x1b\x1b\x1b[31ma\x1b[m\x1b\x1b_other\x1b\\b\x1b_\x1b[32mc");
        stream.extend_from_slice(prefix);
        let completion = &b"\x1b_Gq=2,a=d,d=A\x1b\\after"[prefix.len()..];
        let expected = ingest(&[stream.as_slice(), completion].concat(), 1);
        for split in 0..=stream.len() {
            let mut pane = make_pane_for_ingest();
            for read in [&stream[..split], &stream[split..], completion] {
                pane.handle_pty_bytes(read.to_vec());
            }
            assert_eq!(
                (
                    pane.grid.dump_screen(false),
                    pane.grid.kitty_commands_handled(),
                    pane.drain_pending_pty_input(),
                ),
                expected,
                "prefix {prefix:?}, split {split}"
            );
        }
    }
}

#[test]
pub fn a_kitty_sequence_split_across_two_reads_is_still_captured() {
    // the interceptor is mid-sequence when the second read arrives, so that read must not be
    // batched as a run of ordinary bytes
    let mut pane = make_pane_for_ingest();
    pane.handle_pty_bytes(Vec::from(&b"A\x1b_Gq=2,a=d,"[..]));
    assert_eq!(
        pane.grid.kitty_commands_handled(),
        0,
        "the sequence has not terminated yet"
    );

    pane.handle_pty_bytes(Vec::from(&b"d=A\x1b\\B"[..]));

    assert_eq!(pane.grid.kitty_commands_handled(), 1);
    assert_eq!(
        pane.grid
            .dump_screen(false)
            .lines()
            .next()
            .unwrap()
            .trim_end(),
        "AB",
        "only the letters around the sequence should reach the grid"
    );

    // and the split delivery is indistinguishable from a single one
    let (whole_screen, whole_commands, _) = ingest(b"A\x1b_Gq=2,a=d,d=A\x1b\\B", usize::MAX);
    assert_eq!(pane.grid.dump_screen(false), whole_screen);
    assert_eq!(pane.grid.kitty_commands_handled(), whole_commands);
}

#[test]
pub fn a_forward_interrupting_the_flush_after_a_batched_run_requeues_from_the_escape() {
    // An OSC that needs the host, ordinary bytes, then a Kitty capture that triggers the flush.
    // Pausing must retain both the unconsumed text and the entire Kitty prefix for replay.
    let mut pane = make_pane_for_ingest();
    pane.handle_pty_bytes(Vec::from(
        &b"\x1b]52;c;?\x07plain\x1b_Gq=2,a=d,d=A\x1b\\tail"[..],
    ));

    assert_eq!(
        pane.drain_forwarded_queries().len(),
        1,
        "the OSC 52 read should have been forwarded to the host"
    );
    assert_eq!(
        pane.drain_pending_pty_input(),
        b"plain\x1b_Gq=2,a=d,d=A\x1b\\tail".to_vec(),
        "the batched run vte had not consumed yet, followed by everything from the kitty \
         sequence's escape onwards, must be replayed after the reply"
    );
    assert_eq!(
        pane.grid.kitty_commands_handled(),
        0,
        "the kitty sequence was queued, not handled, so it is not lost"
    );
}

#[test]
fn host_query_pause_and_replay_preserve_every_input_split() {
    for terminator in ["\x07", "\x1b\\"] {
        for (tail, expected_screen) in [
            ("after\x1b[31mred\x1b[m\x1b[6n", "beforeafterred"),
            // A borrowed run, a reconstructed non-Kitty prefix, and another run share a batch.
            ("after\x1b_Xignored\x1b\\red\x1b[6n", "beforeafterred"),
            ("after\x1b_Gq=2,a=d,d=A\x1b\\red\x1b[6n", "beforeafterred"),
            // The query fills the whole parser batch before the capture starts.
            ("\x1b_Gq=2,a=d,d=A\x1b\\red\x1b[6n", "beforered"),
        ] {
            let stream = format!("before\x1b]52;c;?{terminator}{tail}");
            // vte dispatches an OSC on the ESC of ST, leaving its backslash to replay.
            let expected_pending =
                format!("{}{tail}", if terminator == "\x1b\\" { "\\" } else { "" });
            for split in 0..=stream.len() {
                let mut pane = make_pane_for_ingest();
                let mut forwarded = 0;
                for read in [&stream.as_bytes()[..split], &stream.as_bytes()[split..]] {
                    pane.handle_pty_bytes(read.to_vec());
                    let queries = pane.drain_forwarded_queries();
                    forwarded += queries.len();
                    if !queries.is_empty() {
                        // The same pause that Tab arms after draining a host query.
                        pane.arm_forward_pause();
                    }
                }
                assert_eq!(forwarded, 1, "split {split}: {stream:?}");
                assert_eq!(pane.grid.dump_screen(false).trim_end(), "before");
                assert!(pane.drain_messages_to_pty().is_empty());
                let pending = pane.drain_pending_pty_input();
                assert_eq!(pending, expected_pending.as_bytes(), "split {split}");
                assert!(pane.clear_forward_pause());
                pane.handle_pty_bytes(pending);
                assert_eq!(pane.grid.dump_screen(false).trim_end(), expected_screen);
                assert_eq!(
                    pane.grid.kitty_commands_handled(),
                    u64::from(tail.contains("\x1b_G"))
                );
                assert_eq!(
                    pane.drain_messages_to_pty(),
                    vec![format!("\x1b[1;{}R", expected_screen.len() + 1).into_bytes()]
                );
                assert!(pane.drain_forwarded_queries().is_empty());
                assert!(pane.drain_pending_pty_input().is_empty());
            }
        }
    }
}

enum JobMarker {
    Start,
    Pause,
    Resolved,
    End,
}

fn theme_marker(id: &str, action: JobMarker) -> Vec<u8> {
    provider_marker(id, action, "claude")
}

fn provider_marker(id: &str, action: JobMarker, provider: &str) -> Vec<u8> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use yinz_types::agent::theme::{AgentThemeEvent, AgentThemeSnapshot, EVENT_VERSION};
    let event = AgentThemeEvent {
        version: EVENT_VERSION,
        launch_id: id.into(),
        snapshot: match action {
            JobMarker::Start | JobMarker::Pause => Some(AgentThemeSnapshot::pending(provider)),
            JobMarker::Resolved => {
                let mut snapshot = AgentThemeSnapshot::pending(provider);
                snapshot.availability = yinz_types::agent::theme::Availability::Available;
                snapshot.theme = "dark".into();
                // Real palettes exceed the small ownership marker limit.
                snapshot.provenance.push("x".repeat(4096));
                Some(snapshot)
            },
            JobMarker::End => None,
        },
    };
    let encoded = STANDARD.encode(serde_json::to_vec(&event).unwrap());
    let suffix = match action {
        JobMarker::Pause => "-pause",
        JobMarker::Resolved => "-resolved",
        _ => "",
    };
    format!("\x1b]777;yinz-agent-theme{suffix};{encoded}\x1b\\").into_bytes()
}

#[test]
fn theme_job_markers_preserve_application_parser_and_replay_order() {
    let resume = theme_marker("shell-job", JobMarker::Start);
    let pause = theme_marker("shell-job", JobMarker::Pause);
    let mut pane = make_pane_for_ingest();
    pane.handle_pty_bytes(resume.clone());
    let updates = pane.drain_agent_theme_updates();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].launch_id, "shell-job");
    assert!(updates[0].snapshot.as_ref().unwrap().is_detection_pending());
    let initial = pane.web_terminal_frame(None).unwrap();
    // A stop interrupts a UTF-8 code point. The later foreground change
    // interrupts a CSI while the shell's OSC 52 query is outstanding.
    pane.handle_pty_bytes(vec![0xc3]);
    for &byte in &pause {
        pane.handle_pty_bytes(vec![byte]);
    }
    pane.handle_pty_bytes(b"\xa9\x1b]52;c;?\x07\x1b[38;".to_vec());
    assert_eq!(pane.drain_forwarded_queries().len(), 1);
    pane.arm_forward_pause();
    pane.handle_pty_bytes(resume[..20].to_vec());
    let tail = [resume[20..].to_vec(), b"5;42mTEXT".to_vec()];
    assert_eq!(pane.full_dump(&tail, false).text.trim(), "éTEXT");
    assert!(pane.drain_agent_theme_updates().is_empty());
    let pending = pane.drain_pending_pty_input();
    pane.clear_forward_pause();
    pane.handle_pty_bytes(pending);
    let mut restored = make_pane_for_ingest();
    restored
        .restore_migration_state(pane.migration_state().unwrap())
        .unwrap();
    for terminal in [&mut pane, &mut restored] {
        for chunk in &tail {
            terminal.handle_pty_bytes(chunk.clone());
        }
        assert_eq!(terminal.drain_agent_theme_updates(), updates);
        assert_eq!(terminal.grid.dump_screen(false).trim(), "éTEXT");
        assert_eq!(
            terminal
                .grid
                .get_character_at(1, 0)
                .unwrap()
                .styles
                .foreground,
            Some(crate::panes::AnsiCode::ColorIndex(42))
        );
    }
    let delta = pane.web_terminal_frame(Some(&initial.cursor)).unwrap();
    assert_eq!(delta.data, b"\xc3\xa9\x1b]52;c;?\x07\x1b[38;5;42mTEXT");
}

#[test]
fn theme_job_markers_end_abandoned_sequences_before_shell_output() {
    for partial in [
        &b"\x1b]2;unfinished"[..],
        b"\x1b[38;",
        b"\xc3",
        b"\x1b_Ga=T,f=32;",
        b"\x1bP+q544e",
        b"\x1bPq#0",
    ] {
        let mut pane = make_pane_for_ingest();
        let initial = pane.web_terminal_frame(None).unwrap();
        pane.handle_pty_bytes(theme_marker("job", JobMarker::Start));
        pane.handle_pty_bytes(b"AGENT".to_vec());
        pane.handle_pty_bytes(partial.to_vec());
        let interrupted = pane.web_terminal_frame(Some(&initial.cursor)).unwrap();
        let end = theme_marker("job", JobMarker::End);
        pane.handle_pty_bytes(end[..10].to_vec());
        let queued = [end[10..].to_vec(), b"PROMPT> echo ok\r\nok".to_vec()];
        let ahead = pane.full_dump(&queued, false);
        assert_eq!(ahead.text.trim(), "AGENTPROMPT> echo ok\nok", "{partial:?}");
        assert_eq!(pane.grid.dump_screen(false).trim(), "AGENT");
        for &byte in queued.iter().flatten() {
            pane.handle_pty_bytes(vec![byte]);
        }
        assert_eq!(pane.full_dump(&[], false), ahead);
        assert_eq!(pane.grid.title(), None);
        let updates = pane.drain_agent_theme_updates();
        assert_eq!(updates.len(), 2);
        assert!(updates[1].snapshot.is_none());
        pane.terminal_state().unwrap();
        for after in [Some(interrupted.cursor.as_str()), None] {
            let frame = pane.web_terminal_frame(after).unwrap();
            if !partial.starts_with(b"\x1b_G") {
                assert!(frame.snapshot);
            }
            let data = String::from_utf8(frame.data).unwrap();
            assert!(data.contains("PROMPT> echo ok"), "{data:?}");
            assert!(!data.contains("yinz-agent-theme"));
        }
    }
}

#[test]
fn theme_job_markers_isolate_exit_reply_from_shell_and_active_title() {
    use JobMarker::*;
    let mut pane = make_pane_for_ingest();
    let initial = pane.web_terminal_frame(None).unwrap();
    let output = [
        theme_marker("old", Start),
        b"AGENT".to_vec(),
        theme_marker("old", Pause),
        b"SHELL\x1b[38;".to_vec(),
        theme_marker("old", Resolved),
        theme_marker("old", End),
        b"5;42mTEXT".to_vec(),
    ]
    .concat();
    let queued: Vec<_> = output.chunks(7).map(<[u8]>::to_vec).collect();
    assert_eq!(pane.full_dump(&queued, false).text.trim(), "AGENTSHELLTEXT");
    for chunk in queued {
        pane.handle_pty_bytes(chunk);
    }
    assert_eq!(pane.grid.dump_screen(false).trim(), "AGENTSHELLTEXT");
    assert_eq!(
        pane.grid.get_character_at(10, 0).unwrap().styles.foreground,
        Some(crate::panes::AnsiCode::ColorIndex(42))
    );
    let delta = pane.web_terminal_frame(Some(&initial.cursor)).unwrap();
    assert_eq!(delta.data, b"AGENTSHELL\x1b[38;5;42mTEXT");

    pane.handle_pty_bytes(theme_marker("active", Start));
    pane.drain_agent_theme_updates();
    pane.handle_pty_bytes(b"\x1b]2;unfinished".to_vec());
    pane.handle_pty_bytes(theme_marker("active", Resolved));
    let updates = pane.drain_agent_theme_updates();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].snapshot.as_ref().unwrap().theme, "dark");
    pane.handle_pty_bytes(theme_marker("active", End));
    assert_eq!(pane.grid.title(), None);
    pane.terminal_state().unwrap();
}

#[test]
fn theme_job_markers_abandon_only_the_paused_jobs_partial_input() {
    use JobMarker::*;
    let mut pane = make_pane_for_ingest();
    let initial = pane.web_terminal_frame(None).unwrap();
    pane.handle_pty_bytes(theme_marker("job", Start));
    pane.handle_pty_bytes(b"AGENT\x1b]2;unfinished".to_vec());
    let cursor = pane
        .web_terminal_frame(Some(&initial.cursor))
        .unwrap()
        .cursor;
    let pause = theme_marker("job", Pause);
    let end = theme_marker("job", End);
    let prompt = b"PROMPT> echo ok\r\nok".to_vec();
    let ahead = pane.full_dump(&[pause.clone(), end.clone(), prompt.clone()], false);
    assert_eq!(ahead.text.trim(), "AGENTPROMPT> echo ok\nok");
    pane.handle_pty_bytes(pause);
    assert_eq!(pane.drain_agent_theme_updates().len(), 1);
    let mut restored = make_pane_for_ingest();
    restored
        .restore_migration_state(pane.migration_state().unwrap())
        .unwrap();
    for terminal in [&mut pane, &mut restored] {
        assert_eq!(
            terminal.full_dump(&[end.clone(), prompt.clone()], false),
            ahead
        );
        terminal.handle_pty_bytes(end.clone());
        terminal.handle_pty_bytes(prompt.clone());
        assert_eq!(terminal.full_dump(&[], false), ahead);
        assert_eq!(terminal.grid.title(), None);
        let updates = terminal.drain_agent_theme_updates();
        assert_eq!(updates.len(), 1);
        assert!(updates[0].snapshot.is_none());
        terminal.terminal_state().unwrap();
        for after in [Some(cursor.as_str()), None] {
            let frame = terminal.web_terminal_frame(after).unwrap();
            assert!(frame.snapshot);
            let data = String::from_utf8(frame.data).unwrap();
            assert!(data.contains("PROMPT> echo ok"));
        }
    }

    // The paused job finished its command. The next partial CSI belongs to the shell.
    let mut pane = make_pane_for_ingest();
    let queued = [
        theme_marker("job", Start),
        b"\x1b[31".to_vec(),
        theme_marker("job", Pause),
        b"mA\x1b[38;".to_vec(),
        end,
        b"5;42mTEXT".to_vec(),
    ];
    assert_eq!(pane.full_dump(&queued, false).text.trim(), "ATEXT");
    pane.handle_pty_bytes(queued.concat());
    assert_eq!(pane.grid.dump_screen(false).trim(), "ATEXT");
    assert_eq!(
        pane.grid.get_character_at(1, 0).unwrap().styles.foreground,
        Some(crate::panes::AnsiCode::ColorIndex(42))
    );
}

#[test]
fn theme_job_markers_leave_the_next_graphics_command_intact() {
    use JobMarker::*;
    let mut pane = make_pane_for_ingest();
    let queued = [
        theme_marker("job", Start),
        b"\x1b_Gq=2,a=d,".to_vec(),
        theme_marker("job", Pause),
        b"d=A\x1b\\\x1b_Gq=2,a=d,".to_vec(),
        theme_marker("job", End),
        b"d=A\x1b\\PROMPT>".to_vec(),
    ];
    assert_eq!(pane.full_dump(&queued, false).text.trim(), "PROMPT>");
    pane.handle_pty_bytes(queued.concat());
    assert_eq!(pane.grid.kitty_commands_handled(), 2);
    assert_eq!(pane.grid.dump_screen(false).trim(), "PROMPT>");
}

#[test]
fn theme_job_markers_keep_shell_text_out_of_a_paused_title() {
    use JobMarker::*;
    for shell in ["", "PROMPT>"] {
        let mut pane = make_pane_for_ingest();
        let queued = [
            theme_marker("job", Start),
            b"AGENT\x1b]2;unfinished".to_vec(),
            theme_marker("job", Pause),
            shell.as_bytes().to_vec(),
            theme_marker("job", Start),
            b"\x07".to_vec(),
            theme_marker("job", End),
        ];
        let expected = format!("AGENT{shell}");
        assert_eq!(pane.full_dump(&queued, false).text.trim(), expected);
        pane.handle_pty_bytes(queued.concat());
        assert_eq!(pane.grid.dump_screen(false).trim(), expected);
        assert_eq!(pane.grid.title(), shell.is_empty().then_some("unfinished"));
    }
}

#[test]
fn theme_job_markers_render_native_prompt_after_interrupted_sixel() {
    // Try both an incomplete color selection and an image with pixels ready to display.
    for payload in ["#0", "#1;2;100;0;0#1!20~-!20~"] {
        let mut pane = make_pane_for_ingest();
        pane.handle_pty_bytes(theme_marker("job", JobMarker::Start));
        pane.render(None).unwrap().expect("initial native render");

        // A second read or a newline would independently request a redraw.
        pane.handle_pty_bytes(
            [
                format!("AGENT\x1bPq{payload}").into_bytes(),
                theme_marker("job", JobMarker::End),
                b"\x1b[32mPROMPT>\x1b[0m".to_vec(),
            ]
            .concat(),
        );
        let (chunks, _, images, _) = pane.render(None).unwrap().expect("native prompt redraw");
        assert!(images.is_empty());
        let text: String = chunks
            .iter()
            .flat_map(|chunk| &chunk.terminal_characters)
            .map(|cell| cell.character)
            .collect();
        assert!(text.contains("AGENTPROMPT>"), "{text:?}");
    }
}

#[test]
fn theme_job_markers_ignore_stale_and_paused_exits_during_a_live_command() {
    use JobMarker::*;
    let mut pane = make_pane_for_ingest();
    let queued = [
        theme_marker("old", Start),
        theme_marker("old", Pause),
        theme_marker("live", Start),
        b"\x1b[38;".to_vec(),
        theme_marker("old", End),
        theme_marker("other", End),
        b"5;42mTEXT\x1b]2;unfinished".to_vec(),
        theme_marker("live", End),
        b"PROMPT>".to_vec(),
    ];
    let ahead = pane.full_dump(&queued, true);
    assert!(pane.drain_agent_theme_updates().is_empty());
    pane.handle_pty_bytes(queued.concat());
    assert_eq!(pane.grid.dump_screen(false).trim(), "TEXTPROMPT>");
    assert_eq!(pane.full_dump(&[], true), ahead);
    assert_eq!(
        pane.grid.get_character_at(0, 0).unwrap().styles.foreground,
        Some(crate::panes::AnsiCode::ColorIndex(42))
    );
}

#[test]
fn theme_job_markers_clean_exit_keeps_web_deltas_and_waits_for_host_reply() {
    let mut pane = make_pane_for_ingest();
    let initial = pane.web_terminal_frame(None).unwrap();
    pane.handle_pty_bytes(
        [
            theme_marker("job", JobMarker::Start),
            b"AGENT\x1b]52;c;?\x07".to_vec(),
            theme_marker("job", JobMarker::End),
            b"PROMPT>".to_vec(),
        ]
        .concat(),
    );
    assert_eq!(pane.drain_forwarded_queries().len(), 1);
    assert_eq!(pane.full_dump(&[], false).text.trim(), "AGENTPROMPT>");
    assert_eq!(pane.grid.dump_screen(false).trim(), "AGENT");
    assert_eq!(pane.drain_agent_theme_updates().len(), 1);
    let pending = pane.drain_pending_pty_input();
    pane.handle_pty_bytes(pending);
    let updates = pane.drain_agent_theme_updates();
    assert_eq!(updates.len(), 1);
    assert!(updates[0].snapshot.is_none());
    let delta = pane.web_terminal_frame(Some(&initial.cursor)).unwrap();
    assert!(!delta.snapshot);
    assert_eq!(delta.data, b"AGENT\x1b]52;c;?\x07PROMPT>");
}

#[test]
fn mixed_sgr_and_kitty_output_flushes_only_at_capture_boundaries() {
    let mut pane = make_pane_for_ingest();
    let mut stream = b"\x1b[31ma\x1b[m\x1b[2;3H".to_vec();
    stream.extend(apc_b64("a=T,f=32,s=1,v=1,i=1,C=1,q=2", &[255; 4]));
    stream.extend_from_slice(b"\x1b[32mB\x1b[m\x1b[1mC\x1b[m");
    pane.handle_pty_bytes(stream);

    assert_eq!(
        pane.vte_batches, 2,
        "one batch on each side of the Kitty APC"
    );
    let placement = &pane.grid.kitty_placements()[0];
    assert_eq!(
        (placement.display_rect.x, placement.display_rect.y),
        (16, 21)
    );
    let screen = pane.grid.dump_screen(false);
    let lines: Vec<_> = screen.lines().collect();
    assert_eq!(lines[0].trim_end(), "a");
    assert_eq!(lines[1].trim_end(), "  BC");
}

#[test]
fn host_query_pause_replays_held_prefix_before_a_later_read() {
    for prefix in ["\x1b", "\x1b_"] {
        let mut pane = make_pane_for_ingest();
        pane.handle_pty_bytes(format!("before\x1b]52;c;?\x07plain{prefix}").into_bytes());
        assert_eq!(pane.drain_forwarded_queries().len(), 1);
        pane.arm_forward_pause();
        let pending = pane.drain_pending_pty_input();
        assert_eq!(pending, format!("plain{prefix}").as_bytes());
        pane.clear_forward_pause();
        pane.handle_pty_bytes(pending);
        assert_eq!(pane.grid.dump_screen(false).trim_end(), "beforeplain");

        let command = b"\x1b_Gq=2,a=d,d=A\x1b\\after";
        pane.handle_pty_bytes(command[prefix.len()..].to_vec());
        assert_eq!(pane.grid.kitty_commands_handled(), 1);
        assert_eq!(pane.grid.dump_screen(false).trim_end(), "beforeplainafter");
        assert!(pane.drain_pending_pty_input().is_empty());
    }
}

fn suspended_pane() -> TerminalPane {
    let mut pane = create_guest_modal_pane();
    pane.set_suspended(true);
    pane
}

/// A suspended pane's process cannot read its pty, so forwarding keystrokes to
/// it would only fill a buffer nobody will ever drain. The two keys that mean
/// something out here are the only ones that do anything.
#[test]
fn a_suspended_pane_resumes_on_enter_and_swallows_everything_else() {
    use crate::pane::AdjustedInput;
    use yinz_types::keys::BareKey;

    let mut pane = suspended_pane();
    assert!(matches!(
        press_key(&mut pane, BareKey::Enter, crate::ClientId::new(1)),
        Some(AdjustedInput::ResumeSuspendedProcessInThisPane)
    ));

    let mut pane = suspended_pane();
    assert!(matches!(
        pane.adjust_input_to_terminal(&None, vec![b' '], false, Some(crate::ClientId::new(1))),
        Some(AdjustedInput::ResumeSuspendedProcessInThisPane)
    ));

    let mut pane = suspended_pane();
    assert!(matches!(
        pane.adjust_input_to_terminal(&None, vec![3], false, Some(crate::ClientId::new(1))),
        Some(AdjustedInput::CloseThisPane)
    ));

    let mut pane = suspended_pane();
    assert!(
        press_key(&mut pane, BareKey::Char('x'), crate::ClientId::new(1)).is_none(),
        "an ordinary key must not reach a stopped process"
    );

    // Esc means "drop to shell" for a held pane; a suspended pane has a live
    // process and nothing to drop out of.
    let mut pane = suspended_pane();
    assert!(press_key(&mut pane, BareKey::Esc, crate::ClientId::new(1)).is_none());
}

/// Once the process is gone the resume hint is a lie, and the pane would keep
/// swallowing every key with no way back.
#[test]
fn holding_a_suspended_pane_clears_its_suspension() {
    let mut pane = suspended_pane();
    assert!(pane.is_suspended());
    pane.hold(Some(1), false, RunCommand::default());
    assert!(!pane.is_suspended());
}

/// A pane that suspends and then goes back to running must forward keys again -
/// `WCONTINUED` is what makes an external `kill -CONT` clear this too, not just
/// our own resume.
#[test]
fn a_resumed_pane_forwards_input_again() {
    use crate::pane::AdjustedInput;
    use yinz_types::keys::BareKey;

    let mut pane = suspended_pane();
    pane.set_suspended(false);
    assert!(matches!(
        press_key(&mut pane, BareKey::Char('x'), crate::ClientId::new(1)),
        Some(AdjustedInput::WriteBytesToTerminal(_))
    ));
}

#[test]
pub fn waiting_agent_bell_persists_until_the_reported_wait_ends() {
    let waiting = AgentInfo {
        kind: "claude".to_owned(),
        state: AgentState::Waiting,
        source: AgentSource::Reported,
        detail: None,
        waiting_on: Some("Bash rm".to_owned()),
        wait_reason: None,
        wait_needs_a_person: true,
        cwd: None,
        session_id: Some("s1".to_owned()),
        run_id: None,
    };
    let mut pane = agent_pane();
    pane.update_name("my agent");
    let render = |pane: &mut TerminalPane, focused| {
        pane.render_frame(ClientId::new(1), frame_params(focused), InputMode::Normal)
            .unwrap()
            .unwrap()
            .0
            .into_iter()
            .flat_map(|chunk| chunk.terminal_characters)
            .map(|character| character.character)
            .collect::<String>()
    };
    for focused in [false, true, false, true] {
        pane.set_agent_info(Some(waiting.clone()));
        assert!(render(&mut pane, focused).contains("🔔 [1] my agent"));
        assert_eq!(pane.stack_list_entry_label(false), "🔔 [1] my agent");
        assert_eq!(
            pane.display_title(),
            "my agent",
            "lent titles stay undecorated"
        );
        assert_eq!(pane.custom_title().as_deref(), Some("my agent"));
    }
    let mut quiet = waiting.clone();
    quiet.wait_needs_a_person = false;
    for next in [
        Some(AgentInfo {
            state: AgentState::Busy,
            ..waiting.clone()
        }),
        Some(AgentInfo {
            state: AgentState::Idle,
            ..waiting.clone()
        }),
        Some(AgentInfo {
            state: AgentState::Exited,
            ..waiting.clone()
        }),
        Some(quiet),
        None,
    ] {
        pane.set_agent_info(Some(waiting.clone()));
        pane.render_frame(ClientId::new(1), frame_params(true), InputMode::Normal)
            .unwrap();
        pane.set_should_render(false);
        assert!(pane.set_agent_info(next));
        assert!(pane.should_render(), "reports repaint idle panes");
        assert!(!render(&mut pane, true).contains('🔔'));
        assert_eq!(pane.stack_list_entry_label(false), "[1] my agent");
    }
    pane.set_agent_info(Some(waiting));
    pane.set_bell_notification(true);
    assert_eq!(pane.stack_list_entry_label(false), "🔔 [1] my agent [!]");
    pane.set_bell_notification(false);
    assert_eq!(pane.stack_list_entry_label(false), "🔔 [1] my agent");
}

/// A pane the host opened for `agent_spawn` starts with the kind the planner resolved,
/// before the process has said anything. samplebot is one of those kinds, so the pane it
/// opens is an agent pane in the manifest from the first frame - which is what agent and
/// agents read.
#[test]
pub fn a_spawned_samplebot_pane_records_its_kind_before_it_has_said_anything() {
    yinz_types::agent::provider::register(
        0,
        yinz_types::agent::provider::AgentProvider {
            kind: "samplebot".into(),
            executable: "samplebot".into(),
            ..Default::default()
        },
    )
    .unwrap();
    use yinz_types::data::{OriginatingPlugin, AGENT_PANE_CONTEXT};
    let run = |marker: &str, program: &str| {
        super::Run::Command(RunCommand {
            command: PathBuf::from(program),
            args: vec!["--auto".to_owned(), "--prompt".to_owned(), "go".to_owned()],
            originating_plugin: Some(OriginatingPlugin::new(
                yinz_types::internal_ids::PluginId::new(2),
                crate::ClientId::new(1),
                std::collections::BTreeMap::from([(
                    AGENT_PANE_CONTEXT.to_owned(),
                    marker.to_owned(),
                )]),
            )),
            ..Default::default()
        })
    };
    // What the host writes: the program the planner chose, as the marker's value.
    let agent = super::agent_from_run(Some(&run("samplebot", "samplebot")))
        .expect("a marked command pane starts with an agent record");
    assert_eq!(agent.kind, "samplebot");
    assert_eq!(agent.source, AgentSource::Spawned);
    assert_eq!(agent.state, AgentState::Busy);
    // The legacy `"true"` marker falls back to the program's name, which is the same kind.
    let legacy = super::agent_from_run(Some(&run("true", "samplebot")))
        .expect("the legacy marker still names the agent");
    assert_eq!(legacy.kind, "samplebot");
    // The CLI launch marker identifies an agent without inventing a plugin owner.
    let direct = super::agent_from_run(Some(&super::Run::Command(RunCommand {
        command: PathBuf::from("env"),
        args: vec![
            format!("{}=1", yinz_types::agent::AGENT_PANE_ENV),
            "samplebot".into(),
        ],
        ..Default::default()
    })))
    .unwrap();
    assert_eq!(direct.kind, "samplebot");
    assert_eq!(direct.source, AgentSource::Spawned);
    // Existing layouts and ordinary command panes retain their previous unmarked behavior.
    assert!(super::agent_from_run(Some(&super::Run::Command(RunCommand {
        command: PathBuf::from("samplebot"),
        ..Default::default()
    })))
    .is_none());
    assert!(super::agent_from_run(Some(&super::Run::Command(RunCommand {
        command: PathBuf::from("env"),
        args: vec![
            "samplebot".into(),
            format!("{}=1", yinz_types::agent::AGENT_PANE_ENV),
        ],
        ..Default::default()
    })))
    .is_none());
    let mut unmarked_plugin = run("samplebot", "samplebot");
    if let super::Run::Command(command) = &mut unmarked_plugin {
        command.originating_plugin.as_mut().unwrap().context.clear();
    }
    assert!(super::agent_from_run(Some(&unmarked_plugin)).is_none());
    assert!(super::agent_from_run(Some(&super::Run::Command(RunCommand {
        command: PathBuf::from("zsh"),
        ..Default::default()
    })))
    .is_none());
}

#[test]
fn bubblewrap_launches_record_agents_before_output() {
    yinz_types::agent::provider::register(
        0,
        yinz_types::agent::provider::AgentProvider {
            kind: "samplebot".into(),
            executable: "samplebot".into(),
            ..Default::default()
        },
    )
    .unwrap();
    for (kind, inner) in [
        ("claude", vec!["claude"]),
        ("samplebot", vec!["samplebot"]),
        (
            "codex",
            vec![
                "/usr/bin/yinz",
                "agent",
                "codex",
                "--command",
                "/opt/codex",
                "--",
            ],
        ),
    ] {
        let mut args = vec!["YINZ_AGENT_PANE=1"];
        args.extend(inner);
        // The sandbox is the pane's target; its command is the agent's own.
        let command = RunCommand {
            command: "/usr/bin/env".into(),
            args: args.into_iter().map(str::to_owned).collect(),
            cwd: Some("/project/.worktrees/task".into()),
            target: yinz_types::command::PaneTarget::Bubblewrap {
                root: "/project".into(),
            },
            ..Default::default()
        };
        for marker in [None, Some(kind), Some("true"), Some("")] {
            let mut command = command.clone();
            if let Some(marker) = marker {
                command.originating_plugin = Some(yinz_types::data::OriginatingPlugin::new(
                    yinz_types::internal_ids::PluginId::new(2),
                    crate::ClientId::new(1),
                    std::collections::BTreeMap::from([(
                        yinz_types::data::AGENT_PANE_CONTEXT.into(),
                        marker.into(),
                    )]),
                ));
            }
            let pane = agent_pane_with_run(Some(super::Run::Command(command)));
            let agent = pane
                .agent_info()
                .expect("agent record exists before any output or hooks");
            assert_eq!(agent.kind, kind);
            assert_eq!(agent.source, AgentSource::Spawned);
            assert_eq!(agent.state, AgentState::Busy);
            assert_eq!(agent.cwd.as_deref(), Some("/project/.worktrees/task"));
        }
    }
}

fn agent_pane() -> TerminalPane {
    agent_pane_with_run(None)
}

fn agent_pane_with_run(invoked_with: Option<super::Run>) -> TerminalPane {
    let mut geom = PaneGeom::default();
    geom.cols.set_inner(80);
    geom.rows.set_inner(20);
    TerminalPane::new(
        crate::TerminalId::new(1),
        geom,
        Style::default(),
        0,
        String::new(),
        None,
        invoked_with, // explicitly_disable_kitty_keyboard_protocol
        None,
        &PaneEnvironment {arrow_fonts: // debug
        true, styled_underlines: // arrow_fonts
        true, osc8_hyperlinks: // styled_underlines
        true, explicitly_disable_kitty_keyboard_protocol: // osc8_hyperlinks
        false, ..PaneEnvironment::default()},
    )
}

#[test]
fn waiting_pulse_uses_elapsed_time_and_rearms_only_for_a_new_wait() {
    let mut pane = agent_pane();
    let mut waiting = AgentInfo {
        kind: "claude".into(),
        state: AgentState::Waiting,
        source: AgentSource::Reported,
        detail: None,
        waiting_on: Some("approval".into()),
        wait_reason: None,
        wait_needs_a_person: true,
        cwd: None,
        session_id: None,
        run_id: None,
    };
    pane.set_agent_info(Some(waiting.clone()));
    let start = pane.waiting_pulse_started_at().unwrap();
    for (millis, strength) in [
        (0, 0.0),
        (450, 0.35),
        (900, 0.7),
        (1350, 0.35),
        (1800, 0.0),
        (2700, 0.7),
        (3600, 0.0),
    ] {
        pane.set_should_render(false);
        pane.sample_waiting_pulse(start + std::time::Duration::from_millis(millis), true);
        assert_eq!(pane.waiting_pulse(), Some(strength));
        assert!(
            pane.should_render(),
            "an idle pane repaints when the sample changes"
        );
    }
    // Earlier, late and repeated samples never accumulate a per-tick step.
    for millis in [901, 12, 1377, 2700, 2700] {
        pane.sample_waiting_pulse(start + std::time::Duration::from_millis(millis), true);
    }
    assert_eq!(pane.waiting_pulse(), Some(0.7));
    pane.sample_waiting_pulse(start, false);
    assert_eq!(pane.waiting_pulse(), None);
    assert_eq!(
        pane.waiting_pulse_started_at(),
        Some(start),
        "disabled effects retain attention"
    );
    assert!(!pane.set_agent_info(Some(waiting.clone())));
    waiting.detail = Some("updated detail".into());
    waiting.session_id = Some("metadata".into());
    pane.set_agent_info(Some(waiting.clone()));
    assert_eq!(pane.waiting_pulse_started_at(), Some(start));

    pane.sample_waiting_pulse(start + std::time::Duration::from_millis(900), true);
    pane.set_agent_info(Some(waiting.clone()));
    waiting.cwd = Some("/work".into());
    pane.set_agent_info(Some(waiting.clone()));
    assert_eq!(pane.waiting_pulse_started_at(), Some(start));
    assert_eq!(pane.waiting_pulse(), Some(0.7));
    assert!(pane.stack_list_entry_label(false).contains('🔔'));

    for next in [
        None,
        Some(AgentInfo {
            state: AgentState::Busy,
            ..waiting.clone()
        }),
        Some(AgentInfo {
            wait_reason: None,
            wait_needs_a_person: false,
            ..waiting.clone()
        }),
    ] {
        pane.set_agent_info(next);
        assert_eq!(pane.waiting_pulse_started_at(), None);
        assert_eq!(pane.waiting_pulse(), None);
        assert!(!pane.stack_list_entry_label(false).contains('🔔'));
        pane.sample_waiting_pulse(start, true);
        assert_eq!(pane.waiting_pulse(), None);
        pane.set_agent_info(Some(waiting.clone()));
        assert!(
            pane.waiting_pulse_started_at().is_some(),
            "a new human wait re-arms attention"
        );
        pane.sample_waiting_pulse(
            pane.waiting_pulse_started_at().unwrap() + std::time::Duration::from_millis(900),
            true,
        );
        assert_eq!(pane.waiting_pulse(), Some(0.7));
        assert!(pane.stack_list_entry_label(false).contains('🔔'));
    }
    pane.hold(Some(0), false, RunCommand::default());
    assert_eq!(pane.waiting_pulse_started_at(), None);
    assert_eq!(pane.waiting_pulse(), None);
    assert!(!pane.stack_list_entry_label(false).contains('🔔'));
    pane.set_agent_info(Some(waiting.clone()));
    assert!(pane.waiting_pulse_started_at().is_some());
    pane.respawn(Some(RunCommand::default()), false).unwrap();
    assert_eq!(pane.waiting_pulse_started_at(), None);
    assert_eq!(pane.waiting_pulse(), None);
    assert!(!pane.stack_list_entry_label(false).contains('🔔'));
}

#[test]
fn waiting_pulse_settles_on_a_static_midpoint_after_its_bounded_window() {
    use super::{waiting_pulse_cap, WAITING_PULSE_HOLD, WAITING_PULSE_PEAK};
    use std::time::Duration;
    let mut pane = agent_pane();
    let waiting = AgentInfo {
        kind: "claude".into(),
        state: AgentState::Waiting,
        source: AgentSource::Reported,
        detail: None,
        waiting_on: Some("approval".into()),
        wait_reason: None,
        wait_needs_a_person: true,
        cwd: None,
        session_id: None,
        run_id: None,
    };
    pane.set_agent_info(Some(waiting.clone()));
    let start = pane.waiting_pulse_started_at().unwrap();
    let cap = waiting_pulse_cap();
    let just_before = start + cap - Duration::from_millis(1);

    // A first sample taken long after the cap already shows the hold, not a fresh pulse.
    pane.set_should_render(false);
    pane.sample_waiting_pulse(start + Duration::from_secs(3600), true);
    assert_eq!(pane.waiting_pulse(), Some(WAITING_PULSE_HOLD));
    assert!(pane.should_render(), "the first held frame still paints");

    assert!(pane.waiting_pulse_is_animating(start));
    assert!(pane.waiting_pulse_is_animating(just_before));
    assert!(!pane.waiting_pulse_is_animating(start + cap));
    assert!(!pane.waiting_pulse_is_animating(start + Duration::from_secs(3600)));

    // Inside the window the pulse still varies: the last trough comes 1.35 s before the cap,
    // the last peak 0.45 s before it, and the window closes on the fall to the midpoint.
    pane.sample_waiting_pulse(start + cap - Duration::from_millis(1350), true);
    assert_eq!(pane.waiting_pulse(), Some(0.0));
    pane.sample_waiting_pulse(start + cap - Duration::from_millis(450), true);
    assert_eq!(pane.waiting_pulse(), Some(WAITING_PULSE_PEAK));
    pane.sample_waiting_pulse(just_before, true);
    let falling = pane.waiting_pulse().unwrap();
    assert!(
        falling > WAITING_PULSE_HOLD && falling < WAITING_PULSE_HOLD + 0.01,
        "the final fall hands off at the hold without a jump: {falling}"
    );

    pane.set_should_render(false);
    pane.sample_waiting_pulse(start + cap, true);
    assert_eq!(pane.waiting_pulse(), Some(WAITING_PULSE_HOLD));
    assert!(pane.should_render(), "the settling frame paints the hold");
    // Elapsed time, not tick count: late, repeated or far-off samples all stay on the hold and
    // never ask for another repaint.
    for later in [
        cap + Duration::from_millis(50),
        cap,
        cap + Duration::from_millis(50),
        cap + Duration::from_secs(3600),
    ] {
        pane.set_should_render(false);
        pane.sample_waiting_pulse(start + later, true);
        assert_eq!(pane.waiting_pulse(), Some(WAITING_PULSE_HOLD));
        assert!(!pane.should_render(), "a held border does not repaint");
        assert!(!pane.waiting_pulse_is_animating(start + later));
    }

    // Disabling removes the highlight; re-enabling after the cap restores the hold without
    // restarting the pulse.
    pane.sample_waiting_pulse(start + cap + Duration::from_secs(1), false);
    assert_eq!(pane.waiting_pulse(), None);
    pane.sample_waiting_pulse(start + cap + Duration::from_secs(2), true);
    assert_eq!(pane.waiting_pulse(), Some(WAITING_PULSE_HOLD));
    assert!(!pane.waiting_pulse_is_animating(start + cap + Duration::from_secs(2)));
    assert_eq!(pane.waiting_pulse_started_at(), Some(start));

    // Repeating the same wait keeps the episode settled; only a new wait re-arms the pulse.
    assert!(!pane.set_agent_info(Some(waiting.clone())));
    assert!(!pane.waiting_pulse_is_animating(start + cap));
    for next in [
        None,
        Some(AgentInfo {
            state: AgentState::Busy,
            ..waiting.clone()
        }),
    ] {
        pane.set_agent_info(next);
        assert!(!pane.waiting_pulse_is_animating(start));
        assert_eq!(pane.waiting_pulse(), None);
        pane.set_agent_info(Some(waiting.clone()));
        let rearmed = pane.waiting_pulse_started_at().unwrap();
        assert!(pane.waiting_pulse_is_animating(rearmed));
        assert!(!pane.waiting_pulse_is_animating(rearmed + cap));
    }
}

fn frame_params(is_main_client: bool) -> FrameParams {
    FrameParams {
        focused_client: is_main_client.then_some(crate::ClientId::new(1)),
        is_main_client,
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
        pane_is_floating: false,
        show_pinned_indication: false,
        show_scroll_indication: false,
        content_offset: Offset::default(),
        mouse_is_hovering_over_pane: false,
        pane_is_selectable: true,
        show_help_text: false,
        highlight_tooltip: None,
        omit_title: false,
        frame_geom_override: None,
        stack_list_entry: None,
        blank_title: false,
        same_worktree: false,
        mouse_scroll_resize: false,
        dimmed: false,
        guest_choice_indicator: None,
        opening_ripple: None,
        title_density: None,
    }
}

#[test]
fn same_worktree_title_respects_blank_omitted_narrow_and_cached_frames() {
    let mut pane = agent_pane();
    pane.update_name("my agent");
    let params = || {
        let mut params = frame_params(false);
        params.same_worktree = true;
        params
    };
    let render = |pane: &mut TerminalPane, params| {
        pane.render_frame(ClientId::new(1), params, InputMode::Normal)
            .unwrap()
            .unwrap()
            .0
            .into_iter()
            .flat_map(|chunk| chunk.terminal_characters)
            .map(|character| character.character)
            .collect::<String>()
    };
    assert!(render(&mut pane, params()).contains("👯 [1] my agent"));
    assert!(pane
        .render_frame(ClientId::new(1), params(), InputMode::Normal)
        .unwrap()
        .is_none());
    assert_eq!(pane.stack_list_entry_label(true), "👯 [1] my agent");
    assert_eq!(pane.display_title(), "my agent");
    assert!(!render(&mut pane, frame_params(false)).contains('👯'));
    for (blank, omit) in [(true, false), (false, true)] {
        let mut hidden = params();
        hidden.blank_title = blank;
        hidden.omit_title = omit;
        assert!(!render(&mut pane, hidden).contains('👯'));
    }
    for cols in 5..30 {
        let mut geom = pane.current_geom();
        geom.cols.set_inner(cols);
        pane.set_geom(geom);
        let chunks = pane
            .render_frame(ClientId::new(1), params(), InputMode::Normal)
            .unwrap()
            .unwrap()
            .0;
        for chunk in chunks {
            let width: usize = chunk.terminal_characters.iter().map(|c| c.width()).sum();
            assert!(chunk.x + width <= cols, "title overflow at {cols} columns");
        }
    }
}

#[test]
fn frames_are_cached_per_client_and_borderless_frames_are_not_cached() {
    let client = ClientId::new(1);
    let other = ClientId::new(2);
    let mut pane = agent_pane();
    let render = |pane: &mut TerminalPane, client| {
        pane.render_frame(client, frame_params(true), InputMode::Normal)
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
}

#[test]
fn title_only_frame_effect_changes_invalidate_the_cache() {
    for (color, changes_output) in [
        (PaletteColor::Rgb((127, 142, 157)), true),
        // An effect matching the ordinary ribbon foreground leaves the output
        // unchanged, but toggling the effect must still invalidate the cached frame.
        (PaletteColor::Rgb((255, 255, 255)), false),
    ] {
        let mut pane = agent_pane();
        let client = ClientId::new(1);
        let render = |pane: &mut TerminalPane, active| {
            let mut params = frame_params(true);
            params.titles_style = true;
            params.should_draw_pane_frames = false;
            for ribbon in [
                &mut params.style.colors.ribbon_selected,
                &mut params.style.colors.ribbon_unselected,
            ] {
                ribbon.background = PaletteColor::Rgb((0, 0, 0));
                ribbon.base = PaletteColor::Rgb((255, 255, 255));
            }
            params.color = Some(color);
            params.use_frame_color_for_title = active;
            pane.render_frame(client, params, InputMode::Normal)
                .unwrap()
                .map(|(chunks, _)| {
                    chunks
                        .into_iter()
                        .flat_map(|chunk| chunk.terminal_characters)
                        .collect::<Vec<_>>()
                })
        };
        let ordinary = render(&mut pane, false).unwrap();
        assert!(render(&mut pane, false).is_none());
        let effect = render(&mut pane, true).unwrap();
        assert_eq!(ordinary != effect, changes_output, "effect color={color:?}");
        assert!(render(&mut pane, true).is_none());
        assert_eq!(render(&mut pane, false).unwrap(), ordinary);
        assert!(render(&mut pane, false).is_none());
    }
}

#[test]
fn terminal_pane_grid_shows_ab_around_captured_apc() {
    let mut fake_win_size = PaneGeom::default();
    fake_win_size.cols.set_inner(121);
    fake_win_size.rows.set_inner(20);
    let pid = 1;
    let style = Style::default();
    let sixel_image_store = Rc::new(RefCell::new(SixelImageStore::default()));
    let terminal_emulator_colors = Rc::new(RefCell::new(Palette::default()));
    let terminal_emulator_color_codes = Rc::new(RefCell::new(HashMap::new()));
    let debug = false;
    let arrow_fonts = true;
    let styled_underlines = true;
    let osc8_hyperlinks = true;
    let explicitly_disable_kitty_keyboard_protocol = false;
    let mut terminal_pane = TerminalPane::new(
        crate::TerminalId::new(pid),
        fake_win_size,
        style,
        0,
        String::new(),
        None,
        None,
        None,
        &PaneEnvironment {
            sixel_image_store,
            terminal_emulator_colors,
            terminal_emulator_color_codes,
            debug,
            arrow_fonts,
            styled_underlines,
            osc8_hyperlinks,
            explicitly_disable_kitty_keyboard_protocol,
            ..PaneEnvironment::default()
        },
    );
    terminal_pane.handle_pty_bytes(Vec::from(&b"A\x1b_Gq=2,a=d,d=A\x1b\\B"[..]));
    assert_snapshot!(format!("{:?}", terminal_pane.grid));
    assert_eq!(terminal_pane.grid.kitty_commands_handled(), 1);
}

fn apc_b64(control: &str, payload: &[u8]) -> Vec<u8> {
    use base64::Engine as _;
    let payload = base64::engine::general_purpose::STANDARD.encode(payload);
    let separator = if payload.is_empty() { "" } else { ";" };
    format!("\x1b_G{control}{separator}{payload}\x1b\\").into_bytes()
}

#[test]
fn agent_double_escape_frame_prefix_restores_title_and_respects_geometry() {
    let client = crate::ClientId::new(1);
    let other = crate::ClientId::new(2);
    let mut pane = agent_pane();
    pane.update_name("my agent");
    let render = |pane: &mut TerminalPane, client, params| {
        pane.render_frame(client, params, InputMode::Normal)
            .unwrap()
            .map(|(chunks, _)| {
                chunks
                    .into_iter()
                    .filter(|chunk| chunk.y == 0)
                    .flat_map(|chunk| chunk.terminal_characters)
                    .map(|character| character.character)
                    .collect::<String>()
            })
    };
    let normal = render(&mut pane, client, frame_params(true)).unwrap();
    pane.set_pending_agent_escape_clients([client].into_iter().collect());
    let hinted = render(&mut pane, client, frame_params(true)).unwrap();
    assert!(hinted.contains("Esc again"), "{hinted}");
    assert!(hinted.contains("my agent"), "{hinted}");
    assert!(!render(&mut pane, other, frame_params(true))
        .unwrap()
        .contains("Esc again"));
    pane.set_pending_agent_escape_clients(Default::default());
    assert_eq!(
        render(&mut pane, client, frame_params(true)).unwrap(),
        normal
    );

    pane.set_pending_agent_escape_clients([client].into_iter().collect());
    for blank in [false, true] {
        let mut params = frame_params(true);
        params.omit_title = !blank;
        params.blank_title = blank;
        let hidden = render(&mut pane, client, params).unwrap();
        assert!(!hidden.contains("Esc again"));
        assert!(!hidden.contains("my agent"));
    }
    for cols in [5, 12, 20] {
        let mut geom = pane.current_geom();
        geom.cols.set_inner(cols);
        pane.set_geom(geom);
        let narrow = render(&mut pane, client, frame_params(true)).unwrap();
        assert_eq!(narrow.width(), cols, "{narrow}");
        if cols > 8 {
            assert!(
                narrow.contains("[..]") || narrow.contains("[...]"),
                "{narrow}"
            );
        }
    }
    pane.set_borderless(true);
    assert!(render(&mut pane, client, frame_params(true)).is_none());
}

#[test]
fn recovered_codex_palette_follows_themes_without_repeating_queries() {
    use yinz_terminal::panes::terminal_character::AnsiCode;
    use yinz_types::agent::theme::*;
    let mut pane = agent_pane_with_run(Some(super::Run::Command(RunCommand {
        agent_theme: Some(AgentThemeLaunch {
            launch_id: "codex-run".into(),
            snapshot: AgentThemeSnapshot {
                version: SNAPSHOT_VERSION,
                provider: "codex".into(),
                provider_version: "0.162.1".into(),
                theme: "automatic".into(),
                provenance: vec![],
                availability: Availability::Available,
                definitions: vec![],
                collisions: vec![],
            },
        }),
        ..Default::default()
    })));
    // The pane learns from the answers it gives from the application baseline.
    let mut baseline = yinz_types::style::ApplicationBaseline::default();
    baseline.theme.foreground = (0xcd, 0xce, 0xcf);
    baseline.theme.background = (0x19, 0x23, 0x30);
    pane.update_application_baseline(baseline);
    pane.handle_pty_bytes(b"\x1b]10;?\x07\x1b]11;?\x07".to_vec());
    assert!(pane.drain_forwarded_queries().is_empty());
    assert_eq!(
        pane.drain_messages_to_pty(),
        vec![
            b"\x1b]10;rgb:cdcd/cece/cfcf\x07".to_vec(),
            b"\x1b]11;rgb:1919/2323/3030\x07".to_vec(),
        ]
    );
    let learned = pane.drain_agent_theme_updates().pop().unwrap();
    // Adoption passes the supervisor's command to TerminalPane::new. It has
    // no serialized grid or startup replies from the still-running process.
    let mut adopted = agent_pane_with_run(Some(super::Run::Command(RunCommand {
        agent_theme: Some(AgentThemeLaunch {
            launch_id: learned.launch_id,
            snapshot: learned.snapshot.unwrap(),
        }),
        ..Default::default()
    })));
    adopted.handle_pty_bytes(b"\x1b[48;2;52;61;72mC\x1b[38;2;57;59;62;48;2;99;168;248mS".to_vec());
    for (fg, bg, surface) in [
        ((205, 206, 207), (25, 35, 48), (39, 49, 61)),
        ((20, 20, 20), (255, 255, 255), (236, 236, 236)),
    ] {
        let mut style = Style::default();
        style.colors.text_unselected.base = PaletteColor::Rgb(fg);
        style.colors.text_unselected.background = PaletteColor::Rgb(bg);
        style.colors.text_selected.base = PaletteColor::Rgb(fg);
        style.colors.text_selected.background = PaletteColor::Rgb(bg);
        adopted.grid.update_theme(style.colors);
        let chunks = adopted.grid.render(0, 0, &style).unwrap().unwrap().0;
        let mut found = 0;
        for chunk in chunks {
            for cell in &chunk.terminal_characters {
                let mapped = chunk.application_styles(*cell.styles);
                match cell.character {
                    'C' => {
                        assert_eq!(mapped.background, Some(AnsiCode::RgbCode(surface)));
                        found += 1;
                    },
                    'S' => {
                        assert_eq!(mapped.foreground, Some(AnsiCode::RgbCode(fg)));
                        assert_eq!(mapped.background, Some(AnsiCode::RgbCode(bg)));
                        found += 1;
                    },
                    _ => {},
                }
            }
        }
        assert_eq!(found, 2);
    }
    assert!(adopted.drain_agent_theme_updates().is_empty());
    assert!(adopted.drain_forwarded_queries().is_empty());
}

fn green_agent_snapshot() -> yinz_types::agent::theme::AgentThemeSnapshot {
    use yinz_types::agent::theme::*;
    AgentThemeSnapshot {
        version: SNAPSHOT_VERSION,
        provider: "claude".into(),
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
    }
}

#[test]
fn osc_overflow_releases_agent_colors_only_on_matching_pause_or_end() {
    use yinz_terminal::panes::terminal_character::{AnsiCode, NamedColor};
    use yinz_types::agent::theme::{AgentThemeEvent, EVENT_VERSION};
    use JobMarker::*;

    let mut style = Style::default();
    style.colors.exit_code_success.base = PaletteColor::Rgb((11, 22, 33));
    let mapped = Some(AnsiCode::RgbCode((11, 22, 33)));
    let green = Some(AnsiCode::NamedColor(NamedColor::Green));
    for (mut tail, expected, paused) in [
        (theme_marker("job", Pause), green, 1),
        (theme_marker("job", End), green, 0),
        (theme_marker("other", Pause), mapped, 0),
        (theme_marker("other", End), mapped, 0),
        (theme_marker("other", Start), mapped, 0),
    ] {
        let mut pane = agent_pane();
        pane.grid.update_theme(style.colors);
        pane.handle_pty_bytes(theme_marker("job", Start));
        pane.grid.apply_agent_theme_event(AgentThemeEvent {
            version: EVENT_VERSION,
            launch_id: "job".into(),
            snapshot: Some(green_agent_snapshot()),
        });
        pane.handle_pty_bytes(b"\x1b[32mA\x1b]52;c;".to_vec());
        pane.handle_pty_bytes(vec![b'A'; 16 * 1024 * 1024]);
        tail.extend_from_slice(b"\x1b[32mS\x1b]52;c;bmV3\x07");
        pane.handle_pty_bytes(tail);
        assert_eq!(pane.drain_clipboard_updates(), ["new"]);
        let chunks = pane.grid.render(0, 0, &style).unwrap().unwrap().0;
        let mut colors = Vec::new();
        for chunk in chunks {
            for cell in &chunk.terminal_characters {
                if matches!(cell.character, 'A' | 'S') {
                    let color = chunk.application_styles(*cell.styles).foreground;
                    colors.push((cell.character, color));
                }
            }
        }
        assert_eq!(colors, [('A', mapped), ('S', expected)]);
        let (_, metadata) = pane.serialize_handoff(None, usize::MAX).unwrap();
        assert_eq!(metadata.unwrap().paused.len(), paused);
    }
}

#[test]
fn agent_exit_notification_preserves_palette_for_pending_pty_output() {
    use yinz_terminal::panes::terminal_character::AnsiCode;
    use yinz_types::agent::theme::*;

    let mut pane = agent_pane();
    let mut style = Style::default();
    style.colors.exit_code_success.base = PaletteColor::Rgb((11, 22, 33));
    pane.grid.update_theme(style.colors);
    let snapshot = green_agent_snapshot();
    pane.grid.apply_agent_theme_event(AgentThemeEvent {
        version: EVENT_VERSION,
        launch_id: "exiting".into(),
        snapshot: Some(snapshot.clone()),
    });
    pane.hold(
        Some(0),
        false,
        RunCommand {
            agent_theme: Some(AgentThemeLaunch {
                launch_id: "exiting".into(),
                snapshot,
            }),
            ..Default::default()
        },
    );
    pane.handle_pty_bytes(b"\x1b[32mL".to_vec());
    pane.grid.apply_agent_theme_event(AgentThemeEvent {
        version: EVENT_VERSION,
        launch_id: "exiting".into(),
        snapshot: None,
    });
    let chunks = pane.grid.render(0, 0, &style).unwrap().unwrap().0;
    let chunk = chunks
        .iter()
        .find(|c| c.terminal_characters.iter().any(|c| c.character == 'L'))
        .unwrap();
    let character = chunk
        .terminal_characters
        .iter()
        .find(|c| c.character == 'L')
        .unwrap();
    assert_eq!(
        chunk.application_styles(*character.styles).foreground,
        Some(AnsiCode::RgbCode((11, 22, 33)))
    );
    let (_, metadata) = pane.serialize_handoff(None, usize::MAX).unwrap();
    assert!(metadata.unwrap().active.is_none());
    let Some(super::Run::Command(command)) = &pane.invoked_with else {
        panic!("held command missing")
    };
    assert!(command.agent_theme.is_none());
}

#[test]
fn starting_an_agent_reservation_clears_the_banner_and_preserves_output_on_resize() {
    let mut pane = agent_pane();
    pane.hold(None, true, RunCommand::default());
    assert!(pane.banner.is_some());

    let command = RunCommand {
        command: "codex".into(),
        ..Default::default()
    };
    let settings = AgentSettings::new(Some("gpt-5"), Some("high"));
    pane.set_launch_command(command.clone(), settings.clone());
    assert_eq!(pane.agent_settings(), &settings);
    assert!(!pane.is_held());
    assert_eq!(pane.invoked_with, Some(super::Run::Command(command)));
    assert!(pane.grid.dump_screen(false).trim().is_empty());

    pane.handle_pty_bytes(b"provider output survives resize\r\n".to_vec());
    assert!(pane
        .grid
        .dump_screen(false)
        .contains("provider output survives resize"));
    for (cols, rows) in [(90, 24), (70, 18)] {
        pane.set_geom(geom_at(0, 0, cols, rows));
        let screen = pane.grid.dump_screen(false);
        assert!(
            screen.contains("provider output survives resize"),
            "{screen}"
        );
        assert!(!screen.contains("Waiting to start"), "{screen}");
    }
}

#[test]
fn installing_an_agent_launch_remembers_identity_for_restart_without_reports() {
    use yinz_types::agent::control::AgentRestartSession;

    let mut pane = agent_pane();
    pane.hold(None, true, RunCommand::default());
    assert!(pane.agent_info().is_none());
    assert!(!pane.was_an_agent());
    assert!(pane.last_agent_kind().is_none());

    let command = RunCommand {
        command: "env".into(),
        args: vec!["YINZ_AGENT_PANE=1".into(), "codex".into()],
        cwd: Some("/work".into()),
        hold_on_close: true,
        ..Default::default()
    };
    pane.set_launch_command(command.clone(), Default::default());
    assert!(pane.was_an_agent());
    assert_eq!(pane.last_agent_kind(), Some("codex"));
    assert_eq!(pane.last_agent_cwd(), Some("/work"));
    assert_eq!(pane.agent_info().unwrap().state, AgentState::Busy);

    // The provider exits before it sends any agent reports.
    pane.hold(Some(1), false, command.clone());
    assert_eq!(pane.agent_info().unwrap().state, AgentState::Exited);
    assert!(pane.was_an_agent());
    assert_eq!(pane.last_agent_kind(), Some("codex"));
    assert_eq!(
        pane.agent_restart_command(AgentRestartSession::Fresh, None)
            .unwrap(),
        command
    );
}

#[test]
fn agent_restart_is_fresh_and_keeps_command_metadata() {
    let mut pane = agent_pane();
    pane.set_agent_info(Some(AgentInfo {
        kind: "codex".into(),
        state: AgentState::Busy,
        source: AgentSource::Reported,
        session_id: Some("old-session".into()),
        run_id: Some("old-run".into()),
        detail: Some("old task".into()),
        waiting_on: Some("old question".into()),
        wait_reason: None,
        wait_needs_a_person: true,
        cwd: Some("/work".into()),
    }));
    let command = RunCommand {
        command: "codex".into(),
        args: vec!["--model".into(), "chosen".into(), "original prompt".into()],
        cwd: Some("/work".into()),
        target: yinz_types::command::PaneTarget::Ssh {
            host: "build-box".into(),
        },
        ..Default::default()
    };
    pane.hold(None, true, command.clone());
    assert_eq!(
        pane.rerun(),
        Some(command.clone()),
        "first held launch retains its prompt"
    );
    let mut expected = command.clone();
    expected.args.pop();
    let mut held = command;
    for _ in 0..2 {
        pane.hold(Some(0), false, held);
        held = pane.rerun().unwrap();
        assert_eq!(held, expected);
        assert_eq!(
            pane.invoked_with,
            Some(super::Run::Command(expected.clone()))
        );
        let agent = pane.agent_info().unwrap();
        assert_eq!(agent.state, AgentState::Busy);
        assert_eq!(agent.cwd.as_deref(), Some("/work"));
        assert!(agent.session_id.is_none() && agent.run_id.is_none());
        assert!(agent.detail.is_none() && agent.waiting_on.is_none());
        assert!(!agent.wait_needs_a_person);
    }
}

#[test]
fn same_command_fresh_replacement_clears_remembered_agent_session() {
    use yinz_types::agent::control::AgentRestartSession;
    use yinz_types::data::{OriginatingPlugin, AGENT_PANE_CONTEXT};

    for plugin_marker in [false, true] {
        let command = if plugin_marker {
            RunCommand {
                command: "claude".into(),
                originating_plugin: Some(OriginatingPlugin::new(
                    yinz_types::internal_ids::PluginId::new(2),
                    ClientId::new(1),
                    std::collections::BTreeMap::from([(
                        AGENT_PANE_CONTEXT.into(),
                        "claude".into(),
                    )]),
                )),
                ..Default::default()
            }
        } else {
            RunCommand {
                command: "env".into(),
                args: vec!["YINZ_AGENT_PANE=1".into(), "claude".into()],
                ..Default::default()
            }
        };
        let mut pane = agent_pane_with_run(Some(super::Run::Command(command.clone())));
        let mut reported = pane.agent_info().unwrap().clone();
        reported.source = AgentSource::Reported;
        reported.session_id = Some("old".into());
        pane.set_agent_info(Some(reported.clone()));
        pane.hold(Some(0), false, command.clone());
        assert_eq!(pane.last_agent_session_id(), Some("old"));
        pane.set_last_hook_at_ms(123);
        assert_eq!(
            pane.respawn(Some(command.clone()), false),
            Some(command.clone())
        );
        assert_eq!(pane.agent_info().unwrap().source, AgentSource::Spawned);
        assert_eq!(pane.agent_info().unwrap().session_id, None);
        assert_eq!(pane.last_agent_session_id(), None);
        assert_eq!(pane.last_hook_at_ms(), None);

        pane.hold(Some(1), false, command);
        assert_eq!(
            pane.agent_restart_command(AgentRestartSession::Resume, None)
                .unwrap_err(),
            "agent pane has no remembered session id"
        );
        reported.session_id = Some("new".into());
        pane.set_agent_info(Some(reported));
        assert_eq!(pane.last_agent_session_id(), Some("new"));
        let resumed = pane
            .agent_restart_command(AgentRestartSession::Resume, None)
            .unwrap();
        assert!(resumed.args.ends_with(&["--resume".into(), "new".into()]));
    }
}

#[test]
fn restart_refusal_keeps_held_state_and_explicit_replacements_work() {
    let mut pane = agent_pane();
    pane.record_agent_input(false);
    pane.set_agent_info(Some(AgentInfo {
        kind: "codex".into(),
        state: AgentState::Busy,
        source: AgentSource::Reported,
        session_id: Some("old-session".into()),
        run_id: Some("old-run".into()),
        detail: Some("old task".into()),
        waiting_on: Some("old question".into()),
        wait_reason: None,
        wait_needs_a_person: true,
        cwd: Some("/work".into()),
    }));
    let command = RunCommand {
        command: "codex".into(),
        args: vec!["--unknown".into(), "prompt".into()],
        ..Default::default()
    };
    pane.hold(Some(7), false, command.clone());
    let held = pane.is_held.clone();
    let agent = pane.agent.clone();
    let info = crate::pane::pane_info_for_pane(&pane.pid(), &pane, &HashMap::new());
    assert!(info
        .process
        .restart_error
        .as_deref()
        .unwrap()
        .contains("--unknown"));
    assert_eq!(pane.is_held, held);
    assert_eq!(pane.agent, agent);
    assert!(pane.rerun().is_none());
    assert_eq!(pane.agent_input_revision(), 1);
    assert_eq!(pane.agent, agent);
    assert_eq!(pane.restart_error(), info.process.restart_error);
    assert_eq!(pane.is_held, held);
    assert_eq!(pane.exit_status(), Some(7));
    assert!(pane.pane_frame_color_override.is_some());
    assert_eq!(
        pane.respawn(Some(command.clone()), false),
        Some(command.clone())
    );
    assert_eq!(pane.agent_input_revision(), 0);
    pane.was_an_agent = false;
    pane.agent = None;
    pane.hold(Some(0), false, command.clone());
    assert_eq!(pane.rerun(), Some(command), "ordinary reruns are unchanged");
}

#[test]
fn respawn_resets_input_revision_only_when_the_restart_succeeds() {
    for keep_scrollback in [false, true] {
        for replace in [false, true] {
            let mut pane = agent_pane();
            let command = RunCommand {
                command: "codex".into(),
                ..Default::default()
            };
            let replacement = replace.then(|| command.clone());
            assert!(pane.agent_input_at().is_none());
            let before = std::time::Instant::now();
            pane.record_agent_input(true);
            pane.record_agent_input(false);
            assert_eq!(pane.agent_enter_revision(), 1);
            let input_at = pane.agent_input_at().unwrap();
            assert!(input_at >= before);
            assert!(pane.respawn(replacement.clone(), keep_scrollback).is_none());
            assert_eq!(pane.agent_input_revision(), 2);
            assert_eq!(pane.agent_enter_revision(), 1);

            pane.hold(Some(0), false, command.clone());
            pane.set_warp_pending(true);
            assert!(pane.respawn(replacement.clone(), keep_scrollback).is_none());
            assert_eq!(pane.agent_input_revision(), 2);
            assert_eq!(pane.agent_enter_revision(), 1);
            pane.set_warp_pending(false);
            assert_eq!(pane.agent_input_at(), Some(input_at));
            assert_eq!(pane.respawn(replacement, keep_scrollback), Some(command));
            assert_eq!(pane.agent_input_revision(), 0);
            assert!(pane.agent_input_at().is_none());
            assert_eq!(pane.agent_enter_revision(), 0);
        }
    }
}

#[test]
fn dragging_a_selection_past_the_edge_scrolls_further_the_further_it_goes() {
    // One line per interval regardless of the pointer's distance made selecting a long
    // scrollback take seconds; the overshoot now sets the step, capped at ten.
    let mut fake_win_size = PaneGeom::default();
    fake_win_size.cols.set_inner(40);
    fake_win_size.rows.set_inner(20);
    let mut terminal_pane = TerminalPane::new(
        crate::TerminalId::new(1),
        fake_win_size,
        Style::default(),
        0,
        String::new(),
        None,
        None,
        None,
        &PaneEnvironment {
            arrow_fonts: true,
            styled_underlines: true,
            osc8_hyperlinks: true,
            ..PaneEnvironment::default()
        },
    );
    let mut text = String::new();
    for i in 0..60 {
        writeln!(&mut text, "\rline {}", i + 1).unwrap();
    }
    terminal_pane.handle_pty_bytes(text.into_bytes());
    let client_id = crate::ClientId::new(1);
    let interval_elapsed = || std::time::Instant::now() - std::time::Duration::from_millis(50);
    let lines_scrolled_up = |pane: &TerminalPane| pane.grid.scrollback_position_and_length().0;
    terminal_pane.start_selection(&yinz_types::position::Position::new(5, 0), client_id);

    terminal_pane.selection_scrolled_at = interval_elapsed();
    terminal_pane.update_selection(&yinz_types::position::Position::new(-8, 0), client_id);
    assert_eq!(
        lines_scrolled_up(&terminal_pane),
        8,
        "eight lines above the pane: eight up"
    );

    terminal_pane.selection_scrolled_at = interval_elapsed();
    terminal_pane.update_selection(&yinz_types::position::Position::new(-50, 0), client_id);
    assert_eq!(
        lines_scrolled_up(&terminal_pane),
        18,
        "capped at ten per step"
    );

    terminal_pane.selection_scrolled_at = interval_elapsed();
    terminal_pane.update_selection(&yinz_types::position::Position::new(22, 0), client_id);
    assert_eq!(
        lines_scrolled_up(&terminal_pane),
        15,
        "three lines below the pane: three down"
    );
}

#[test]
fn stacked_pane_right_boundaries_stop_at_viewport_top() {
    use crate::ui::boundaries::Boundaries;
    use yinz_types::pane_size::{Dimension, Viewport};

    for (x, y) in [(0, 0), (4, 3)] {
        let viewport = Viewport {
            x,
            y,
            cols: 100,
            rows: 30,
        };
        for (expanded, expected_edges) in [
            (None, ["││││┘", "┐││││┘"]),
            (Some(0), ["┐│││┤┤┘", "┐┤│││┤┤┘"]),
            (Some(1), ["┐┤│││┤┘", "┐┤┤│││┤┘"]),
            (Some(2), ["┐┤┤│││┘", "┐┤┤┤│││┘"]),
        ] {
            for (y_offset, expected_edge) in [0, 3].into_iter().zip(expected_edges) {
                let mut boundaries = Boundaries::new(viewport);
                let mut pane_y = y + y_offset;
                let pane_count = if expanded.is_some() { 3 } else { 1 };
                for index in 0..pane_count {
                    let collapsed = expanded.is_some_and(|expanded| index != expanded);
                    let under = expanded.is_some_and(|expanded| index > expanded);
                    let mut pane = agent_pane();
                    let mut geom = pane.current_geom();
                    geom.x = x + 2;
                    geom.y = pane_y;
                    geom.cols.set_inner(10);
                    geom.stacked = expanded.map(|_| 0);
                    if collapsed {
                        geom.rows = Dimension::fixed(1);
                    } else {
                        geom.rows.set_inner(5);
                    }
                    pane.set_geom(geom);
                    pane.set_content_offset(Offset {
                        top: usize::from(expanded.is_some() && !collapsed),
                        bottom: 1,
                        right: 1,
                        left: 0,
                    });
                    boundaries.add_rect(
                        &pane,
                        None,
                        None,
                        index == 0,
                        index == pane_count - 1,
                        under,
                        false,
                    );
                    pane_y += geom.rows.as_usize();
                }
                let mut right_edge: Vec<_> = boundaries
                    .render(None)
                    .unwrap()
                    .into_iter()
                    .filter(|chunk| chunk.x == x + 11)
                    .map(|chunk| (chunk.y, chunk.terminal_characters[0].character))
                    .collect();
                right_edge.sort_unstable();
                let first_row = y + y_offset.saturating_sub(1);
                let expected: Vec<_> = expected_edge
                    .chars()
                    .enumerate()
                    .map(|(row, glyph)| (first_row + row, glyph))
                    .collect();
                assert_eq!(
                    right_edge, expected,
                    "{viewport:?}, {expanded:?}, {y_offset}"
                );
            }
        }
    }
}

#[test]
fn frame_and_boundary_backgrounds_match_terminal_themes_and_ignore_application_overrides() {
    use crate::panes::terminal_character::AnsiCode;
    use crate::ui::boundaries::Boundaries;
    use yinz_types::pane_size::Viewport;

    for (name, source) in [
        (
            "tokyo-night",
            include_str!("../../../../yinz-config/assets/themes/tokyo-night.kdl"),
        ),
        (
            "dracula",
            include_str!("../../../../yinz-config/assets/themes/dracula.kdl"),
        ),
        (
            "molokai-dark",
            include_str!("../../../../yinz-config/assets/themes/molokai-dark.kdl"),
        ),
    ] {
        let themes = yinz_config::theme::Themes::from_string(source, false).unwrap();
        let theme = themes.get_theme(name).unwrap();
        let style = Style {
            terminal: theme.terminal,
            colors: theme.palette,
            ..Style::default()
        };
        let terminal = theme.terminal.unwrap();
        let background = Some(AnsiCode::RgbCode(terminal.background));
        let mut pane = agent_pane();
        let host_colors = pane.host_colors();
        pane.update_theme(theme.palette);
        pane.update_terminal_theme(theme.terminal);
        pane.set_content_offset(Offset::frame(1));
        pane.handle_pty_bytes(b"content".to_vec());
        let (chunks, _, _, _) = pane.render(None).unwrap().unwrap();
        assert!(!chunks.is_empty(), "{name}");
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.pane_default_bg == background),
            "{name}"
        );

        for application_override in [false, true] {
            if application_override {
                pane.handle_pty_bytes(b"\x1b]11;#010203\x07".to_vec());
                let (chunks, _, _, _) = pane.render(None).unwrap().unwrap();
                assert!(!chunks.is_empty());
                assert!(chunks
                    .iter()
                    .all(|chunk| chunk.pane_default_bg == Some(AnsiCode::RgbCode((1, 2, 3)))));
                pane.invalidate_frame(ClientId::new(1));
            }
            assert_eq!(pane.host_colors(), host_colors);
            let mut params = frame_params(false);
            params.style = style;
            params.content_offset = pane.get_content_offset();
            let (frame, _) = pane
                .render_frame(ClientId::new(1), params, InputMode::Normal)
                .unwrap()
                .unwrap();
            assert!(!frame.is_empty());
            assert!(
                frame
                    .iter()
                    .all(|chunk| chunk.pane_default_bg == background),
                "{name}"
            );

            let mut boundaries = Boundaries::new(Viewport {
                x: 0,
                y: 0,
                cols: 100,
                rows: 30,
            });
            boundaries.add_rect(&pane, None, style.chrome_colors(), true, true, false, false);
            let boundary = boundaries.render(None).unwrap();
            assert!(!boundary.is_empty());
            assert!(
                boundary
                    .iter()
                    .flat_map(|chunk| &chunk.terminal_characters)
                    .all(|character| character.styles.background == background),
                "{name}"
            );
        }
    }
}

#[test]
fn terminal_frames_keep_the_calculated_fade_color() {
    use crate::panes::terminal_character::AnsiCode;

    let mut pane = agent_pane();
    pane.flash_pane_frame_color_override(std::time::Instant::now());
    for color in [Some(PaletteColor::Rgb((30, 40, 50))), None] {
        let mut params = frame_params(false);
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
fn changing_provider_does_not_inherit_another_providers_session() {
    for kind in ["claude", "codex", "pi", "muse", "agy"] {
        for clear_record in [false, true] {
            let mut pane = agent_pane();
            let mut previous = AgentInfo {
                kind: if kind == "claude" { "codex" } else { "claude" }.into(),
                state: AgentState::Busy,
                source: AgentSource::Reported,
                session_id: Some("old-session".into()),
                run_id: None,
                detail: None,
                waiting_on: None,
                wait_reason: None,
                wait_needs_a_person: false,
                cwd: None,
            };
            pane.set_agent_info(Some(previous.clone()));
            if clear_record {
                pane.set_agent_info(None);
            }
            previous.kind = kind.into();
            previous.session_id = None;
            pane.set_agent_info(Some(previous));
            assert_eq!(pane.last_agent_session_id(), None, "{kind}/{clear_record}");
        }
    }
}

#[test]
fn reusing_an_agent_pane_for_a_non_agent_clears_its_session_memory() {
    let mut pane = agent_pane_with_run(Some(super::Run::Command(RunCommand {
        command: "env".into(),
        args: vec!["YINZ_AGENT_PANE=1".into(), "claude".into()],
        ..Default::default()
    })));
    let mut reported = pane.agent_info().unwrap().clone();
    reported.session_id = Some("old-session".into());
    pane.set_agent_info(Some(reported));
    pane.set_agent_info(None);
    pane.hold(
        Some(0),
        false,
        RunCommand {
            command: "claude".into(),
            ..Default::default()
        },
    );
    pane.respawn(
        Some(RunCommand {
            command: "/usr/bin/true".into(),
            ..Default::default()
        }),
        false,
    )
    .unwrap();
    let info = crate::pane::pane_info_for_pane(&pane.pid(), &pane, &HashMap::new());
    assert!(info.process.agent.is_none());
    assert!(info.process.last_agent_session_id.is_none());
    assert!(!pane.was_an_agent());
}

#[test]
fn focus_emoji_follows_focus_without_renaming_the_pane() {
    let mut pane = agent_pane();
    pane.update_name("my pane");
    for focused in [false, true, false] {
        let rendered: String = pane
            .render_frame(ClientId::new(1), frame_params(focused), InputMode::Normal)
            .unwrap()
            .unwrap()
            .0
            .into_iter()
            .flat_map(|chunk| chunk.terminal_characters)
            .map(|character| character.character)
            .collect();
        assert_eq!(rendered.contains('👇'), focused);
        assert_eq!(pane.display_title(), "my pane");
        assert!(pane
            .render_frame(ClientId::new(1), frame_params(focused), InputMode::Normal)
            .unwrap()
            .is_none());
    }
}

#[test]
fn resurrected_agent_retry_preserves_session_but_explicit_fresh_clears_it() {
    use yinz_types::agent::control::AgentRestartSession;
    let command = RunCommand {
        command: "claude".into(),
        hold_on_close: true,
        resume_agent: Some(
            AgentInfo {
                kind: "claude".into(),
                state: AgentState::Exited,
                source: AgentSource::Reported,
                detail: None,
                waiting_on: None,
                wait_reason: None,
                wait_needs_a_person: false,
                cwd: None,
                session_id: Some("saved".into()),
                run_id: None,
            }
            .into(),
        ),
        ..Default::default()
    };
    let mut pane = agent_pane_with_run(Some(super::Run::Command(command.clone())));
    pane.hold(Some(1), false, command.clone());
    let fresh = pane
        .agent_restart_command(AgentRestartSession::Fresh, Some("new task"))
        .unwrap();
    assert!(fresh.resume_agent.is_none());
    assert!(fresh.args.contains(&"new task".to_owned()));
    assert_eq!(pane.respawn(None, true), Some(command.clone()));

    // A conversation change reported while running is what the next retry resumes.
    let mut agent = pane.agent_info().unwrap().clone();
    agent.session_id = Some("rotated".into());
    pane.set_agent_info(Some(agent));
    pane.hold(Some(1), false, command);
    let retried = pane.respawn(None, true).unwrap();
    assert_eq!(
        retried.resume_agent.unwrap().agent.session_id.as_deref(),
        Some("rotated")
    );
}

/// A pane whose agent was restored from a saved session, and the command that did it.
fn restored_agent(session: &str, cwd: &str) -> (TerminalPane, RunCommand) {
    let command = RunCommand {
        command: "claude".into(),
        hold_on_close: true,
        resume_agent: Some(agent_at(session, cwd).into()),
        ..Default::default()
    };
    let run = super::Run::Command(command.clone());
    (agent_pane_with_run(Some(run)), command)
}

fn agent_at(session: &str, cwd: &str) -> AgentInfo {
    AgentInfo {
        kind: "claude".into(),
        state: AgentState::Busy,
        source: AgentSource::Reported,
        detail: None,
        waiting_on: None,
        wait_reason: None,
        wait_needs_a_person: false,
        cwd: Some(cwd.into()),
        session_id: Some(session.into()),
        run_id: None,
    }
}

#[test]
fn restored_launch_settings_survive_conversation_changes_but_not_replacement() {
    let (_, mut command) = restored_agent("saved", "/work");
    let settings = AgentSettings::new(Some("opus"), Some("high"));
    command.resume_agent.as_mut().unwrap().launch_settings = settings.clone();
    let mut pane = agent_pane_with_run(Some(super::Run::Command(command.clone())));
    assert_eq!(pane.agent_settings(), &settings);
    pane.update_agent_settings(&AgentSettings::new(None, Some("low")));
    pane.hold(Some(1), false, command.clone());
    assert_eq!(pane.agent_settings().summary(), "opus · low");
    assert_eq!(pane.respawn(None, true), Some(command.clone()));
    assert_eq!(pane.agent_settings(), &settings);
    assert_eq!(pane.last_agent_session_id(), Some("saved"));
    assert_eq!(pane.agent_start_cwd(), Some("/work"));
    pane.update_agent_settings(&AgentSettings::new(None, Some("low")));
    pane.set_agent_info(Some(agent_at("new", "/work")));
    assert_eq!(pane.agent_settings(), &settings);
    pane.hold(Some(0), false, command);
    let other = RunCommand {
        command: "bash".into(),
        ..Default::default()
    };
    pane.respawn(Some(other), false).unwrap();
    assert!(pane.agent_settings().is_empty());
    assert!(pane.launch_settings().is_empty());
}

#[test]
fn agent_settings_follow_the_conversation_across_partial_reports() {
    let mut pane = agent_pane();
    pane.set_agent_info(Some(agent_at("first", "/work")));
    pane.update_agent_settings(&AgentSettings::new(Some("opus"), None));
    pane.set_agent_info(Some(agent_at("first", "/other")));
    pane.update_agent_settings(&AgentSettings::new(None, Some("high")));
    assert_eq!(pane.agent_settings().summary(), "opus · high");
    pane.set_agent_info(Some(agent_at("second", "/work")));
    assert!(pane.agent_settings().is_empty());
}

#[test]
fn a_rerun_resumes_in_the_folder_where_the_conversation_started() {
    let (mut pane, mut command) = restored_agent("saved", "/work");
    for (session, cwd, expected) in [
        ("saved", "/work/inner", "/work"),
        // The rerun has not reported yet.
        ("saved", "/work/inner", "/work"),
        ("cleared", "/other", "/other"),
        ("cleared", "/other/inner", "/other"),
    ] {
        pane.set_agent_info(Some(agent_at(session, cwd)));
        assert_eq!(pane.last_agent_cwd(), Some(cwd));
        pane.hold(Some(1), false, command);
        command = pane.respawn(None, true).unwrap();
        let resumed = command.resume_agent.clone().unwrap().agent;
        assert_eq!(resumed.session_id.as_deref(), Some(session));
        assert_eq!(resumed.cwd.as_deref(), Some(expected), "{session} {cwd}");
    }
}

#[test]
fn the_start_folder_is_forgotten_with_its_conversation() {
    let moved = || {
        let (mut pane, command) = restored_agent("saved", "/work");
        pane.set_agent_info(Some(agent_at("saved", "/work/inner")));
        assert_eq!(pane.agent_start_cwd(), Some("/work"));
        (pane, command)
    };
    let (mut fresh, _) = moved();
    fresh.clear_agent_session_id();
    let (mut replaced, command) = moved();
    replaced.hold(Some(1), false, command.clone());
    let replacement = RunCommand {
        resume_agent: None,
        ..command
    };
    replaced.respawn(Some(replacement), true).unwrap();
    let (mut other_kind, _) = moved();
    other_kind.set_agent_info(Some(AgentInfo {
        kind: "codex".into(),
        session_id: None,
        ..agent_at("", "/elsewhere")
    }));
    for pane in [fresh, replaced, other_kind] {
        assert_eq!(pane.last_agent_session_id(), None);
        assert_eq!(pane.agent_start_cwd(), None);
    }

    // The next conversation can report itself before it reports a folder.
    let (mut unknown, _) = moved();
    unknown.set_agent_info(Some(AgentInfo {
        cwd: None,
        ..agent_at("next", "")
    }));
    assert_eq!(unknown.agent_start_cwd(), None);
}

#[test]
fn migration_keeps_a_known_start_folder_and_leaves_a_missing_one_unknown() {
    let (mut source, _) = restored_agent("saved", "/work");
    source.set_agent_info(Some(agent_at("saved", "/work/inner")));
    let snapshot = source.migration_state().unwrap();
    let mut older = snapshot.clone();
    assert!(older
        .as_object_mut()
        .unwrap()
        .remove("agent_start_cwd")
        .is_some());
    for (snapshot, expected) in [(snapshot, Some("/work")), (older, None)] {
        let mut target = make_terminal_pane_for_bell();
        target.restore_migration_state(snapshot).unwrap();
        assert_eq!(target.last_agent_session_id(), Some("saved"));
        assert_eq!(target.agent_start_cwd(), expected);
        target.set_agent_info(Some(agent_at("saved", "/work/deeper")));
        assert_eq!(target.agent_start_cwd(), expected);
    }
}

#[test]
fn warp_terminal_state_keeps_destination_identity_geometry_and_input_modes() {
    use crate::pane::AdjustedInput;
    use yinz_types::keys::BareKey;
    let mut source = agent_pane();
    source.handle_pty_bytes(b"original normal screen\x1b[3;7H\x1b[?1049h\x1b[?1h\x1b[?1003h\x1b[?1006h\x1b[?2004hFULLSCREEN".to_vec());
    let state = source.terminal_state().unwrap();
    let mut destination = agent_pane();
    destination.pid = crate::TerminalId::new(42);
    destination.rename(b"destination name".to_vec());
    let mut geom = destination.position_and_size();
    geom.cols.set_inner(45);
    geom.rows.set_inner(12);
    geom.x = 9;
    destination.set_geom(geom);
    destination.restore_terminal_state(&state).unwrap();
    assert_eq!(
        destination.pid(),
        yinz_types::pane_id::PaneId::Terminal(crate::TerminalId::new(42))
    );
    assert_eq!(destination.position_and_size(), geom);
    assert_eq!(destination.current_title(), "destination name");
    assert!(destination.supports_bracketed_paste());
    assert!(
        matches!(press_key(&mut destination, BareKey::Up, ClientId::new(1)),
        Some(AdjustedInput::WriteBytesToTerminal(bytes)) if bytes == b"\x1bOA")
    );
    assert_eq!(
        destination.mouse_left_click(&Position::new(2, 3), false),
        source.mouse_left_click(&Position::new(2, 3), false)
    );
    assert!(destination
        .mouse_left_click(&Position::new(2, 3), false)
        .is_some());
    for _ in 0..30 {
        destination.handle_pty_bytes(b"alternate overflow\r\n".to_vec());
    }
    destination.handle_pty_bytes(b"\x1b[?1049l".to_vec());
    let normal = destination.dump_screen(true, None);
    assert!(normal.contains("original normal screen"));
    assert!(!normal.contains("alternate overflow"));
    assert_eq!(destination.grid.cursor_coordinates(), Some((6, 2, true)));
}

#[test]
fn a_fullscreen_pane_that_shrank_without_a_redraw_can_be_transferred() {
    let mut pane = agent_pane();
    pane.handle_pty_bytes(b"\x1b[?1049h\x1b[20;80H".to_vec());
    let mut geom = pane.position_and_size();
    geom.cols.set_inner(40);
    geom.rows.set_inner(10);
    pane.set_geom(geom);

    let state = pane.terminal_state().unwrap();
    let mut destination = agent_pane();
    destination.set_geom(geom);
    destination.restore_terminal_state(&state).unwrap();
    for pane in [&mut pane, &mut destination] {
        pane.handle_pty_bytes(b"\r\nnewest".to_vec());
        assert_eq!(pane.grid.cursor_coordinates(), Some((6, 9, true)));
        assert_eq!(pane.dump_screen(false, None).trim(), "newest");
    }

    let mut invalid: serde_json::Value = serde_json::from_str(&state).unwrap();
    invalid["scroll_region"] = serde_json::json!([0, 10]);
    super::Grid::validate_terminal_state(&invalid.to_string()).unwrap_err();
}

fn assert_same_size_warp_preserves_margins_and_tab_stops(alternate_screen: bool) {
    let mut source = agent_pane();
    if alternate_screen {
        source.handle_pty_bytes(b"\x1b[3g\x1b[4G\x1bH\r\x1b[?1049h".to_vec());
    }
    for row in 1..=20 {
        source.handle_pty_bytes(format!("\x1b[{row};1Hrow {row}").into_bytes());
    }
    // Set a custom scrolling region and replace all default tab stops with column 5.
    source.handle_pty_bytes(b"\x1b[3;10r\x1b[3g\x1b[1;5H\x1bH\x1b[H".to_vec());
    let state = source.terminal_state().unwrap();
    let mut destination = agent_pane();
    destination.restore_terminal_state(&state).unwrap();

    let restored = destination.grid.migration_state().unwrap();
    assert_eq!(restored["scroll_region"], serde_json::json!([2, 9]));
    assert_eq!(restored["horizontal_tabstops"], serde_json::json!([4]));

    destination.handle_pty_bytes(b"\t".to_vec());
    assert_eq!(destination.grid.cursor_coordinates(), Some((4, 0, true)));
    // Linefeed at the bottom margin must scroll only the custom region.
    destination.handle_pty_bytes(b"\x1b[10;1H\n".to_vec());
    let screen = destination.dump_screen(false, None);
    let lines: Vec<_> = screen.lines().collect();
    assert_eq!(lines[0].trim_end(), "row 1");
    assert_eq!(lines[2].trim_end(), "row 4");
    assert_eq!(lines[9].trim_end(), "");
    assert_eq!(lines[10].trim_end(), "row 11");
    if alternate_screen {
        for pane in [&mut source, &mut destination] {
            pane.handle_pty_bytes(b"\x1b[?1049l\r\tX\r\n\tY".to_vec());
            assert_eq!(pane.grid.dump_screen(false), "   X\n   Y");
        }
    }
}

#[test]
fn warp_terminal_state_same_size_preserves_normal_screen_margins_and_tab_stops() {
    assert_same_size_warp_preserves_margins_and_tab_stops(false);
}

#[test]
fn warp_terminal_state_same_size_preserves_alternate_screen_margins_and_tab_stops() {
    assert_same_size_warp_preserves_margins_and_tab_stops(true);
}

#[test]
fn moving_a_pane_keeps_margins_and_tab_stops() {
    let mut pane = agent_pane();
    pane.handle_pty_bytes(b"\x1b[3;10r\x1b[3g\x1b[5G\x1bH".to_vec());
    let mut geom = pane.position_and_size();
    geom.x += 1;
    pane.set_geom(geom);
    let state = pane.grid.migration_state().unwrap();
    assert_eq!(state["scroll_region"], serde_json::json!([2, 9]));
    assert_eq!(state["horizontal_tabstops"], serde_json::json!([4]));
}

#[test]
fn warp_snapshot_refuses_graphics_in_either_screen_buffer() {
    let mut pane = agent_pane();
    pane.handle_pty_bytes(apc_b64("a=t,f=24,s=1,v=1,i=1,q=2", &[255, 0, 0]));
    assert!(pane.terminal_state().unwrap_err().contains("graphics"));
    pane.handle_pty_bytes(b"\x1b[?1049htext-only alternate screen".to_vec());
    assert!(pane.terminal_state().unwrap_err().contains("graphics"));
}

#[test]
fn osc7501_prefers_display_but_preserves_agent_identity_and_completion_state() {
    let mut pane = create_guest_modal_pane();
    let agent = AgentInfo {
        kind: "codex".into(),
        state: AgentState::Busy,
        source: AgentSource::Reported,
        detail: Some("tool".into()),
        waiting_on: None,
        wait_reason: None,
        wait_needs_a_person: false,
        cwd: None,
        session_id: Some("conversation".into()),
        run_id: Some("run".into()),
    };
    pane.set_agent_info(Some(agent.clone()));
    pane.handle_pty_bytes(b"\x1b]7501;state=done:app=codex\x07".to_vec());
    assert_eq!(
        pane.agent_info(),
        Some(&agent),
        "done cannot finish a submission or replace identity"
    );
    assert_eq!(pane.agent_title().state, Some(AgentState::Idle));
    let mut hook = agent.clone();
    hook.state = AgentState::Waiting;
    pane.set_agent_info(Some(hook.clone()));
    assert_eq!(
        pane.agent_title().state,
        Some(AgentState::Idle),
        "same-conversation hook cannot overwrite OSC"
    );
    pane.handle_pty_bytes(b"\x1b]7501;state=clear\x07".to_vec());
    assert_eq!(
        pane.agent_title().state,
        Some(AgentState::Waiting),
        "clear restores retained hook fallback"
    );
    pane.handle_pty_bytes(b"\x1b]7501;state=working\x07".to_vec());
    assert!(!pane.record_agent_input(false));
    assert!(pane.record_agent_input(true));
    assert!(!pane.record_agent_input(true));
    assert_eq!(pane.program_status().records.len(), 1);
    assert_eq!(
        pane.agent_title().state,
        Some(AgentState::Waiting),
        "input retires prior-turn display without proving acceptance"
    );
    assert_eq!(pane.agent_info(), Some(&hook));
}

#[test]
fn osc7501_reports_survive_delayed_foreground_discovery() {
    for report in ["state=idle", "state=blocked:kind=question"] {
        for app in ["", ":app=codex"] {
            let mut pane = agent_pane();
            pane.set_running_program(Some("/bin/bash".into()));
            // A newly started program can report before the next foreground poll.
            pane.handle_pty_bytes(format!("\x1b]7501;{report}{app}\x07").into_bytes());
            let before = pane.program_status();
            assert_eq!(before.records.len(), 1);
            assert!(before.current.is_some());

            pane.set_running_program(Some("/usr/bin/codex".into()));
            assert_eq!(pane.program_status(), before, "{report}{app}");
            pane.set_running_program(Some("/usr/bin/codex".into()));
            assert_eq!(pane.program_status(), before, "{report}{app}");
        }
    }
}

#[test]
fn osc7501_transfer_preserves_records_and_applicability() {
    let mut pane = agent_pane();
    pane.handle_pty_bytes(
        b"\x1b]7501;state=done\x07\x1b]7501;state=blocked:id=worker:kind=auth\x07".to_vec(),
    );
    let before = pane.program_status();
    assert_eq!(before.records.len(), 2);
    let state = pane.terminal_state().unwrap();
    let mut destination = agent_pane();
    let revision = destination.program_status_revision();
    destination.restore_terminal_state(&state).unwrap();
    assert_ne!(destination.program_status_revision(), revision);
    assert_eq!(destination.program_status(), before);
    destination.set_running_program(Some("codex".into()));
    destination.set_running_program(Some("bash".into()));
    assert_eq!(destination.program_status(), before);
    destination.handle_pty_bytes(b"\x1b]133;A\x07".to_vec());
    assert!(destination.program_status().current.is_none());
    assert_eq!(destination.program_status().records.len(), 1);
}

#[test]
fn osc7501_incompatible_child_cannot_hide_compatible_root() {
    let mut pane = agent_pane();
    pane.set_agent_info(Some(AgentInfo {
        kind: "codex".into(),
        state: AgentState::Idle,
        source: AgentSource::Reported,
        detail: None,
        waiting_on: None,
        wait_reason: None,
        wait_needs_a_person: false,
        cwd: None,
        session_id: None,
        run_id: None,
    }));
    pane.handle_pty_bytes(
        b"\x1b]7501;state=working:app=codex\x07\x1b]7501;state=blocked:id=tool:app=terraform\x07"
            .to_vec(),
    );
    assert_eq!(pane.agent_title().state, Some(AgentState::Busy));
    assert_eq!(pane.program_status().current.unwrap().id, None);
    assert_eq!(pane.program_status().records.len(), 2);
    pane.handle_pty_bytes(b"\x1b]7501;state=blocked:id=worker\x07".to_vec());
    let current = pane.program_status().current.unwrap();
    assert_eq!(current.id.as_deref(), Some("worker"));
    assert_eq!(current.app.as_deref(), Some("codex"));
}

#[test]
fn osc7501_frame_status_matches_manifest_with_retained_history() {
    let mut pane = agent_pane();
    for fallback in [AgentState::Busy, AgentState::Waiting, AgentState::Exited] {
        pane.set_agent_info(Some(AgentInfo {
            kind: "codex".into(),
            state: fallback,
            source: AgentSource::Reported,
            detail: None,
            waiting_on: None,
            wait_reason: None,
            wait_needs_a_person: false,
            cwd: None,
            session_id: None,
            run_id: None,
        }));
        for state in ["idle", "working", "done", "blocked", "error"] {
            pane.handle_pty_bytes(format!("\x1b]7501;state={state}:app=codex\x07").into_bytes());
            assert_eq!(
                pane.agent_title().state,
                Some(pane.program_status().agent_state(fallback))
            );
        }
        pane.retire_program_status();
        assert!(!pane.program_status().records.is_empty());
        assert_eq!(pane.agent_title().state, Some(fallback));
    }
}

fn make_web_terminal_pane(cols: usize, rows: usize) -> TerminalPane {
    let mut pane = make_pane_for_ingest();
    let mut geom = pane.geom;
    geom.cols.set_inner(cols);
    geom.rows.set_inner(rows);
    pane.set_geom(geom);
    pane
}

#[test]
fn web_terminal_snapshot_replays_cells_and_cursor_in_xterm() {
    let replay = |cols, prefix: &str, delta: &str| {
        let mut pane = make_web_terminal_pane(cols, 4);
        pane.handle_pty_bytes(prefix.as_bytes().to_vec());
        let snapshot = pane.web_terminal_frame(None).unwrap();
        pane.handle_pty_bytes(delta.as_bytes().to_vec());
        let update = pane.web_terminal_frame(Some(&snapshot.cursor)).unwrap();
        assert!(!update.snapshot);
        (
            cols,
            serde_json::json!(snapshot)["data"].take(),
            serde_json::json!(update)["data"].take(),
            pane.grid.dump_screen(false),
        )
    };
    let cases = serde_json::json!({
        "alternate": replay(8, "normal\x1b[?1049habcdefghij", "\x1b[?1049l"),
        "narrow": replay(8, "12345678", "x"),
        "wide": replay(8, "123456\x1b[31m界\x1b[32m", "x"),
        "emoji": replay(8, "🙂A", "\x1b[1;3H\u{301}B"),
        "charsets": replay(8, "\x1b)0\x1b(A\x0eq", "q\x0f#"),
        "saved": replay(8, "\x1b)0\x1b7\x1b)Babc", "\x1b8\x0eq"),
        "alternate_charset": replay(8, "\x1b(0q\x1b[?1049habc", "\x1b[?1049lq"),
        "tabs": replay(16, "\x1b[3g\x1b[4G\x1bH\r", "\tX\tY"),
        "margin_charset": replay(8, "1234567q\x1b(0", "q"),
        "positioned": replay(8, "12345678\x1b[1;8H", "x"),
    });
    run_xterm_replay(cases);
}

#[test]
fn web_terminal_modes_and_live_alternate_replays_cells_and_cursor_in_xterm() {
    use serde_json::json;

    let replay = |cols, writes: &[(&[u8], bool)]| {
        let mut pane = make_web_terminal_pane(cols, 4);
        let mut cursor = None;
        let mut steps = Vec::new();
        for &(bytes, snapshot) in writes {
            pane.handle_pty_bytes(bytes.to_vec());
            let after = if snapshot { None } else { cursor.as_deref() };
            let frame = pane.web_terminal_frame(after).unwrap();
            assert_eq!(frame.snapshot, snapshot);
            assert!(!frame.snapshot_continues);
            let (x, y, visible) = pane.grid.cursor_coordinates().unwrap();
            steps.push(json!({
                "frame": frame,
                "text": pane.grid.dump_screen(false),
                "cursor": [x, y],
                "visible": visible,
                "newLineMode": pane.grid.new_line_mode(),
                "alternate": pane.grid.is_alternate_mode_active(),
            }));
            cursor = Some(frame.cursor);
        }
        json!({"steps": steps})
    };
    run_xterm_replay(json!({
        "replacement_modes": replay(8, &[
            (b"top\r\nxyz\x1b[?25l\x1b[20h", true),
            (b"\x1b[?25h\x1b[20l", true),
            (b"\nX", false),
            (b"\x1b[?25l\x1b[20h", true),
        ]),
        "live_alternate": replay(8, &[
            (b"stay\r\nsecond\x1b[3;5H", true),
            (b"\x1b[?10", false),
            (b"49hA\x1b7B", false),
            (b"\x1b[?1049hC", false),
            (b"\x1b8D", false),
            (b"\x1b[?1049l", false),
        ]),
        "live_alternate_tabs": replay(20, &[
            (b"", true),
            (b"\x1b[?1049h\x1b[3g\x1b[4G\x1bH\r\x1b[?1049l\r\tX\r\n\tY", false),
            (b"", true),
        ]),
        "cleared_alternate_tabs": replay(20, &[
            (b"", true),
            (b"\x1b[?1049h\x1b[3g\x1b[?1049l\r\tX\r\n\tY", false),
            (b"", true),
        ]),
        "snapshot_alternate_tabs": replay(20, &[
            (b"\x1b[3g\x1b[4G\x1bH\r", true),
            (b"\x1b[?1049h\tA", false),
            (b"\x1b[3g\x1b[6G\x1bH\r", true),
            (b"\tB", false),
            (b"\x1b[?1049l\r\tX\r\n\tY", false),
            (b"", true),
        ]),
    }));
}

#[test]
fn web_terminal_reports_the_mouse_in_cells_to_a_pixel_mouse_program() {
    let cells = "\x1b[<0;6;3M\x1b[<0;6;3m";
    let replay = |before: &str, live: &str, reports: &str| {
        let mut pane = make_web_terminal_pane(20, 4);
        pane.handle_pty_bytes(before.into());
        let snapshot = pane.web_terminal_frame(None).unwrap();
        pane.handle_pty_bytes(live.into());
        let delta = pane.web_terminal_frame(Some(&snapshot.cursor)).unwrap();
        assert!(snapshot.snapshot && !delta.snapshot);
        serde_json::json!({ "frames": [snapshot, delta], "reports": reports })
    };
    run_xterm_replay(serde_json::json!({ "mouse": [
        replay("\x1b[?1003;1006h", "", cells),
        replay("\x1b[?1003;1016h", "", cells),
        replay("", "\x1b[?1003;1016h", cells),
        replay("", "\x1b[?1006;1016;1002h", cells),
        replay("\x1b[?1003;1016h", "\x1b[?1016l", "\x1b[M &#\x1b[M#&#"),
    ] }));
}

fn styled_replay_step(
    pane: &TerminalPane,
    frame: &yinz_types::agent::control::TerminalFrame,
) -> serde_json::Value {
    use crate::panes::terminal_character::AnsiCode::{On, RgbCode};

    let (x, y, visible) = pane.grid.cursor_coordinates().unwrap();
    let styles: Vec<_> = pane.grid.as_character_lines()[0][..x]
        .iter()
        .map(|cell| {
            let rgb = |color| match color {
                Some(RgbCode((r, g, b))) => Some(u32::from_be_bytes([0, r, g, b])),
                _ => None,
            };
            (
                rgb(cell.styles.foreground),
                rgb(cell.styles.background),
                cell.styles.bold == Some(On),
                cell.styles.hidden == Some(On),
            )
        })
        .collect();
    serde_json::json!({
        "frame": frame,
        "text": pane.grid.dump_screen(false),
        "cursor": [x, y],
        "visible": visible,
        "newLineMode": pane.grid.new_line_mode(),
        "alternate": pane.grid.is_alternate_mode_active(),
        "styles": styles,
    })
}

#[test]
fn web_terminal_repeat_replays_cells_and_cursor_in_xterm() {
    use serde_json::json;

    let mut pane = make_web_terminal_pane(8, 4);
    let mut steps = Vec::new();
    pane.handle_pty_bytes(b"\x1b[1;38;2;12;34;56;48;2;78;90;123mA\x1b[0;32m".to_vec());
    let first = pane.web_terminal_frame(None).unwrap();
    steps.push(styled_replay_step(&pane, &first));

    pane.handle_pty_bytes(b"\x1b[2".to_vec());
    let partial = pane.web_terminal_frame(Some(&first.cursor)).unwrap();
    assert!(!partial.snapshot);
    assert_eq!(partial.data, b"\x1b[2");
    steps.push(styled_replay_step(&pane, &partial));

    pane.handle_pty_bytes(b"b\x1b[".to_vec());
    assert_eq!(pane.grid.dump_screen(false).trim_end(), "AAA");
    assert!(pane.web_terminal_frame(Some(&partial.cursor)).is_none());
    pane.handle_pty_bytes(b"38;2;9;8;7m".to_vec());
    let replacement = pane.web_terminal_frame(Some(&partial.cursor)).unwrap();
    assert!(replacement.snapshot && !replacement.snapshot_continues);
    assert_ne!(replacement.cursor, partial.cursor);
    steps.push(styled_replay_step(&pane, &replacement));

    pane.handle_pty_bytes(b"Z".to_vec());
    let delta = pane.web_terminal_frame(Some(&replacement.cursor)).unwrap();
    assert!(!delta.snapshot);
    assert_eq!(delta.data, b"Z");
    steps.push(styled_replay_step(&pane, &delta));

    run_xterm_replay(json!({ "repeat": { "steps": steps } }));
}

#[test]
fn osc_overflow_replays_cells_and_cursor_in_xterm() {
    use serde_json::json;

    for (terminator, split) in [
        (b"\x07".as_slice(), false),
        (b"\x1b\\", false),
        (b"\x07", true),
    ] {
        let mut pane = make_web_terminal_pane(80, 8);
        let first = pane.web_terminal_frame(None).unwrap();
        let mut steps = vec![styled_replay_step(&pane, &first)];
        let mut cursor = first.cursor;
        // Keep the reader current through exactly 16 MiB, including the OSC fields.
        let mut write = |bytes| {
            pane.handle_pty_bytes(bytes);
            let frame = pane.web_terminal_frame(Some(&cursor)).unwrap();
            assert!(!frame.snapshot);
            steps.push(styled_replay_step(&pane, &frame));
            cursor = frame.cursor;
        };
        write(b"Build: \x1b]52;c;".to_vec());
        for _ in 0..255 {
            write(vec![b'A'; 65536]);
        }
        write(vec![b'A'; 65536 - b"52;c;".len()]);

        if split {
            pane.handle_pty_bytes(b"A\x1b[2J\x1b[H".to_vec());
            assert!(!pane.web_terminal_has_update(Some(&cursor)));
            assert!(pane.web_terminal_frame(Some(&cursor)).is_none());
        }
        pane.handle_pty_bytes(
            [
                b"A\x1b[32mPASS\x1b[8m".as_slice(),
                terminator,
                b"FAILED\x1b[0m\x1b]52;c;bmV3\x07",
            ]
            .concat(),
        );
        assert_eq!(pane.grid.dump_screen(false).trim_end(), "Build: FAILED");
        assert_eq!(pane.drain_clipboard_updates(), ["new"]);
        assert!(pane.web_terminal_has_update(Some(&cursor)));
        let replacement = pane.web_terminal_frame(Some(&cursor)).unwrap();
        assert!(replacement.snapshot && !replacement.snapshot_continues);
        steps.push(styled_replay_step(&pane, &replacement));

        pane.handle_pty_bytes(b".".to_vec());
        let delta = pane.web_terminal_frame(Some(&replacement.cursor)).unwrap();
        assert!(!delta.snapshot);
        assert_eq!(delta.data, b".");
        steps.push(styled_replay_step(&pane, &delta));
        run_xterm_replay(json!({ "overflow": { "steps": steps } }));
    }
}

fn run_xterm_replay(cases: serde_json::Value) {
    use std::process::{Command, Stdio};
    let mut child = Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/panes/unit/web_terminal_replay.mjs"
        ))
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(child.stdin.take().unwrap(), &cases).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn web_terminal_multipart_snapshot_replays_cells_and_cursor_in_xterm() {
    use serde_json::json;
    use yinz_types::agent::control::{AgentOutcome, AgentResponse, TerminalFrame};
    use yinz_types::web::MAX_RESPONSE_BODY;
    let mut pane = make_pane_for_ingest();
    let mut geom = pane.geom;
    geom.cols.set_inner(512);
    geom.rows.set_inner(8);
    pane.set_geom(geom);

    // Change both RGB attributes at each cell, including in the retained scrollback.
    let pair = "\x1b[38;2;123;145;167;48;2;222;211;200mA\x1b[38;2;201;211;221;48;2;135;146;157mB";
    let row = pair.repeat(250);
    for y in 0..200 {
        pane.handle_pty_bytes(format!("{y:03}{row}\r\n").into_bytes());
    }
    pane.handle_pty_bytes(b"normal\x1b[?1049h\x1b[31malt buffer".to_vec());
    let native = |pane: &TerminalPane| {
        let (x, y, _) = pane.grid.cursor_coordinates().unwrap();
        json!({ "text": pane.grid.dump_screen(true), "cursor": [x, y] })
    };
    let alternate = native(&pane);
    let first = pane.web_terminal_frame(None).unwrap();
    assert!(first.snapshot && first.snapshot_continues);
    let tail = b"\x1b[?1049l\x1b[3;5H!";
    pane.handle_pty_bytes(tail.to_vec());
    assert_eq!(
        pane.web_terminal_frame(None).unwrap(),
        first,
        "second reader"
    );

    let envelope = |frame: &TerminalFrame| {
        let response = AgentResponse {
            terminal: Some(frame.clone()),
            ..AgentResponse::new(AgentOutcome::Ok)
        };
        let wrapped = json!({ "response": response });
        assert!(serde_json::to_vec(&wrapped).unwrap().len() <= MAX_RESPONSE_BODY);
        assert!(frame.cursor.len() <= 64);
        wrapped
    };
    let mut parts = Vec::new();
    let mut raw_len = 0usize;
    let mut part = first;
    let mut after = String::new();
    loop {
        parts.push(envelope(&part));
        let count = part.data.len();
        assert!(count <= 256 * 1024);
        raw_len += count;
        if !part.snapshot_continues {
            break;
        }
        assert_eq!(count, 256 * 1024);
        after = part.cursor;
        part = pane.web_terminal_frame(Some(&after)).unwrap();
        assert!(!part.snapshot);
        assert_eq!(pane.web_terminal_frame(Some(&after)).unwrap(), part);
    }
    assert!(raw_len.div_ceil(3) * 4 > MAX_RESPONSE_BODY);
    let delta = pane.web_terminal_frame(Some(&part.cursor)).unwrap();
    assert!(!delta.snapshot && !delta.snapshot_continues);
    assert_eq!(delta.data, tail);
    let colors: Vec<_> = pane
        .grid
        .as_character_lines()
        .iter()
        .map(|line| {
            line.iter()
                .map(|cell| {
                    use crate::panes::terminal_character::AnsiCode::RgbCode;
                    match (cell.styles.foreground, cell.styles.background) {
                        (Some(RgbCode((r, g, b))), Some(RgbCode((br, bg, bb)))) => Some([
                            u32::from_be_bytes([0, r, g, b]),
                            u32::from_be_bytes([0, br, bg, bb]),
                        ]),
                        _ => None,
                    }
                })
                .collect::<Vec<_>>()
        })
        .collect();
    run_xterm_replay(json!({ "multipart": {
        "parts": parts, "delta": envelope(&delta), "alternate": alternate,
        "normal": native(&pane), "colors": colors,
    }}));

    // A slower reader can finish the same snapshot even after its delta cursor ages out.
    pane.handle_pty_bytes(vec![0; 65537]);
    assert_eq!(pane.web_terminal_frame(Some(&after)).unwrap(), part);
    let fresh = pane.web_terminal_frame(Some(&part.cursor)).unwrap();
    assert!(fresh.snapshot && fresh.snapshot_continues);
    geom.cols.set_inner(510);
    pane.set_geom(geom);
    pane.handle_pty_bytes(b"\x1b[38;".to_vec());
    assert!(pane.web_terminal_frame(Some(&fresh.cursor)).is_none());
    pane.handle_pty_bytes(b"5;7m".to_vec());
    let resized = pane.web_terminal_frame(Some(&fresh.cursor)).unwrap();
    assert!(resized.snapshot);
    assert_ne!(resized.cursor, fresh.cursor);
    assert_eq!(resized.cols, 510);
}

#[test]
fn web_terminal_snapshot_and_incremental_reads_follow_the_native_pane() {
    let mut pane = make_pane_for_ingest();
    pane.handle_pty_bytes(b"normal buffer\x1b[?1049h\x1b[?2004h\x1b[31m".to_vec());
    pane.handle_pty_bytes("wide 界".as_bytes().to_vec());
    let first = pane.web_terminal_frame(None).unwrap();
    let snapshot = String::from_utf8(first.data).unwrap();
    assert!(first.snapshot);
    assert!(!first.snapshot_continues);
    for text in ["normal buffer", "\x1b[?1049h", "wide 界", "\x1b[?2004h"] {
        assert!(snapshot.contains(text), "{snapshot:?}");
    }
    assert_eq!((first.cols, first.rows), (121, 20));
    let tail = b"\x1b[?1049l\x1b[3;4H";
    pane.handle_pty_bytes(tail.to_vec());
    let delta = pane.web_terminal_frame(Some(&first.cursor)).unwrap();
    assert!(!delta.snapshot);
    assert_eq!(delta.data, tail);
    assert!(pane
        .web_terminal_frame(Some(&delta.cursor))
        .unwrap()
        .data
        .is_empty());
    pane.handle_pty_bytes(vec![b'x'; 65537]);
    assert!(
        pane.web_terminal_frame(Some(&delta.cursor))
            .unwrap()
            .snapshot
    );
    let mut geom = pane.geom;
    geom.cols.set_inner(80);
    pane.set_geom(geom);
    let resized = pane.web_terminal_frame(Some(&delta.cursor)).unwrap();
    assert!(resized.snapshot);
    assert_eq!(resized.cols, 80);
}

#[test]
fn web_terminal_repeat_invalidates_only_with_a_saved_character_even_before_kitty() {
    let mut pane = make_web_terminal_pane(8, 4);
    let first = pane.web_terminal_frame(None).unwrap();
    pane.handle_pty_bytes(b"\x1b[2b".to_vec());
    let delta = pane.web_terminal_frame(Some(&first.cursor)).unwrap();
    assert!(!delta.snapshot);
    assert_eq!(delta.data, b"\x1b[2b");

    let mut bytes = b"A\x1b[2b".to_vec();
    bytes.extend(apc_b64("a=t,f=32,s=1,v=1,i=1,q=2", &[255; 4]));
    pane.handle_pty_bytes(bytes);
    assert_eq!(pane.grid.kitty_commands_handled(), 1);
    assert_eq!(pane.grid.dump_screen(false).trim_end(), "AAA");
    let replacement = pane.web_terminal_frame(Some(&delta.cursor)).unwrap();
    assert!(replacement.snapshot && !replacement.snapshot_continues);
    assert_ne!(replacement.cursor, delta.cursor);
}

#[test]
fn web_terminal_snapshot_refreshes_only_after_effective_color_changes() {
    let mut pane = make_web_terminal_pane(8, 4);
    let first = pane.web_terminal_frame(None).unwrap();
    let check_snapshot = |pane: &mut TerminalPane, after: &str, colors: &[&str]| {
        let frame = pane.web_terminal_frame(Some(after)).unwrap();
        assert!(frame.snapshot && !frame.snapshot_continues);
        assert_ne!(frame.cursor, after);
        let data = String::from_utf8(frame.data).unwrap();
        for color in colors {
            assert!(data.contains(color), "missing {color:?} in {data:?}");
        }
        frame.cursor
    };
    let check_cursor = |pane: &mut TerminalPane, after: &str| {
        let frame = pane.web_terminal_frame(Some(after)).unwrap();
        assert!(!frame.snapshot && frame.data.is_empty());
        assert_eq!(frame.cursor, after);
    };

    let mut baseline = pane.style.application;
    baseline.theme.foreground = (0x12, 0x34, 0x56);
    pane.update_application_baseline(baseline);
    let cursor = check_snapshot(&mut pane, &first.cursor, &["\x1b]10;#123456\x1b\\"]);
    baseline.theme.background = (0x23, 0x45, 0x67);
    pane.update_application_baseline(baseline);
    let cursor = check_snapshot(&mut pane, &cursor, &["\x1b]11;#234567\x1b\\"]);
    baseline.theme.ansi[15] = (0x34, 0x56, 0x78);
    pane.update_application_baseline(baseline);
    let cursor = check_snapshot(&mut pane, &cursor, &[";15;#345678\x1b\\"]);

    pane.set_pane_default_colors(Some("#abcdef".into()), None);
    let cursor = check_snapshot(&mut pane, &cursor, &["\x1b]10;#abcdef\x1b\\"]);
    pane.set_pane_default_colors(Some("#ABCDEF".into()), Some("#fedcba".into()));
    let cursor = check_snapshot(&mut pane, &cursor, &["\x1b]11;#fedcba\x1b\\"]);
    pane.set_pane_default_colors(Some("rgb:ab/cd/ef".into()), Some("#FEDCBA".into()));
    check_cursor(&mut pane, &cursor);

    pane.handle_pty_bytes(b"\x1b]10;#010203\x07\x1b]11;#040506\x07\x1b]4;15;#070809\x07".to_vec());
    let delta = pane.web_terminal_frame(Some(&cursor)).unwrap();
    assert!(!delta.snapshot);
    pane.set_pane_default_colors(None, None);
    check_cursor(&mut pane, &delta.cursor);
    baseline.theme.foreground = (0xa1, 0xb2, 0xc3);
    baseline.theme.background = (0xd4, 0xe5, 0xf6);
    baseline.theme.ansi[15] = (0x98, 0x76, 0x54);
    pane.update_application_baseline(baseline);
    check_cursor(&mut pane, &delta.cursor);

    baseline.theme.ansi[0] = (0x01, 0x23, 0x45);
    pane.update_application_baseline(baseline);
    check_snapshot(
        &mut pane,
        &delta.cursor,
        &[
            "\x1b]10;#010203\x1b\\",
            "\x1b]11;#040506\x1b\\",
            "\x1b]4;0;#012345;",
            ";15;#070809\x1b\\",
        ],
    );
}

#[test]
fn web_terminal_snapshot_replaces_cursors_after_kitty_movement_or_scroll() {
    for (prefix, cols, position, viewport) in [
        (&b"top\r\nab"[..], 2, (5, 1, true), "top\nab  X"),
        (
            b"one\r\ntwo\r\nthree\r\nfour\r",
            8,
            (1, 3, true),
            "two\nthree\nfour\nX",
        ),
    ] {
        let mut pane = make_web_terminal_pane(8, 4);
        pane.handle_pty_bytes(prefix.to_vec());
        let first = pane.web_terminal_frame(None).unwrap();
        let mut pty_read = apc_b64(&format!("a=T,f=32,s=1,v=1,i=1,c={cols},r=1"), &[255; 4]);
        pty_read.extend_from_slice(b"X\x1b[");
        pane.handle_pty_bytes(pty_read);
        assert_eq!(pane.grid.kitty_placement_count(), 1);
        assert_eq!(
            pane.drain_messages_to_pty(),
            vec![b"\x1b_Gi=1;OK\x1b\\".to_vec()]
        );
        assert!(pane.web_terminal_frame(Some(&first.cursor)).is_none());
        pane.handle_pty_bytes(b"0m".to_vec());
        let replacement = pane.web_terminal_frame(Some(&first.cursor)).unwrap();
        assert!(replacement.snapshot && !replacement.snapshot_continues);
        assert_ne!(replacement.cursor, first.cursor);
        let bytes = replacement.data;
        assert!(!bytes.windows(3).any(|prefix| prefix == b"\x1b_G"));
        let mut replay = make_web_terminal_pane(8, 4);
        replay.handle_pty_bytes(bytes);
        assert_eq!(pane.grid.dump_screen(false).trim_end(), viewport);
        assert_eq!(pane.grid.cursor_coordinates(), Some(position));
        assert_eq!(replay.grid.dump_screen(true), pane.grid.dump_screen(true));
        assert_eq!(replay.grid.cursor_coordinates(), Some(position));
    }
}

#[test]
fn web_terminal_snapshot_keeps_delta_cursor_for_kitty_commands_without_text_effects() {
    let mut pane = make_web_terminal_pane(8, 4);
    let first = pane.web_terminal_frame(None).unwrap();
    let mut cursor = first.cursor;
    for (control, payload, text, placements) in [
        ("a=t,f=32,s=1,v=1,i=1,q=2", &[255; 4][..], b'A', 0),
        ("a=p,i=1,C=1,q=2", &[], b'B', 1),
        ("a=p,i=2,q=2", &[], b'C', 1),
    ] {
        let mut bytes = apc_b64(control, payload);
        bytes.push(text);
        pane.handle_pty_bytes(bytes);
        assert_eq!(pane.grid.kitty_placement_count(), placements);
        let delta = pane.web_terminal_frame(Some(&cursor)).unwrap();
        assert!(!delta.snapshot && !delta.snapshot_continues, "{control}");
        assert_eq!(delta.data, [text]);
        cursor = delta.cursor;
    }
    assert_eq!(pane.grid.dump_screen(false).trim_end(), "ABC");
}

fn make_pane_with_multipart_web_snapshot() -> TerminalPane {
    let mut pane = make_web_terminal_pane(128, 4);
    let pair = "\x1b[38;2;123;145;167;48;2;222;211;200mA\x1b[38;2;201;211;221;48;2;135;146;157mB";
    let row = format!("{}\r\n", pair.repeat(60));
    for _ in 0..100 {
        pane.handle_pty_bytes(row.as_bytes().to_vec());
    }
    pane
}

#[test]
fn web_terminal_multipart_snapshot_restarts_after_default_color_changes() {
    let mut pane = make_pane_with_multipart_web_snapshot();
    let first = pane.web_terminal_frame(None).unwrap();
    assert!(first.snapshot && first.snapshot_continues);

    pane.set_pane_default_colors(Some("#123456".into()), None);
    let replacement = pane.web_terminal_frame(Some(&first.cursor)).unwrap();
    assert!(replacement.snapshot && replacement.snapshot_continues);
    assert_ne!(replacement.cursor, first.cursor);
    let bytes = replacement.data;
    assert!(bytes.starts_with(b"\x1b[20l\x1b]10;#123456\x1b\\"));

    let mut baseline = pane.style.application;
    baseline.theme.background = (0x78, 0x9a, 0xbc);
    pane.update_application_baseline(baseline);
    let updated = pane.web_terminal_frame(Some(&replacement.cursor)).unwrap();
    assert!(updated.snapshot && updated.snapshot_continues);
    assert_ne!(updated.cursor, replacement.cursor);
    let bytes = updated.data;
    assert!(bytes.starts_with(b"\x1b[20l\x1b]10;#123456\x1b\\\x1b]11;#789abc\x1b\\"));
}

#[test]
fn web_terminal_multipart_snapshot_restarts_after_kitty_placement() {
    let mut pane = make_pane_with_multipart_web_snapshot();
    let first = pane.web_terminal_frame(None).unwrap();
    assert!(first.snapshot && first.snapshot_continues);
    assert!(
        !pane
            .web_terminal_frame(Some(&first.cursor))
            .unwrap()
            .snapshot
    );

    pane.handle_pty_bytes(apc_b64("a=T,f=32,s=1,v=1,i=1,q=2", &[255; 4]));
    let replacement = pane.web_terminal_frame(Some(&first.cursor)).unwrap();
    assert!(replacement.snapshot && replacement.snapshot_continues);
    assert_ne!(replacement.cursor, first.cursor);
    assert_eq!(
        pane.web_terminal_frame(Some(&first.cursor)).unwrap(),
        replacement
    );
}

#[test]
fn web_terminal_has_update_predicts_whether_the_next_read_has_content() {
    let mut pane = make_web_terminal_pane(8, 4);
    // Without a log or a cursor the next read is a snapshot.
    assert!(pane.web_terminal_has_update(None));
    assert!(pane.web_terminal_has_update(Some("g:0")));
    let first = pane.web_terminal_frame(None).unwrap();
    assert!(!pane.web_terminal_has_update(Some(&first.cursor)));
    assert!(pane.web_terminal_has_update(None));
    // Another generation or a malformed cursor reads a snapshot.
    let offset = first.cursor.rsplit_once(':').unwrap().1;
    assert!(pane.web_terminal_has_update(Some(&format!("other:{offset}"))));
    assert!(pane.web_terminal_has_update(Some("malformed")));

    pane.handle_pty_bytes(b"ab".to_vec());
    assert!(pane.web_terminal_has_update(Some(&first.cursor)));
    let delta = pane.web_terminal_frame(Some(&first.cursor)).unwrap();
    assert!(!delta.snapshot && !delta.data.is_empty());
    assert!(!pane.web_terminal_has_update(Some(&delta.cursor)));
    assert!(pane
        .web_terminal_frame(Some(&delta.cursor))
        .unwrap()
        .data
        .is_empty());

    // An overrun reader is behind the live end and reads a snapshot.
    pane.handle_pty_bytes(vec![b'x'; 65537]);
    assert!(pane.web_terminal_has_update(Some(&delta.cursor)));
}

#[test]
fn web_terminal_has_update_reports_pending_snapshot_parts() {
    let mut pane = make_pane_with_multipart_web_snapshot();
    let first = pane.web_terminal_frame(None).unwrap();
    assert!(first.snapshot_continues);
    assert!(pane.web_terminal_has_update(Some(&first.cursor)));
    let mut cursor = first.cursor;
    loop {
        let part = pane.web_terminal_frame(Some(&cursor)).unwrap();
        cursor = part.cursor;
        if !part.snapshot_continues {
            break;
        }
    }
    assert!(!pane.web_terminal_has_update(Some(&cursor)));
}

#[test]
fn retired_provider_held_exact_kind() {
    use yinz_types::agent::{
        control::AgentRestartSession,
        provider::{with_snapshot, AgentProvider},
    };
    let mut pane = agent_pane();
    pane.set_agent_info(Some(
        serde_json::from_value(
            serde_json::json!({"kind":"opencode","session_id":"saved","state":"Busy"}),
        )
        .unwrap(),
    ));
    pane.record_agent_input(false);
    let command = RunCommand {
        command: "opencode".into(),
        ..Default::default()
    };
    pane.hold(Some(7), false, command.clone());
    let before = pane.is_held.clone();
    let provider = |kind: &str, exe: &str, aliases: Vec<&str>| -> AgentProvider {
        serde_json::from_value(serde_json::json!({
            "kind":kind,"executable":exe,"aliases":aliases,
            "launch":{"resume_args":["--session","{value}"],"prompt_args":["--prompt","{value}"]},
            "restart":{"remove_values":["--session","--prompt"]}
        }))
        .unwrap()
    };
    for providers in [
        vec![],
        vec![provider("helper", "helper", vec!["opencode"])],
        vec![provider("helper", "/opt/bin/opencode", vec![])],
    ] {
        with_snapshot(&providers, || {
            assert!(pane
                .restart_error()
                .unwrap()
                .contains("Provider is unavailable"));
            for mode in [AgentRestartSession::Fresh, AgentRestartSession::Resume] {
                assert!(pane.agent_restart_command(mode, Some("test")).is_err());
            }
            assert!(pane.rerun().is_none());
            assert_eq!(pane.is_held, before);
            assert_eq!(pane.last_agent_session_id(), Some("saved"));
            assert_eq!(pane.agent_input_revision(), 1);
        });
    }
    with_snapshot(&[provider("opencode", "opencode", vec![])], || {
        let resume = pane
            .agent_restart_command(AgentRestartSession::Resume, Some("test"))
            .unwrap();
        assert_eq!(resume.args, ["--session", "saved", "--prompt", "test"]);
        assert!(pane
            .agent_restart_command(AgentRestartSession::Fresh, None)
            .unwrap()
            .args
            .is_empty());
        pane.hold(
            Some(7),
            false,
            RunCommand {
                command: "env".into(),
                args: vec!["env".into(), "claude".into()],
                ..command.clone()
            },
        );
        assert!(pane.restart_error().unwrap().contains("disagree"));
    });
    assert!(pane.respawn(Some(command), false).is_some());
}

/// Rows of the pane's next render for all of its viewers.
fn rendered_rows(pane: &mut TerminalPane) -> Vec<usize> {
    let rendered = pane.render(None).unwrap();
    let mut rows: Vec<_> = rendered
        .map(|(chunks, ..)| chunks.iter().map(|chunk| chunk.y).collect())
        .unwrap_or_default();
    rows.sort_unstable();
    rows.dedup();
    rows
}

/// Render the pane whole for one recovered viewer, as the tab does. `draw` runs with the pane.
fn recover(pane: &mut TerminalPane, draw: impl FnOnce(&mut TerminalPane)) -> (Vec<usize>, bool) {
    let shared = pane.shared_render_state();
    pane.prepare_full_render_for_client(ClientId::new(1));
    draw(pane);
    let rows = rendered_rows(pane);
    (rows, pane.finish_client_recovery(shared))
}

#[test]
fn recovering_a_viewer_leaves_the_others_only_what_they_were_owed() {
    let mut pane = make_terminal_pane_for_bell();
    pane.handle_pty_bytes(b"one\r\ntwo\r\nthree".to_vec());
    assert_eq!(rendered_rows(&mut pane).len(), 20);
    // Nothing owed.
    let (rows, needs_render) = recover(&mut pane, |_| {});
    assert_eq!((rows.len(), needs_render), (20, false));
    assert_eq!(rendered_rows(&mut pane), Vec::<usize>::new());
    // One changed row, which the recovered viewer has already been shown.
    pane.handle_pty_bytes(b"\x1b[2;1HTWO".to_vec());
    let (rows, needs_render) = recover(&mut pane, |_| {});
    assert_eq!((rows.len(), needs_render), (20, false));
    let row = pane.get_content_y() + 1;
    assert_eq!(rendered_rows(&mut pane), [row]);
}

#[test]
fn recovering_a_viewer_mid_frame_keeps_the_held_rows_for_the_others() {
    let mut pane = make_terminal_pane_for_bell();
    pane.handle_pty_bytes(b"one\r\ntwo\r\nthree".to_vec());
    rendered_rows(&mut pane);
    pane.handle_pty_bytes(b"\x1b[?2026h\x1b[2;1HTWO".to_vec());
    let (_, needs_render) = recover(&mut pane, |_| {});
    assert!(!needs_render);
    assert_eq!(rendered_rows(&mut pane), Vec::<usize>::new());
    pane.handle_pty_bytes(b"\x1b[?2026l".to_vec());
    let row = pane.get_content_y() + 1;
    assert_eq!(rendered_rows(&mut pane), [row]);
}

/// The other viewers still show another user's cursor where it was last drawn for them, so the
/// record of those cells outlives a recovery that drew it elsewhere.
#[test]
fn recovering_a_viewer_remembers_where_the_others_have_a_fake_cursor() {
    let color = PaletteColor::EightBit(1);
    let mut pane = make_terminal_pane_for_bell();
    pane.handle_pty_bytes(b"one\r\ntwo\r\nthree\x1b[1;2H".to_vec());
    assert!(pane.render_fake_cursor(color, color).is_some());
    rendered_rows(&mut pane);
    pane.handle_pty_bytes(b"\x1b[3;4H".to_vec());
    recover(&mut pane, |pane| {
        pane.drain_fake_cursors();
        assert!(pane.render_fake_cursor(color, color).is_some());
    });
    let drawn = pane.drain_fake_cursors().unwrap();
    assert_eq!(drawn, [(0, 1), (2, 3)].into());
}

/// A command pane that a caller waits for, and what the caller is told once it stops waiting.
fn waited_for_pane(
    condition: Option<yinz_types::data::UnblockCondition>,
) -> (
    TerminalPane,
    tokio::sync::oneshot::Receiver<crate::route::ActionCompletionResult>,
) {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let mut pane = make_terminal_pane_for_bell();
    pane.set_notification_end(Some(match condition {
        Some(condition) => crate::route::NotificationEnd::new_with_condition(sender, condition),
        None => crate::route::NotificationEnd::new(sender),
    }));
    (pane, receiver)
}

/// `None` is a run that a signal ended. It has exited, and not successfully.
#[test]
fn a_run_ended_by_a_signal_releases_whoever_waits_for_an_exit_or_a_failure() {
    use yinz_types::data::UnblockCondition;
    for (condition, released) in [
        (None, false),
        (Some(UnblockCondition::OnExitSuccess), false),
        (Some(UnblockCondition::OnExitFailure), true),
        (Some(UnblockCondition::OnAnyExit), true),
    ] {
        let (mut pane, mut waiter) = waited_for_pane(condition);
        // `--start-suspended`: the pane is held, but nothing has run and exited yet.
        pane.hold(None, true, RunCommand::default());
        assert!(waiter.try_recv().is_err(), "{condition:?}: not started");
        pane.rerun().unwrap();
        pane.hold(None, false, RunCommand::default());
        let answer = waiter.try_recv();
        assert_eq!(answer.is_ok(), released, "{condition:?}");
        // Closing the pane answers whoever is left.
        let answer = answer.unwrap_or_else(|_| {
            drop(pane);
            waiter.try_recv().unwrap()
        });
        assert_eq!(answer.exit_status, None, "{condition:?}");
        assert_eq!(answer.error_message, None, "{condition:?}");
    }
}

/// A held pane can run its command again. The caller must not take an earlier success for the end
/// of a run that a signal or the closing of the pane cut short.
#[test]
fn whoever_waits_for_a_pane_learns_how_its_last_run_ended() {
    let status_after = |reruns: bool, ended: bool| {
        let (mut pane, mut waiter) =
            waited_for_pane(Some(yinz_types::data::UnblockCondition::OnExitFailure));
        pane.hold(Some(0), false, RunCommand::default());
        if reruns {
            pane.rerun().unwrap();
        }
        if ended {
            pane.hold(None, false, RunCommand::default());
        }
        drop(pane);
        waiter.try_recv().unwrap().exit_status
    };
    assert_eq!(status_after(false, false), Some(0), "closed while held");
    assert_eq!(status_after(true, false), None, "closed during the rerun");
    assert_eq!(status_after(true, true), None, "rerun ended by a signal");
}

#[test]
fn theme_paused_end_preserves_shell_escape_held_by_interceptor() {
    use JobMarker::*;
    for prefix in [
        "AGENT\x1b[31",
        "AGENT\x1bP+q544e",
        "AGENT\x1b_Gq=2,a=d,",
        "AGENT\x1b]10;?",
    ] {
        let output = [
            theme_marker("job", Start),
            prefix.as_bytes().to_vec(),
            theme_marker("job", Pause),
            b"\x1b".to_vec(),
            theme_marker("job", End),
            b"[38;5;42mTEXT".to_vec(),
        ]
        .concat();
        for size in [1, 3, 7, output.len()] {
            let mut pane = make_pane_for_ingest();
            let queued: Vec<_> = output.chunks(size).map(<[u8]>::to_vec).collect();
            assert_eq!(pane.full_dump(&queued, false).text.trim(), "AGENTTEXT");
            for chunk in queued {
                pane.handle_pty_bytes(chunk);
            }
            assert_eq!(pane.grid.dump_screen(false).trim(), "AGENTTEXT");
            assert_eq!(
                pane.grid.get_character_at(5, 0).unwrap().styles.foreground,
                Some(crate::panes::AnsiCode::ColorIndex(42))
            );
        }
    }
}

#[test]
fn theme_paused_color_queries_continue_in_background_or_foreground() {
    use JobMarker::*;
    for (code, terminator) in [("10", "\x07"), ("11", "\x1b\\")] {
        for resume in [false, true] {
            let mut pane = make_pane_for_ingest();
            let mut queued = vec![
                theme_marker("job", Start),
                format!("AGENT\x1b]{code};").into_bytes(),
                theme_marker("job", Pause),
            ];
            if resume {
                queued.push(theme_marker("job", Start));
            }
            queued.extend(format!("?{terminator}DONE").bytes().map(|b| vec![b]));
            queued.push(theme_marker("job", End));
            assert_eq!(pane.full_dump(&queued, false).text.trim(), "AGENTDONE");
            for chunk in queued {
                pane.handle_pty_bytes(chunk);
            }
            assert_eq!(pane.grid.dump_screen(false).trim(), "AGENTDONE");
            let replies = pane.drain_messages_to_pty();
            assert_eq!(replies.len(), 1);
            assert!(replies[0].starts_with(format!("\x1b]{code};rgb:").as_bytes()));
            assert!(replies[0].ends_with(terminator.as_bytes()));
        }
    }
}

#[test]
fn theme_paused_color_replies_survive_every_query_split() {
    use JobMarker::*;
    for (body, expected) in [
        ("10;?", &["10"][..]),
        ("11;?", &["11"]),
        ("10;?;?", &["10", "11"]),
        ("4;2;?", &["4;2"]),
        ("4;5;rgb:ffff/0000/0000;6;rgb:0000/ffff/0000;7;?", &["4;7"]),
        ("4;5;#123456;5;?", &["4;5"]),
        ("4;12;?;255;?", &["4;12", "4;255"]),
    ] {
        for term in ["\x07", "\x1b\\"] {
            let query = format!("\x1b]{body}{term}").into_bytes();
            for split in 1..query.len() {
                let output = [
                    theme_marker("job", Start),
                    b"AGENT".to_vec(),
                    query[..split].to_vec(),
                    theme_marker("job", Pause),
                    query[split..].to_vec(),
                    b"DONE".to_vec(),
                    theme_marker("job", End),
                ]
                .concat();
                for size in [1, 3, 7, output.len()] {
                    let mut pane = make_pane_for_ingest();
                    let queued: Vec<_> = output.chunks(size).map(<[u8]>::to_vec).collect();
                    assert_eq!(
                        pane.full_dump(&queued, false).text.trim(),
                        "AGENTDONE",
                        "{body} {split} {size}"
                    );
                    for chunk in queued {
                        pane.handle_pty_bytes(chunk);
                    }
                    assert_eq!(pane.grid.dump_screen(false).trim(), "AGENTDONE");
                    let replies = pane.drain_messages_to_pty();
                    assert_eq!(replies.len(), expected.len(), "{body} {split} {size}");
                    for (reply, code) in replies.iter().zip(expected) {
                        assert!(reply.starts_with(format!("\x1b]{code};rgb:").as_bytes()));
                        assert!(reply.ends_with(term.as_bytes()));
                        if body.contains('#') {
                            assert_eq!(
                                reply,
                                format!("\x1b]4;5;rgb:1212/3434/5656{term}").as_bytes()
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn theme_paused_codex_keeps_only_the_interrupted_query_samples() {
    use yinz_types::codex_terminal_colors::terminal_colors;
    use JobMarker::*;
    for (suffix, background) in [(";?;?", Some((0, 0, 0))), (";?", None)] {
        let marker = |action| provider_marker("job", action, "codex");
        let output = [
            marker(Start),
            b"\x1b]10".to_vec(),
            marker(Pause),
            format!("{suffix}\x1b\\\x1b]11;?\x07").into_bytes(),
            marker(Start),
            marker(Resolved),
        ]
        .concat();
        for size in [1, 3, 7, output.len()] {
            let mut pane = make_pane_for_ingest();
            for chunk in output.chunks(size) {
                pane.handle_pty_bytes(chunk.to_vec());
            }
            let replies = pane.drain_messages_to_pty();
            assert_eq!(replies.len(), if background.is_some() { 3 } else { 2 });
            let updates = pane.drain_agent_theme_updates();
            let resolved = updates.last().unwrap().snapshot.as_ref().unwrap();
            assert_eq!(resolved.theme, "dark");
            assert_eq!(
                terminal_colors(resolved),
                [(10, Some((229, 229, 229))), (11, background)]
            );
        }
    }
}

#[test]
fn theme_job_markers_protect_the_shell_before_a_paused_job_ends() {
    use JobMarker::*;
    for partial in [
        b"\x1bP+q544e".as_slice(),
        b"\x1bPq#0",
        b"\x1b_Gq=2,a=d,",
        b"\x1b_Ga=t,f=24,s=8,v=9,i=7;",
        b"\x1b[?99",
        b"\x1b[31",
        b"\x1b]11;?\x1b",
        b"\x1b]2;title",
    ] {
        for prompt in ["PROMPT> echo ok", "$ echo ok", "echo ok"] {
            for size in [1, 3, 7, 1024] {
                let mut pane = make_pane_for_ingest();
                let initial = pane.web_terminal_frame(None).unwrap();
                pane.handle_pty_bytes(theme_marker("job", Start));
                pane.handle_pty_bytes(b"AGENT".to_vec());
                pane.handle_pty_bytes(partial.to_vec());
                let cursor = pane
                    .web_terminal_frame(Some(&initial.cursor))
                    .unwrap()
                    .cursor;
                let output = [
                    theme_marker("job", Pause),
                    format!("{prompt}\r\nok").into_bytes(),
                ]
                .concat();
                let queued: Vec<_> = output.chunks(size).map(<[u8]>::to_vec).collect();
                let expected = format!("AGENT{prompt}\nok");
                assert_eq!(
                    pane.full_dump(&queued, false).text.trim(),
                    expected,
                    "{partial:?} {size}"
                );
                for chunk in queued {
                    pane.handle_pty_bytes(chunk);
                }
                assert_eq!(pane.grid.dump_screen(false).trim(), expected);
                assert!(pane.drain_messages_to_pty().is_empty());
                assert_eq!(pane.grid.kitty_commands_handled(), 0);
                assert_eq!(pane.grid.title(), None);
                let frame = pane.web_terminal_frame(Some(&cursor)).unwrap();
                if !partial.starts_with(b"\x1b_G") {
                    assert!(frame.snapshot);
                }
                let data = String::from_utf8(frame.data).unwrap();
                assert!(data.contains(prompt), "{data:?}");
                assert!(pane.web_terminal_frame(None).is_some());
                assert!(pane.render(None).unwrap().is_some());
            }
        }
    }
}

#[test]
fn theme_paused_strings_can_finish_immediately_in_the_background() {
    use JobMarker::*;
    for command in [b"\x1bP+q544e\x1b\\".as_slice(), b"\x1b_Gq=2,a=d,d=A\x1b\\"] {
        let kitty = command.starts_with(b"\x1b_");
        for split in 1..command.len() {
            let mut pane = make_pane_for_ingest();
            let output = [
                theme_marker("job", Start),
                command[..split].to_vec(),
                theme_marker("job", Pause),
                command[split..].to_vec(),
                b"PROMPT>".to_vec(),
            ]
            .concat();
            let queued: Vec<_> = output.into_iter().map(|byte| vec![byte]).collect();
            assert_eq!(
                pane.full_dump(&queued, false).text.trim(),
                "PROMPT>",
                "{command:?} {split}"
            );
            for chunk in queued {
                pane.handle_pty_bytes(chunk);
            }
            assert_eq!(pane.grid.dump_screen(false).trim(), "PROMPT>");
            if kitty {
                assert_eq!(pane.grid.kitty_commands_handled(), 1);
            } else {
                assert_eq!(
                    pane.drain_messages_to_pty(),
                    [b"\x1bP0+r544e\x1b\\".to_vec()]
                );
            }
        }
    }
}

fn replay_paused_theme_command(
    command: &[u8],
    split: usize,
    size: usize,
    expected: &str,
) -> TerminalPane {
    use JobMarker::*;
    let stream = [
        theme_marker("job", Start),
        b"AGENT".to_vec(),
        command[..split].to_vec(),
        theme_marker("job", Pause),
        command[split..].to_vec(),
        b"DONE".to_vec(),
        theme_marker("job", End),
    ]
    .concat();
    let queued: Vec<_> = stream.chunks(size).map(<[u8]>::to_vec).collect();
    let mut pane = make_pane_for_ingest();
    let dump = pane.full_dump(&queued, false);
    assert_eq!(dump.text.trim(), expected, "split {split}, read {size}");
    for bytes in queued {
        pane.handle_pty_bytes(bytes);
    }
    assert_eq!(pane.full_dump(&[], false), dump);
    pane
}

#[test]
fn theme_paused_csi_reports_dispatch_without_printing_the_suffix() {
    use crate::host_query::HostQuery;
    for query in ["\x1b[?996n", "\x1b[6n", "\x1b[5n"] {
        for split in 1..query.len() {
            for size in [1, 3, 7, 1024] {
                let mut pane =
                    replay_paused_theme_command(query.as_bytes(), split, size, "AGENTDONE");
                let forwards = pane.drain_forwarded_queries();
                if query.contains('?') {
                    assert!(matches!(forwards.as_slice(), [HostQuery::ColorPaletteMode]));
                    assert!(pane.drain_messages_to_pty().is_empty());
                    let rest = pane.drain_pending_pty_input();
                    pane.handle_pty_bytes(rest);
                } else {
                    assert!(forwards.is_empty());
                    let reply = if query.ends_with("6n") {
                        "\x1b[1;6R"
                    } else {
                        "\x1b[0n"
                    };
                    assert_eq!(pane.drain_messages_to_pty(), [reply.as_bytes()]);
                }
                assert_eq!(pane.grid.dump_screen(false).trim(), "AGENTDONE");
            }
        }
    }
}

#[test]
fn theme_paused_sixel_keeps_image_and_cursor_across_every_split() {
    let command = b"\x1bPq#0;2;100;0;0~~~~\x1b\\";
    for split in 1..command.len() {
        for size in [1, 3, 7, 1024] {
            let mut pane = replay_paused_theme_command(command, split, size, "AGENT\n     DONE");
            assert_eq!(pane.render(None).unwrap().unwrap().2.len(), 1);
        }
    }
}

#[test]
fn theme_paused_kitty_upload_keeps_payload_and_acknowledgement() {
    for (height, width) in [(9, 8), (32, 32)] {
        let header = format!("\x1b_Ga=t,f=24,s={width},v={height},i=7;");
        let upload = format!("{header}{}\x1b\\", "A".repeat(width * height * 4));
        for split in [1, 3, header.len(), header.len() + 17, upload.len() - 1] {
            for size in [1, 3, 7, upload.len() + 1024] {
                let mut pane =
                    replay_paused_theme_command(upload.as_bytes(), split, size, "AGENTDONE");
                assert_eq!(pane.grid.kitty_commands_handled(), 1);
                assert_eq!(
                    pane.drain_messages_to_pty(),
                    [b"\x1b_Gi=7;OK\x1b\\".to_vec()]
                );
            }
        }
    }
}

#[test]
fn respawn_discards_incomplete_escape_sequences() {
    for keep in [false, true] {
        let mut pane = make_web_terminal_pane(40, 10);
        pane.handle_pty_bytes(b"old\x1b[3".to_vec());
        pane.hold(Some(0), false, RunCommand::default());
        pane.respawn(Some(RunCommand::default()), keep).unwrap();
        assert!(pane.parser_boundary.is_ground());
        pane.handle_pty_bytes(b"GREET".to_vec());
        assert_eq!(pane.dump_screen(false, None).trim_end(), "GREET");
        assert_eq!(pane.dump_screen(true, None).contains("old"), keep);
    }
}

#[test]
fn held_escape_discards_incomplete_escape_sequences_before_shell_output() {
    let mut pane = make_web_terminal_pane(40, 10);
    pane.handle_pty_bytes(b"old\x1b[3".to_vec());
    pane.hold(Some(0), false, RunCommand::default());
    assert!(matches!(
        pane.adjust_input_to_terminal(&None, vec![27], false, Some(ClientId::new(1))),
        Some(crate::pane::AdjustedInput::DropToShellInThisPane { .. })
    ));
    assert!(pane.parser_boundary.is_ground());
    pane.handle_pty_bytes(b"GREET".to_vec());
    assert_eq!(pane.dump_screen(true, None).trim_end(), "GREET");
}

#[test]
fn application_cursor_mode_changes_only_the_prefix_of_unmodified_cursor_keys() {
    use crate::pane::AdjustedInput;
    use yinz_types::keys::{BareKey, KeyWithModifier};

    let mut pane = agent_pane();
    let client = ClientId::new(1);
    for (mode, prefix) in [(b"\x1b[?1h", b'O'), (b"\x1b[?1l", b'[')] {
        pane.handle_pty_bytes(mode.to_vec());
        for (key, suffix) in [
            (BareKey::Up, b'A'),
            (BareKey::Down, b'B'),
            (BareKey::Right, b'C'),
            (BareKey::Left, b'D'),
            (BareKey::Home, b'H'),
            (BareKey::End, b'F'),
        ] {
            let expected = [0x1b, prefix, suffix];
            let input =
                pane.adjust_input_to_terminal(&None, vec![0x1b, b'[', suffix], false, Some(client));
            assert!(
                matches!(input, Some(AdjustedInput::WriteBytesToTerminal(bytes)) if bytes == expected),
                "{key:?}"
            );
            if prefix == b'O' {
                let input = press_key(&mut pane, key, client);
                assert!(
                    matches!(input, Some(AdjustedInput::WriteBytesToTerminal(bytes)) if bytes == expected),
                    "{key:?}"
                );
            }
            let shifted = KeyWithModifier::new(key).with_shift_modifier();
            let mut raw = b"\x1b[1;2".to_vec();
            raw.push(suffix);
            let input =
                pane.adjust_input_to_terminal(&Some(shifted), raw.clone(), false, Some(client));
            assert!(
                matches!(input, Some(AdjustedInput::WriteBytesToTerminal(bytes)) if bytes == raw),
                "{key:?}"
            );
        }
    }
}

#[test]
fn a_pane_moved_to_another_session_is_painted_in_the_theme_of_that_session() {
    use yinz_terminal::panes::terminal_character::AnsiCode;
    let themed = |selection| {
        let mut pane = agent_pane();
        let mut colors = Style::default().colors;
        colors.text_selected.background = PaletteColor::Rgb(selection);
        pane.update_theme(colors);
        pane
    };
    let mut source = themed((200, 0, 0));
    source.handle_pty_bytes(b"hello world".to_vec());
    let mut moved = themed((0, 0, 200));
    moved
        .restore_terminal_state(&source.terminal_state().unwrap())
        .unwrap();
    moved.start_selection(&Position::new(0, 0), ClientId::new(1));
    moved.end_selection(&Position::new(0, 5), ClientId::new(1));
    let mut painted = |output: &str| {
        moved.handle_pty_bytes(output.as_bytes().to_vec());
        let (chunks, ..) = moved.render(None).unwrap()?;
        let highlights = chunks.iter().flat_map(|chunk| chunk.selection_and_colors());
        Some(highlights.map(|highlight| highlight.bg).collect::<Vec<_>>())
    };
    let own = Some(vec![Some(AnsiCode::RgbCode((0, 0, 200)))]);
    assert_eq!(painted(""), own);
    // The render inside the first update is missed, so the next one shows a frame kept for it.
    assert_eq!(painted("\x1b[?2026h\x1b[1;1Hone"), None);
    assert_eq!(painted("\x1b[?2026l\x1b[?2026h\x1b[1;1Htwo"), own);
}

#[test]
fn session_usage_survives_migration_but_not_exit_or_reuse() {
    let (mut source, command) = restored_agent("saved", "/work");
    source.set_agent_info(Some(agent_at("saved", "/work")));
    source.set_session_usage(Some(
        serde_json::from_str(r#"{"total_tokens":42}"#).unwrap(),
    ));
    let snapshot = source.migration_state().unwrap();
    let mut target = make_terminal_pane_for_bell();
    target.restore_migration_state(snapshot.clone()).unwrap();
    target.set_agent_info(Some(agent_at("saved", "/elsewhere")));
    assert_eq!(target.session_usage().unwrap().total_tokens, 42);
    target.hold(Some(0), false, command);
    assert!(target.session_usage().is_none());
    let mut held = target.migration_state().unwrap();
    held["session_usage"] = snapshot["session_usage"].clone();
    target.restore_migration_state(held).unwrap();
    assert!(target.session_usage().is_none());
    source.clear_agent_session_id();
    assert!(source.session_usage().is_none());
    let mut legacy = snapshot;
    legacy
        .as_object_mut()
        .unwrap()
        .remove("session_usage")
        .unwrap();
    target.restore_migration_state(legacy).unwrap();
    assert!(target.session_usage().is_none());
}

#[test]
fn an_interrupted_kitty_upload_hides_no_output_and_leaves_the_next_image_intact() {
    let first = b"\x1b_Ga=t,f=24,s=2,v=2,i=7,m=1;AAAAAAAA\x1b\\";
    let next = b"\x1b_Ga=t,f=24,s=1,v=1,i=8;AAAA\x1b\\";
    for (interrupted, prompt) in [
        // The next chunk, or the command that begins an upload, stops short.
        (b"\x1b_Gm=1;AAA".as_slice(), b"\x1b[31mPROMPT>".as_slice()),
        (b"\x1b_Gm=1;AAA\x1b", b"\x1b[31mPROMPT>"),
        (b"\x1b_Gm=1;AAA\x18", b"\x1b[31mPROMPT>"),
        (b"\x1b_Gm=1;AAA\x1a", b"\x1b[31mPROMPT>"),
        (b"\x1b_Gm=1;AAA", b""),
    ] {
        let stream = [first.as_slice(), interrupted, prompt, next].concat();
        for size in 1..=stream.len() {
            let context = format!("{interrupted:?}, {prompt:?}, read {size}");
            let queued: Vec<_> = stream.chunks(size).map(<[u8]>::to_vec).collect();
            let mut pane = make_pane_for_ingest();
            let dump = pane.full_dump(&queued, false);
            for bytes in queued {
                pane.handle_pty_bytes(bytes);
            }
            assert_eq!(pane.full_dump(&[], false), dump, "{context}");
            assert_eq!(
                dump.text.trim(),
                if prompt.is_empty() { "" } else { "PROMPT>" },
                "{context}"
            );
            assert_eq!(
                pane.drain_messages_to_pty(),
                [b"\x1b_Gi=8;OK\x1b\\".to_vec()],
                "{context}"
            );
        }
    }
}

#[test]
fn shell_output_over_a_paused_kitty_upload_leaves_the_next_image_intact() {
    use JobMarker::*;
    let interrupted = [b"\x1b_Gm=1;AAA".as_slice(), b"\x1b_Gm=1;AAA\x1b"];
    for (shell, chunk) in [b"PROMPT> ".as_slice(), b"\x1b[31mPROMPT> "]
        .into_iter()
        .flat_map(|shell| interrupted.map(|chunk| (shell, chunk)))
    {
        for end in [vec![], theme_marker("job", End)] {
            let stream = [
                theme_marker("job", Start),
                b"\x1b_Ga=t,f=24,s=2,v=2,i=7,m=1;AAAAAAAA\x1b\\".to_vec(),
                chunk.to_vec(),
                theme_marker("job", Pause),
                end.clone(),
                shell.to_vec(),
                b"\x1b_Ga=t,f=24,s=1,v=1,i=8;AAAA\x1b\\".to_vec(),
            ]
            .concat();
            for size in [1, 3, 7, stream.len()] {
                let queued: Vec<_> = stream.chunks(size).map(<[u8]>::to_vec).collect();
                let mut pane = make_pane_for_ingest();
                let dump = pane.full_dump(&queued, false);
                assert_eq!(dump.text.trim(), "PROMPT>");
                for bytes in queued {
                    pane.handle_pty_bytes(bytes);
                }
                assert_eq!(pane.full_dump(&[], false), dump);
                assert_eq!(
                    pane.drain_messages_to_pty(),
                    [b"\x1b_Gi=8;OK\x1b\\".to_vec()],
                    "{chunk:?}, {shell:?}, read {size}"
                );
            }
        }
    }
}

/// Spec: a chunk holds at most 4096 bytes, so a command beyond the capture limit is an error. The
/// client hears of it, and the chunks before it do not become part of the next image.
#[test]
fn an_oversized_kitty_command_is_refused() {
    let start = b"\x1b_Ga=t,f=24,s=2,v=2,i=7,m=1;AAAAAAAA\x1b\\".as_slice();
    let next = b"\x1b_Ga=t,f=24,s=1,v=1,i=8;AAAA\x1b\\after".as_slice();
    for (first, control, refused) in [
        (b"".as_slice(), "a=t,f=24,s=2,v=2,i=9", Some(9)),
        (b"", "a=t,f=24,s=2,v=2,i=9,q=2", None),
        (b"", "a=t,f=24,s=2,v=2", None),
        (start, "m=0", Some(7)),
    ] {
        let mut stream = [first, format!("\x1b_G{control};").as_bytes()].concat();
        stream.resize(stream.len() + 1_048_577, b'A');
        stream.extend_from_slice(b"\x1b\\");
        stream.extend_from_slice(next);
        for size in [4096, 1_000_000, stream.len()] {
            let mut pane = make_pane_for_ingest();
            for bytes in stream.chunks(size) {
                pane.handle_pty_bytes(bytes.to_vec());
            }
            let replies = pane.drain_messages_to_pty();
            let (last, errors) = replies.split_last().unwrap();
            assert_eq!(last, b"\x1b_Gi=8;OK\x1b\\", "{control}, read {size}");
            let errors: Vec<_> = errors
                .iter()
                .map(|reply| String::from_utf8_lossy(reply))
                .collect();
            let expected: Vec<_> = refused
                .iter()
                .map(|id| format!("\x1b_Gi={id};EINVAL:command too large\x1b\\"))
                .collect();
            assert_eq!(errors, expected, "{control}, read {size}");
            assert_eq!(pane.grid.dump_screen(false).trim(), "after");
        }
    }
}
