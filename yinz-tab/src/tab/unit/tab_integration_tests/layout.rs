use super::*;

#[test]
fn regular_fullscreen_needs_another_content_pane_and_leaves_the_bars_intact() {
    use super::agent_layout_admission::{default_tab, SHELL, STATUS_BAR, TAB_BAR};

    let client = ClientId::new(1);
    let second = PaneId::Terminal(TerminalId::new(2));
    let area = |tab: &Tab, id| {
        let geom = tab.get_pane_with_id(id).unwrap().current_geom();
        (geom.x, geom.y, geom.cols.as_usize(), geom.rows.as_usize())
    };
    let bars = |tab: &Tab| [TAB_BAR, STATUS_BAR].map(|id| area(tab, id));
    for (closed, survivor) in [(SHELL, second), (second, SHELL)] {
        let mut tab = default_tab();
        let original_bars = bars(&tab);
        let content = area(&tab, SHELL);
        tab.toggle_active_pane_fullscreen(client);
        assert_eq!(tab.fullscreen_pane_id(), None);

        tab.horizontal_split(second, None, None, client, None, None)
            .unwrap();
        tab.toggle_active_pane_fullscreen(client);
        assert_eq!(tab.fullscreen_pane_id(), Some(second));
        assert_eq!(area(&tab, second), content);
        assert_eq!(bars(&tab), original_bars);

        tab.toggle_active_pane_fullscreen(client);
        tab.close_pane(closed, false, None);
        assert_eq!(area(&tab, survivor), content);
        assert_eq!(bars(&tab), original_bars);
    }
}

#[test]
fn resizing_an_unframed_shell_never_reintroduces_frame_insets() {
    let (tx, rx) = channels::unbounded();
    let mut tab = create_new_tab_with_mock_pty_writer(
        Size { cols: 85, rows: 31 },
        ModeInfo::default(),
        SenderWithContext::new(tx),
    );
    tab.set_pane_frames(PaneFrameStyle::None);
    let id = crate::TerminalId::new(1);
    let _ = rx.try_iter().count();
    for size in [
        Size { cols: 67, rows: 14 },
        Size {
            cols: 125,
            rows: 38,
        },
    ] {
        tab.resize_whole_tab(size).unwrap();
        let pane = tab.get_pane_with_id(PaneId::Terminal(id)).unwrap();
        let sent = rx
            .try_iter()
            .filter_map(|(msg, _)| match msg {
                PtyWriteInstruction::ResizePty(target, cols, rows, ..) if target == id => {
                    Some((usize::from(cols), usize::from(rows)))
                },
                _ => None,
            })
            .last();
        assert_eq!(
            (pane.get_content_columns(), pane.get_content_rows()),
            (size.cols, size.rows)
        );
        assert_eq!(sent, Some((size.cols, size.rows)));
    }
}

#[test]
fn a_split_sends_both_ptys_their_final_content_sizes() {
    let client = TEST_TAB_CLIENT;
    let first = crate::TerminalId::new(1);
    let second = crate::TerminalId::new(2);
    let size = Size { cols: 97, rows: 35 };
    for style in [
        PaneFrameStyle::None,
        PaneFrameStyle::Titles,
        PaneFrameStyle::Full,
    ] {
        for split in [Tab::vertical_split, Tab::horizontal_split] {
            let (tx, rx) = channels::unbounded();
            let mut tab = create_new_tab_with_mock_pty_writer(
                size,
                ModeInfo::default(),
                SenderWithContext::new(tx),
            );
            tab.set_pane_frames(style);
            let original = tab
                .get_pane_with_id(PaneId::Terminal(first))
                .unwrap()
                .logical_size();
            let _ = rx.try_iter().count();
            split(
                &mut tab,
                PaneId::Terminal(second),
                None,
                None,
                client,
                None,
                None,
            )
            .unwrap();

            // The split queues resizes synchronously. Intermediate sizes are
            // allowed, but both shells must finish at their new grid size.
            let sent: HashMap<_, _> = rx
                .try_iter()
                .filter_map(|(msg, _)| match msg {
                    PtyWriteInstruction::ResizePty(id, cols, rows, ..) => Some((id, (cols, rows))),
                    _ => None,
                })
                .collect();
            for id in [first, second] {
                let pane = tab.get_pane_with_id(PaneId::Terminal(id)).unwrap();
                assert_ne!(pane.logical_size(), original);
                let expected = pane.pty_size(None);
                assert_eq!(
                    sent.get(&id),
                    Some(&(expected.cols, expected.rows)),
                    "{style:?}, {id:?}: {sent:?}"
                );
            }
        }
    }
}

#[test]
fn initial_contents_reach_tiled_and_floating_terminal_and_plugin_panes() {
    use yinz_types::input::layout::Run;
    use yinz_types::internal_ids::PluginId;

    let client = ClientId::new(1);
    for is_plugin in [false, true] {
        let (mut tab, _plugin_receiver) = create_new_tab_with_plugin_receiver(
            Size {
                cols: 120,
                rows: 40,
            },
            ModeInfo::default(),
        );
        tab.tiled_panes.drain();
        let plugin = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
            "yinz:fixture-plugin-for-tests",
            &None,
            None,
            None,
        )
        .unwrap();
        let run = is_plugin.then(|| Run::Plugin(plugin.clone()));
        let terminal_ids = if is_plugin {
            vec![]
        } else {
            vec![(TerminalId::new(1), None)]
        };
        let floating_terminal_ids = if is_plugin {
            vec![]
        } else {
            vec![(TerminalId::new(2), None)]
        };
        let plugin_ids = if is_plugin {
            HashMap::from([(plugin, vec![PluginId::new(1), PluginId::new(2)])])
        } else {
            HashMap::new()
        };
        tab.apply_layout(
            TiledPaneLayout {
                run: run.clone(),
                pane_initial_contents: Some("restored tiled".into()),
                ..Default::default()
            },
            vec![FloatingPaneLayout {
                run,
                pane_initial_contents: Some("restored floating".into()),
                ..Default::default()
            }],
            terminal_ids,
            floating_terminal_ids,
            plugin_ids,
            client,
            None,
        )
        .unwrap();

        let panes = if is_plugin {
            [
                PaneId::Plugin(PluginId::new(1)),
                PaneId::Plugin(PluginId::new(2)),
            ]
        } else {
            [
                PaneId::Terminal(TerminalId::new(1)),
                PaneId::Terminal(TerminalId::new(2)),
            ]
        };
        for (pane_id, expected) in panes
            .into_iter()
            .zip(["restored tiled", "restored floating"])
        {
            assert_eq!(
                tab.get_pane_with_id(pane_id)
                    .unwrap()
                    .dump_screen(false, Some(client))
                    .trim_end(),
                expected,
                "{pane_id:?}"
            );
        }
    }
}

#[test]
fn layout_reapplication_preserves_user_pane_names() {
    let mut tab = create_new_tab(
        Size {
            cols: 120,
            rows: 40,
        },
        ModeInfo::default(),
    );
    tab.tiled_panes.drain();
    let tiled_layout = TiledPaneLayout {
        name: Some("layout tiled".into()),
        ..Default::default()
    };
    let floating_layout = vec![FloatingPaneLayout {
        name: Some("layout floating".into()),
        ..Default::default()
    }];
    tab.apply_layout(
        tiled_layout.clone(),
        floating_layout.clone(),
        vec![(TerminalId::new(1), None)],
        vec![(TerminalId::new(2), None)],
        HashMap::new(),
        ClientId::new(1),
        None,
    )
    .unwrap();
    let names = [(1, "tiled"), (2, "floating")];
    for (id, name) in names {
        let pane_id = PaneId::Terminal(TerminalId::new(id));
        assert_eq!(
            tab.get_pane_with_id(pane_id).unwrap().current_title(),
            format!("layout {name}")
        );
        tab.rename_pane(format!("user {name}").into_bytes(), pane_id)
            .unwrap();
    }

    tab.layout_applier(None)
        .apply_tiled_panes_layout_to_existing_panes(&tiled_layout)
        .unwrap();
    tab.layout_applier(None)
        .apply_floating_panes_layout_to_existing_panes(&floating_layout)
        .unwrap();
    for (id, name) in names {
        assert_eq!(
            tab.get_pane_with_id(PaneId::Terminal(TerminalId::new(id)))
                .unwrap()
                .current_title(),
            format!("user {name}")
        );
    }

    tab.resize_whole_tab(Size {
        cols: 140,
        rows: 50,
    })
    .unwrap();
    for (id, name) in names {
        assert_eq!(
            tab.get_pane_with_id(PaneId::Terminal(TerminalId::new(id)))
                .unwrap()
                .current_title(),
            format!("user {name}")
        );
    }
}

#[test]
fn tab_with_basic_layout() {
    let layout = r#"
        layout {
            pane split_direction="Vertical" {
                pane
                pane split_direction="Horizontal" {
                    pane
                    pane
                }
            }
        }
    "#;
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut tab = create_new_tab_with_layout(size, ModeInfo::default(), layout);
    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}

#[test]
fn tab_with_layout_that_has_floating_panes() {
    let layout = r#"
        layout {
            pane
            floating_panes {
                pane
                pane
            }
        }
    "#;
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut tab = create_new_tab_with_layout(size, ModeInfo::default(), layout);
    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}

#[test]
fn titles_frame_style_with_fixed_size_pane() {
    let layout = r#"
        layout {
            pane split_direction="horizontal" {
                pane name="foo" {
                    size 7
                }
                pane
            }
        }
    "#;
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut tab = create_new_tab_with_layout(size, ModeInfo::default(), layout);
    tab.set_pane_frames(PaneFrameStyle::Titles);
    tab.handle_pty_bytes(
        crate::TerminalId::new(0),
        Vec::from("I am the fixed size pane".as_bytes()),
    )
    .unwrap();
    tab.handle_pty_bytes(
        crate::TerminalId::new(1),
        Vec::from("I am the flexible pane".as_bytes()),
    )
    .unwrap();
    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}

#[test]
fn tab_with_nested_layout() {
    let layout = r#"
        layout {
            pane_template name="top-and-vertical-sandwich" {
                pane
                vertical-sandwich {
                    pane
                }
            }
            pane_template name="vertical-sandwich" split_direction="vertical" {
                pane
                children
                pane
            }
            pane_template name="nested-vertical-sandwich" split_direction="vertical" {
                pane
                top-and-vertical-sandwich
                pane
            }
            nested-vertical-sandwich
        }
    "#;
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut tab = create_new_tab_with_layout(size, ModeInfo::default(), layout);
    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}

#[test]
fn tab_with_nested_uneven_layout() {
    let layout = r#"
        layout {
            pane_template name="horizontal-with-vertical-top" {
                pane split_direction="Vertical" {
                    pane
                    children
                }
                pane
            }
            horizontal-with-vertical-top name="my tab" {
                pane
                pane
            }
        }
    "#;
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut tab = create_new_tab_with_layout(size, ModeInfo::default(), layout);
    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}

fn tab_with_shared_plugin(
    plugin: crate::PluginId,
    first: ClientId,
    second: ClientId,
) -> (Tab, Receiver<(PluginInstruction, ErrorContext)>) {
    let (mut tab, receiver) =
        create_new_tab_with_plugin_receiver(Size { cols: 80, rows: 24 }, ModeInfo::default());
    tab.add_client(second, None).unwrap();
    let pane = PaneId::Plugin(plugin);
    tab.new_pane(
        pane,
        None,
        None,
        false,
        true,
        NewPanePlacement::Floating(None),
        Some(first),
        None,
    )
    .unwrap();
    (tab, receiver)
}

#[test]
fn plugin_enter_goes_only_to_the_client_that_pressed_it() {
    use yinz_types::data::Event;
    use yinz_types::keys::{BareKey, KeyWithModifier};

    let first = ClientId::new(1);
    let second = ClientId::new(2);
    let plugin = crate::PluginId::new(100);
    let (mut tab, receiver) = tab_with_shared_plugin(plugin, first, second);
    let enter = KeyWithModifier::new(BareKey::Enter);
    for (client, key) in [(first, Some(enter.clone())), (second, None)] {
        tab.focus_pane_with_id(PaneId::Plugin(plugin), true, false, client)
            .unwrap();
        tab.write_to_active_terminal(&key, vec![b'\r'], false, client, None)
            .unwrap();
        let received: Vec<_> = receiver
            .try_iter()
            .flat_map(|(instruction, _)| match instruction {
                PluginInstruction::Update(events) => events,
                _ => vec![],
            })
            .filter(|(_, _, event)| matches!(event, Event::Key(_)))
            .collect();
        assert_eq!(
            received,
            [(Some(plugin), Some(client), Event::Key(enter.clone()))]
        );
    }
}

#[test]
fn pasting_into_the_active_plugin_only_addresses_the_initiating_client() {
    use yinz_types::data::Event;

    let first = ClientId::new(1);
    let second = ClientId::new(2);
    let plugin = crate::PluginId::new(100);
    let (mut tab, receiver) = tab_with_shared_plugin(plugin, first, second);
    let pane = PaneId::Plugin(plugin);
    for (client, text) in [(second, "two"), (first, "one")] {
        tab.focus_pane_with_id(pane, true, false, client).unwrap();
        tab.paste_to_active_terminal(text.as_bytes().to_vec(), client, None)
            .unwrap();
    }
    let pastes: Vec<_> = receiver
        .try_iter()
        .flat_map(|(instruction, _)| match instruction {
            PluginInstruction::Update(events) => events,
            _ => vec![],
        })
        .filter_map(|(id, client, event)| match event {
            Event::PastedText(text) => Some((id, client, text)),
            _ => None,
        })
        .collect();
    assert_eq!(
        pastes,
        [
            (Some(plugin), Some(second), "two".to_owned()),
            (Some(plugin), Some(first), "one".to_owned()),
        ]
    );
}

#[test]
fn pane_bracketed_paste_ignored_when_not_in_bracketed_paste_mode() {
    // regression test for: https://github.com/zellij-org/zellij/issues/1687
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);

    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();

    let bracketed_paste_start = vec![27, 91, 50, 48, 48, 126]; // \u{1b}[200~
    let bracketed_paste_end = vec![27, 91, 50, 48, 49, 126]; // \u{1b}[201
    tab.write_to_active_terminal(&None, bracketed_paste_start, false, client_id, None)
        .unwrap();
    tab.write_to_active_terminal(&None, "test".as_bytes().to_vec(), false, client_id, None)
        .unwrap();
    tab.write_to_active_terminal(&None, bracketed_paste_end, false, client_id, None)
        .unwrap();

    pty_instruction_bus.exit();

    assert_eq!(pty_instruction_bus.clone_output(), vec!["", "test", ""]);
}

#[test]
fn pane_faux_scrolling_in_alternate_mode() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let lines_to_scroll = 3;

    let mut pty_instruction_bus = MockPtyInstructionBus::new();
    let mut tab = create_new_tab_with_mock_pty_writer(
        size,
        ModeInfo::default(),
        pty_instruction_bus.pty_write_sender(),
    );
    pty_instruction_bus.start();

    let enable_alternate_screen = String::from("\u{1b}[?1049h"); // CSI ? 1049 h -> switch to the Alternate Screen Buffer
    let set_application_mode = String::from("\u{1b}[?1h");

    // no output since alternate scren not active yet
    tab.handle_scrollwheel_up(&Position::new(1, 1), lines_to_scroll, client_id)
        .unwrap();
    tab.handle_scrollwheel_down(&Position::new(1, 1), lines_to_scroll, client_id)
        .unwrap();

    tab.handle_pty_bytes(
        crate::TerminalId::new(1),
        enable_alternate_screen.as_bytes().to_vec(),
    )
    .unwrap();
    // CSI A * lines_to_scroll, CSI B * lines_to_scroll
    tab.handle_scrollwheel_up(&Position::new(1, 1), lines_to_scroll, client_id)
        .unwrap();
    tab.handle_scrollwheel_down(&Position::new(1, 1), lines_to_scroll, client_id)
        .unwrap();

    tab.handle_pty_bytes(
        crate::TerminalId::new(1),
        set_application_mode.as_bytes().to_vec(),
    )
    .unwrap();
    // SS3 A * lines_to_scroll, SS3 B * lines_to_scroll
    tab.handle_scrollwheel_up(&Position::new(1, 1), lines_to_scroll, client_id)
        .unwrap();
    tab.handle_scrollwheel_down(&Position::new(1, 1), lines_to_scroll, client_id)
        .unwrap();

    pty_instruction_bus.exit();

    let mut expected: Vec<&str> = Vec::new();
    expected.append(&mut vec!["\u{1b}[A"; lines_to_scroll]);
    expected.append(&mut vec!["\u{1b}[B"; lines_to_scroll]);
    expected.append(&mut vec!["\u{1b}OA"; lines_to_scroll]);
    expected.append(&mut vec!["\u{1b}OB"; lines_to_scroll]);

    assert_eq!(pty_instruction_bus.clone_output(), expected);
}

#[test]
fn move_pane_focus_sends_tty_csi_event() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let tty_stdin_bytes = Arc::new(Mutex::new(BTreeMap::new()));
    let os_api = Box::new(FakeInputOutput {
        tty_stdin_bytes: tty_stdin_bytes.clone(),
        ..Default::default()
    });
    let mut tab = create_new_tab_with_os_api(size, ModeInfo::default(), &os_api);
    let new_pane_id_1 = PaneId::Terminal(crate::TerminalId::new(2));
    tab.new_pane(
        new_pane_id_1,
        None,
        None,
        false,
        true,
        NewPanePlacement::default(),
        Some(client_id),
        None,
    )
    .unwrap();
    tab.handle_pty_bytes(
        crate::TerminalId::new(1),
        // subscribe to focus events
        Vec::from("\u{1b}[?1004h".as_bytes()),
    )
    .unwrap();
    tab.handle_pty_bytes(
        crate::TerminalId::new(2),
        // subscribe to focus events
        Vec::from("\u{1b}[?1004h".as_bytes()),
    )
    .unwrap();
    tab.move_focus_left(client_id).unwrap();
    assert_snapshot!(format!("{:?}", *tty_stdin_bytes.lock().unwrap()));
}

#[test]
fn move_floating_pane_focus_sends_tty_csi_event() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let tty_stdin_bytes = Arc::new(Mutex::new(BTreeMap::new()));
    let os_api = Box::new(FakeInputOutput {
        tty_stdin_bytes: tty_stdin_bytes.clone(),
        ..Default::default()
    });
    let mut tab = create_new_tab_with_os_api(size, ModeInfo::default(), &os_api);
    let new_pane_id_1 = PaneId::Terminal(crate::TerminalId::new(2));
    let new_pane_id_2 = PaneId::Terminal(crate::TerminalId::new(3));

    tab.toggle_floating_panes(Some(client_id), None, None)
        .unwrap();
    tab.new_pane(
        new_pane_id_1,
        None,
        None,
        false,
        true,
        NewPanePlacement::default(),
        Some(client_id),
        None,
    )
    .unwrap();
    tab.new_pane(
        new_pane_id_2,
        None,
        None,
        false,
        true,
        NewPanePlacement::default(),
        Some(client_id),
        None,
    )
    .unwrap();
    tab.handle_pty_bytes(
        crate::TerminalId::new(1),
        // subscribe to focus events
        Vec::from("\u{1b}[?1004h".as_bytes()),
    )
    .unwrap();
    tab.handle_pty_bytes(
        crate::TerminalId::new(2),
        // subscribe to focus events
        Vec::from("\u{1b}[?1004h".as_bytes()),
    )
    .unwrap();
    tab.handle_pty_bytes(
        crate::TerminalId::new(3),
        // subscribe to focus events
        Vec::from("\u{1b}[?1004h".as_bytes()),
    )
    .unwrap();
    tab.move_focus_left(client_id).unwrap();
    assert_snapshot!(format!("{:?}", *tty_stdin_bytes.lock().unwrap()));
}

#[test]
fn toggle_floating_panes_on_sends_tty_csi_event() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let tty_stdin_bytes = Arc::new(Mutex::new(BTreeMap::new()));
    let os_api = Box::new(FakeInputOutput {
        tty_stdin_bytes: tty_stdin_bytes.clone(),
        ..Default::default()
    });
    let mut tab = create_new_tab_with_os_api(size, ModeInfo::default(), &os_api);
    let new_pane_id_1 = PaneId::Terminal(crate::TerminalId::new(2));
    let new_pane_id_2 = PaneId::Terminal(crate::TerminalId::new(3));

    tab.toggle_floating_panes(Some(client_id), None, None)
        .unwrap();
    tab.new_pane(
        new_pane_id_1,
        None,
        None,
        false,
        true,
        NewPanePlacement::default(),
        Some(client_id),
        None,
    )
    .unwrap();
    tab.new_pane(
        new_pane_id_2,
        None,
        None,
        false,
        true,
        NewPanePlacement::default(),
        Some(client_id),
        None,
    )
    .unwrap();
    tab.toggle_floating_panes(Some(client_id), None, None)
        .unwrap();
    tab.handle_pty_bytes(
        crate::TerminalId::new(1),
        // subscribe to focus events
        Vec::from("\u{1b}[?1004h".as_bytes()),
    )
    .unwrap();
    tab.handle_pty_bytes(
        crate::TerminalId::new(2),
        // subscribe to focus events
        Vec::from("\u{1b}[?1004h".as_bytes()),
    )
    .unwrap();
    tab.handle_pty_bytes(
        crate::TerminalId::new(3),
        // subscribe to focus events
        Vec::from("\u{1b}[?1004h".as_bytes()),
    )
    .unwrap();
    tab.toggle_floating_panes(Some(client_id), None, None)
        .unwrap();
    assert_snapshot!(format!("{:?}", *tty_stdin_bytes.lock().unwrap()));
}

#[test]
fn toggle_floating_panes_off_sends_tty_csi_event() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let tty_stdin_bytes = Arc::new(Mutex::new(BTreeMap::new()));
    let os_api = Box::new(FakeInputOutput {
        tty_stdin_bytes: tty_stdin_bytes.clone(),
        ..Default::default()
    });
    let mut tab = create_new_tab_with_os_api(size, ModeInfo::default(), &os_api);
    let new_pane_id_1 = PaneId::Terminal(crate::TerminalId::new(2));
    let new_pane_id_2 = PaneId::Terminal(crate::TerminalId::new(3));

    tab.toggle_floating_panes(Some(client_id), None, None)
        .unwrap();
    tab.new_pane(
        new_pane_id_1,
        None,
        None,
        false,
        true,
        NewPanePlacement::default(),
        Some(client_id),
        None,
    )
    .unwrap();
    tab.new_pane(
        new_pane_id_2,
        None,
        None,
        false,
        true,
        NewPanePlacement::default(),
        Some(client_id),
        None,
    )
    .unwrap();
    tab.handle_pty_bytes(
        crate::TerminalId::new(1),
        // subscribe to focus events
        Vec::from("\u{1b}[?1004h".as_bytes()),
    )
    .unwrap();
    tab.handle_pty_bytes(
        crate::TerminalId::new(2),
        // subscribe to focus events
        Vec::from("\u{1b}[?1004h".as_bytes()),
    )
    .unwrap();
    tab.handle_pty_bytes(
        crate::TerminalId::new(3),
        // subscribe to focus events
        Vec::from("\u{1b}[?1004h".as_bytes()),
    )
    .unwrap();
    tab.toggle_floating_panes(Some(client_id), None, None)
        .unwrap();
    assert_snapshot!(format!("{:?}", *tty_stdin_bytes.lock().unwrap()));
}

#[test]
fn a_resize_tells_only_the_panes_whose_size_changed() {
    // pane 1 | pane 2 | pane 3, pane 2 focused and grown to the right: pane 2 and pane 3
    // change size, pane 1 does not - and used to get a pty resize (a SIGWINCH) anyway,
    // on every step of a held resize key.
    let (tx, rx) = channels::unbounded();
    let mut tab = create_new_tab_with_mock_pty_writer(
        Size {
            cols: 121,
            rows: 20,
        },
        ModeInfo::default(),
        SenderWithContext::new(tx),
    );
    let client_id = crate::ClientId::new(1);
    let pane = |n: u32| PaneId::Terminal(crate::TerminalId::new(n));
    tab.vertical_split(pane(2), None, None, client_id, None, None)
        .unwrap();
    tab.vertical_split(pane(3), None, None, client_id, None, None)
        .unwrap();
    tab.move_focus_left(client_id).unwrap();
    assert_eq!(
        tab.get_active_pane_id(client_id),
        Some(pane(2)),
        "precondition"
    );
    let content_sizes = |tab: &Tab| -> HashMap<PaneId, (usize, usize)> {
        tab.tiled_panes
            .get_panes()
            .map(|(id, pane)| (*id, (pane.get_content_columns(), pane.get_content_rows())))
            .collect()
    };
    let before = content_sizes(&tab);
    let _ = rx.try_iter().count();

    tab.resize(
        client_id,
        yinz_types::geometry::ResizeStrategy::new(
            yinz_types::geometry::Resize::Increase,
            Some(yinz_types::geometry::Direction::Right),
        ),
    )
    .unwrap();

    let after = content_sizes(&tab);
    let changed: HashSet<PaneId> = after
        .iter()
        .filter(|(id, size)| before.get(*id) != Some(*size))
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(
        changed,
        HashSet::from([pane(2), pane(3)]),
        "precondition: the resize moves one boundary"
    );
    let resized: HashSet<PaneId> = rx
        .try_iter()
        .filter_map(|(msg, _)| match msg {
            PtyWriteInstruction::ResizePty(id, ..) => Some(PaneId::Terminal(id)),
            _ => None,
        })
        .collect();
    assert_eq!(resized, changed);
}

fn render_split_row_of_ui_panes_at_top(pane_frame_style: PaneFrameStyle) -> String {
    let layout = r#"
        layout {
            pane size=1 split_direction="vertical" {
                pane size=55
                pane
            }
            pane
        }
    "#;
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut tab = create_new_tab_with_layout(size, ModeInfo::default(), layout);
    tab.set_pane_frames(pane_frame_style);
    let mut panes_by_position: Vec<(usize, usize, crate::TerminalId)> = tab
        .tiled_panes
        .get_panes()
        .filter_map(|(pane_id, pane)| match pane_id {
            PaneId::Terminal(terminal_id) => Some((pane.y(), pane.x(), *terminal_id)),
            PaneId::Plugin(_) => None,
        })
        .collect();
    panes_by_position.sort_unstable();
    let [(_, _, left_bar_id), (_, _, right_bar_id), (_, _, main_pane_id)] = panes_by_position[..]
    else {
        panic!("unexpected panes: {:?}", panes_by_position);
    };
    tab.set_pane_selectable(PaneId::Terminal(left_bar_id), false);
    tab.set_pane_selectable(PaneId::Terminal(right_bar_id), false);
    tab.handle_pty_bytes(left_bar_id, Vec::from("I am the left bar".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(right_bar_id, Vec::from("I am the right bar".as_bytes()))
        .unwrap();
    tab.handle_pty_bytes(main_pane_id, Vec::from("I am the main pane".as_bytes()))
        .unwrap();
    let mut output = Output::default();
    tab.render(&mut output, None).unwrap();
    take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    )
}

#[test]
fn titles_frame_style_with_split_row_of_ui_panes_at_top() {
    let snapshot = render_split_row_of_ui_panes_at_top(PaneFrameStyle::Titles);
    assert_snapshot!(snapshot);
}

#[test]
fn no_frame_style_with_split_row_of_ui_panes_at_top() {
    let snapshot = render_split_row_of_ui_panes_at_top(PaneFrameStyle::None);
    assert_snapshot!(snapshot);
}

#[test]
fn bulk_focus_events_are_unique_and_only_for_connected_clients() {
    use yinz_panes::panes::ActivePanes;
    let os_api = Box::new(FakeInputOutput::default());
    let mut tab = create_new_tab_with_os_api(
        Size {
            cols: 120,
            rows: 20,
        },
        ModeInfo::default(),
        &os_api,
    );
    let first = ClientId::new(1);
    let second = ClientId::new(2);
    let absent = ClientId::new(3);
    let left = PaneId::Terminal(TerminalId::new(1));
    let right = PaneId::Terminal(TerminalId::new(2));
    tab.vertical_split(right, None, None, first, None, None)
        .unwrap();
    for id in [TerminalId::new(1), TerminalId::new(2)] {
        tab.handle_pty_bytes(id, b"\x1b[?1004h".to_vec()).unwrap();
    }
    let panes = tab.tiled_panes.drain();
    let tty_stdin = os_api.tty_stdin_bytes.clone();
    let terminal_io: std::sync::Arc<dyn TerminalIo> = std::sync::Arc::new(*os_api);
    let mut active = ActivePanes::new(terminal_io);
    active.insert(first, left, &panes);
    active.insert(second, left, &panes);
    active.insert(absent, right, &panes);
    tty_stdin.lock().unwrap().clear();
    let connected = HashSet::from([first, second]);
    active.unfocus_all_panes(&panes, &connected);
    active.focus_all_panes(&panes, &connected);
    assert_eq!(
        *tty_stdin.lock().unwrap(),
        BTreeMap::from([(TerminalId::new(1), b"\x1b[O\x1b[I".to_vec())])
    );
    tty_stdin.lock().unwrap().clear();
    active.insert(first, PaneId::Terminal(TerminalId::new(99)), &panes);
    assert_eq!(active.get(&first), Some(&left));
    assert!(tty_stdin.lock().unwrap().is_empty());
}

/// Tiled geoms sorted top to bottom, checking that they tile `rows` rows and that the pane below
/// the fixed parent starts at row 10.
fn assert_fixed_parent_keeps_ten_rows(tab: &Tab, rows: usize, what: &str) {
    let mut geoms: Vec<yinz_types::pane_size::PaneGeom> = tab
        .get_tiled_panes()
        .map(|(_, pane)| pane.position_and_size())
        .collect();
    geoms.sort_by_key(|geom| geom.y);
    let mut y = 0;
    for geom in &geoms {
        assert_eq!(geom.y, y, "{what} at {rows} rows: {geoms:#?}");
        y += geom.rows.as_usize();
    }
    assert_eq!(y, rows, "{what} at {rows} rows: {geoms:#?}");
    let last = geoms.last().unwrap();
    assert_eq!(last.y, 10, "{what} at {rows} rows: {geoms:#?}");
}

#[test]
fn fixed_size_parents_keep_their_size_with_flexible_children() {
    // Each layout puts 10 rows of flexible children in a fixed parent, above a flexible pane.
    for layout in [
        r#"layout { pane size=10 stacked=true { pane; pane; pane; }; pane; }"#,
        r#"layout { pane size=10 split_direction="horizontal" { pane; pane; }; pane; }"#,
    ] {
        for rows in [40, 60, 30] {
            let mut tab = create_new_tab_with_layout(
                Size {
                    cols: 121,
                    rows: 40,
                },
                ModeInfo::default(),
                layout,
            );
            tab.resize_whole_tab(Size { cols: 121, rows }).unwrap();
            assert_fixed_parent_keeps_ten_rows(&tab, rows, layout);
        }
    }
}

#[test]
fn fixed_height_stack_keeps_its_height_through_the_pane_resizer() {
    let layout = r#"layout { pane size=10 stacked=true { pane; pane; pane; }; pane; }"#;
    // The resizer collects its constraints in a randomly seeded set, so repeat to try several
    // insertion orders.
    for attempt in 0..16 {
        let mut tab = create_new_tab_with_layout(
            Size {
                cols: 121,
                rows: 40,
            },
            ModeInfo::default(),
            layout,
        );
        // A damaged swap layout is not reapplied on resize: the pane resizer alone lays out the
        // tab, from the constraints the panes carry.
        tab.swap_layouts.set_is_tiled_damaged();
        let what = format!("{layout} (attempt {attempt})");
        for rows in [60, 30, 45] {
            tab.resize_whole_tab(Size { cols: 121, rows }).unwrap();
            assert_fixed_parent_keeps_ten_rows(&tab, rows, &what);
        }

        // Moving the expanded member keeps the stack's height too.
        let stacked: Vec<PaneId> = {
            let mut stacked: Vec<_> = tab
                .get_tiled_panes()
                .filter(|(_, pane)| pane.position_and_size().is_stacked())
                .map(|(id, pane)| (pane.position_and_size().y, *id))
                .collect();
            stacked.sort();
            stacked.into_iter().map(|(_, id)| id).collect()
        };
        assert_eq!(stacked.len(), 3, "{what}");
        tab.tiled_panes.expand_pane_in_stack(stacked[0]);
        for rows in [50, 35] {
            tab.resize_whole_tab(Size { cols: 121, rows }).unwrap();
            assert_fixed_parent_keeps_ten_rows(&tab, rows, &what);
        }
        let first = tab
            .get_tiled_panes()
            .find(|(id, _)| **id == stacked[0])
            .map(|(_, pane)| pane.position_and_size())
            .unwrap();
        assert!(first.is_expanded_in_stack(), "{what}: {first:#?}");
        assert_eq!(
            (first.y, first.rows.as_usize()),
            (0, 8),
            "{what}: {first:#?}"
        );
    }
}

/// Every pane outside a stack whose rows are fixed shows exactly the rows its constraint names.
fn assert_fixed_constraints_match_their_rows(tab: &Tab, what: &str) {
    for (id, pane) in tab.get_tiled_panes() {
        let geom = pane.position_and_size();
        if let yinz_types::pane_size::Constraint::Fixed(fixed) = geom.rows.constraint
            && !geom.is_stacked()
        {
            assert_eq!(fixed, geom.rows.as_usize(), "{what}: {id:?} {geom:#?}");
        }
    }
}

#[test]
fn breaking_a_pane_out_of_a_fixed_height_stack_keeps_its_height() {
    let layout = r#"layout { pane size=10 stacked=true { pane; pane; pane; }; pane; }"#;
    let client_id = ClientId::new(1);
    // The expanded member at the bottom breaks out upwards; one higher up breaks out downwards.
    for expand in [None, Some(0), Some(1)] {
        let mut tab = create_new_tab_with_layout(
            Size {
                cols: 121,
                rows: 40,
            },
            ModeInfo::default(),
            layout,
        );
        let stacked: Vec<PaneId> = {
            let mut stacked: Vec<_> = tab
                .get_tiled_panes()
                .filter(|(_, pane)| pane.position_and_size().is_stacked())
                .map(|(id, pane)| (pane.position_and_size().y, *id))
                .collect();
            stacked.sort();
            stacked.into_iter().map(|(_, id)| id).collect()
        };
        assert_eq!(stacked.len(), 3, "{layout}");
        if let Some(index) = expand {
            tab.tiled_panes.expand_pane_in_stack(stacked[index]);
        }
        tab.focus_pane_with_id(stacked[0], false, false, client_id)
            .unwrap();
        let what = format!("{layout} expanding {expand:?}");
        tab.resize(client_id, ResizeStrategy::new(Resize::Decrease, None))
            .unwrap();
        let broken_out = tab
            .get_tiled_panes()
            .filter(|(id, pane)| stacked.contains(id) && !pane.position_and_size().is_stacked())
            .count();
        assert_eq!(broken_out, 1, "{what}");
        assert_fixed_parent_keeps_ten_rows(&tab, 40, &what);
        assert_fixed_constraints_match_their_rows(&tab, &what);
        for rows in [60, 30, 45] {
            tab.resize_whole_tab(Size { cols: 121, rows }).unwrap();
            assert_fixed_parent_keeps_ten_rows(&tab, rows, &what);
            assert_fixed_constraints_match_their_rows(&tab, &what);
        }
    }
}
