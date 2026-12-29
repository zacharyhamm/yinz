use super::*;

const CONFIG: &str = r#"
show_startup_tips false
keybinds clear-defaults=true {
    normal {
        bind "n" { GoToNextTab; }
        bind "h" { MoveFocus "Left"; }
        bind "l" { MoveFocus "Right"; }
    }
}
"#;

// Write each byte before echoing it. No shell prompt or line discipline can
// consume a stray key or make a lost sentinel look delivered.
const RECORD: &str = r#"stty raw -echo
: > "$2"
printf '%s' "$1"
while IFS= read -r -N "${3:-1}" key; do
    printf '%s' "$key" >> "$2"
    case "$key" in
        *[abc]) printf 'END-%s' "${key: -1}" ;;
        *) printf '%s' "$key" ;;
    esac
done
"#;
const MARKERS: [&str; 3] = ["HOME>", "WEST>", "EAST>"];

fn recorders<const N: usize>(root: &str, markers: [&str; N]) -> [String; N] {
    markers.map(|marker| {
        format!(r#"pane command="bash" {{ args "{root}/record" "{marker}" "{root}/{marker}"; }}"#)
    })
}

fn layout(root: &str) -> String {
    let [home, west, east] = recorders(root, MARKERS);
    format!(
        r#"layout {{
        tab focus=true {{ {home}; }}
        tab {{ pane split_direction="vertical" {{ {west}; {east}; }}; }}
    }}"#
    )
}

fn at_prompt(rows: &[String], cursor: Option<(usize, usize)>, marker: &str) -> bool {
    let Some((row, col)) = cursor else {
        return false;
    };
    let prefix: String = rows[row].chars().take(col).collect();
    prefix
        .trim_end_matches(|c: char| c.is_ascii_digit())
        .ends_with(marker)
}

fn applied(w: &ForwardedWindow, marker: &str) -> bool {
    let state = w.state();
    at_prompt(
        &w.applied_rows(),
        state.cursor_is_visible().then(|| state.cursor_position()),
        marker,
    )
}

fn measure(window: &mut ForwardedWindow, label: &str, records: impl Fn() -> [String; 3]) {
    window
        .pump_until("initial home focus", TIMEOUT, |w| applied(w, MARKERS[0]))
        .unwrap();
    let mut expected = MARKERS.map(|_| String::new());
    for (i, (kind, key, target)) in [
        ("cold", "n", 1),
        ("focus", "l", 2),
        ("focus", "h", 1),
        ("warm", "n", 0),
        ("warm", "n", 1),
        ("focus", "l", 2),
        ("focus", "h", 1),
        ("warm", "n", 0),
        ("warm", "n", 1),
    ]
    .into_iter()
    .enumerate()
    {
        let marker = MARKERS[target];
        assert!(!applied(window, marker));
        if kind == "focus" {
            assert!(window.shows(marker), "focus target must already be visible");
        }
        let sentinel = i.to_string();
        expected[target].push_str(&sentinel);
        let echo = format!("{marker}{}", expected[target]);
        let mut draw = None;
        let mut confirmation = None;
        let start = Instant::now();
        window.key(key).unwrap();
        window.key(&sentinel).unwrap();
        window
            .pump_until(&echo, TIMEOUT, |w| {
                if applied(w, marker) {
                    confirmation.get_or_insert_with(|| start.elapsed());
                }
                if at_prompt(&w.drawn_rows(), w.drawn_cursor(), marker) {
                    draw.get_or_insert_with(|| start.elapsed());
                }
                draw.is_some()
                    && confirmation.is_some()
                    && applied(w, marker)
                    && w.shows(&echo)
                    && (target == 0 || (w.shows(MARKERS[1]) && w.shows(MARKERS[2])))
            })
            .unwrap_or_else(|e| {
                panic!(
                    "{label} {kind} {e}: {:?} {:?} {:?}",
                    window.state().cursor_position(),
                    window.applied_rows(),
                    records()
                )
            });
        assert_eq!(records(), expected, "{label} after move {i}");
        println!(
            "navigation {label} {kind} {marker} draw={:.3}ms applied={:.3}ms",
            draw.unwrap().as_secs_f64() * 1000.,
            confirmation.unwrap().as_secs_f64() * 1000.
        );
    }
    finish(window, label, expected, records);
}

fn finish(
    window: &mut ForwardedWindow,
    label: &str,
    mut expected: [String; 3],
    records: impl Fn() -> [String; 3],
) {
    // Timing ends on WEST. Each recorder appends before echoing, so its
    // end marker orders the final snapshot after even a hidden queued digit.
    for (target, movement, end) in [(1, None, "b"), (2, Some("l"), "c"), (0, Some("n"), "a")] {
        let marker = MARKERS[target];
        if let Some(key) = movement {
            window.key(key).unwrap();
        }
        window
            .pump_until(marker, TIMEOUT, |w| applied(w, marker))
            .unwrap();
        window.key(end).unwrap();
        expected[target].push_str(end);
        let echo = format!("END-{end}");
        window
            .pump_until(&echo, TIMEOUT, |w| w.shows(&echo))
            .unwrap();
    }
    assert_eq!(records(), expected, "{label} final histories");
}

#[test]
#[ignore = "uses the worktree binary and fixture shim"]
fn local_control() {
    with_local_window(RECORD, |window, records| measure(window, "local", records));
}

#[test]
#[ignore = "uses the worktree binary and fixture shim"]
#[should_panic(expected = "queued duplicate final histories")]
fn local_queued_duplicate() {
    // HOME cannot append its stray 8 until the next byte arrives. WEST
    // can echo the intended 8 while all three logs still look correct.
    let record = format!("[[ $1 == 'HOME>' ]] && set -- \"$@\" 2\n{RECORD}");
    with_local_window(&record, |window, records| {
        window
            .pump_until("home", TIMEOUT, |w| applied(w, MARKERS[0]))
            .unwrap();
        window.key("8").unwrap();
        window.key("n").unwrap();
        window.key("8").unwrap();
        window
            .pump_until("WEST>8", TIMEOUT, |w| {
                w.shows("WEST>8") && w.shows(MARKERS[2])
            })
            .unwrap();
        let expected = ["", "8", ""].map(String::from);
        assert_eq!(records(), expected);
        finish(window, "queued duplicate", expected, records);
    });
}

fn with_local_window(
    record: &str,
    run: impl FnOnce(&mut ForwardedWindow, &dyn Fn() -> [String; 3]),
) {
    with_recorders(record, CONFIG, MARKERS, layout, run);
}

fn with_recorders<const N: usize>(
    record: &str,
    config: &str,
    markers: [&str; N],
    layout: impl FnOnce(&str) -> String,
    run: impl FnOnce(&mut ForwardedWindow, &dyn Fn() -> [String; N]),
) {
    use interprocess::os::unix::uds_local_socket::Stream;
    use std::os::unix::net::UnixStream;
    let local = Local::without_ssh();
    let root = local.root();
    let name = unique("nav");
    let opts = local.configure("quic");
    std::fs::write(root.join("config/config.kdl"), config).unwrap();
    std::fs::write(root.join("record"), record).unwrap();
    local.run(
        &[
            "--layout-string",
            &layout(root.to_str().unwrap()),
            "attach",
            "--create-background",
            &name,
        ],
        "create",
    );
    struct Cleanup<'a>(&'a Local, &'a str);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let (mut command, _) = self
                .0
                .command(Mode::Pass, &["kill-session", self.1], "kill");
            let _ = command.status();
        }
    }
    let _cleanup = Cleanup(&local, &name);
    let socket = UnixStream::connect(local.paths().socket_dir().join(&name)).unwrap();
    let mut window = ForwardedWindow::start(
        opts,
        yinz_cli::args::TerminalArgs {
            rows: Some(16),
            cols: Some(60),
            ..Default::default()
        },
        Stream::from(socket).into(),
        None,
        name.clone(),
        &Default::default(),
    )
    .unwrap();
    run(&mut window, &|| {
        markers.map(|marker| std::fs::read_to_string(root.join(marker)).unwrap())
    });
}

#[test]
#[ignore = "requires the Docker SSH fixture"]
fn remote_profiles() {
    let _lease = fixture();
    for profile in [Profile::Clean, Profile::Hotel, Profile::Zeus] {
        for attempt in 1..=3 {
            match remote_run(profile) {
                Ok(()) => break,
                Err(reason) if attempt < 3 => {
                    println!("{profile:?} setup {attempt}: {reason}, starting a fresh session");
                },
                Err(reason) => {
                    panic!("{profile:?} QUIC setup failed after {attempt} attempts: {reason}")
                },
            }
        }
    }
}

// As in continuous_run, only an invalid transport before the first move
// can request a fresh setup. Never discard a measured run.
fn remote_run(profile: Profile) -> Result<(), &'static str> {
    let far = Far::new();
    let name = unique("nav");
    far.own(&name);
    far.upload("record", RECORD);
    let config = far.upload("navigation.kdl", CONFIG);
    super::far(
        &format!(
            "yinz --config {config} --layout-string {} attach --create-background {name}",
            quote(&layout(&far.root))
        ),
        None,
    );
    let _relay = EndRelays(&name);
    let local = Local::new();
    let mut link = LinkProfile::apply(&repo(), Profile::Clean).unwrap();
    let mut window = recovering_window(&local, &name, "quic");
    window
        .pump_until("home", TIMEOUT, |w| applied(w, MARKERS[0]))
        .unwrap();
    assert_eq!(window.recovery_attempts(), 0);
    verify_transport(&local, "quic")?;
    link.set(profile).unwrap();
    measure(&mut window, &format!("{profile:?}"), || {
        MARKERS
            .map(|marker| far_direct(&format!("cat {}", quote(&format!("{}/{marker}", far.root)))))
    });
    verify_transport(&local, "quic").unwrap();
    assert_eq!(window.recovery_attempts(), 0);
    link.set(Profile::Clean).unwrap();
    drop(window);
    tunnel_released(&local, &name);
    Ok(())
}

#[test]
fn focus_preview_delivers_immediate_keys_to_the_server_selected_pane() {
    with_local_window(RECORD, |w, records| {
        w.pump_until("home", TIMEOUT, |w| applied(w, MARKERS[0]))
            .unwrap();
        w.key("n").unwrap();
        w.pump_until("west", TIMEOUT, |w| {
            applied(w, MARKERS[1])
                && w.shows(MARKERS[2])
                && w.state().navigation().is_some()
                && w.pane_metrics_confirmed()
        })
        .unwrap();
        let width = w.cell().0 as i32;
        w.key("l").unwrap();
        assert!(applied(w, MARKERS[1]));
        assert!(w
            .focus_preview()
            .is_some_and(|(x, cols)| x > 0 && x <= 45 * width && x + cols as i32 > 45 * width));
        w.key("1").unwrap();
        // The echo can precede the acknowledgement of the focus shortcut.
        // Until it arrives, a hover and click cannot safely assume EAST as the source.
        w.pump_until("east typed and acknowledged", TIMEOUT, |w| {
            applied(w, MARKERS[2])
                && w.shows("EAST>1")
                && w.pane_metrics_confirmed()
                && w.inputs_acknowledged()
        })
        .unwrap();
        w.pointer(4, 5).unwrap();
        w.left_button(true).unwrap();
        assert!(applied(w, MARKERS[2]));
        assert_eq!(w.focus_preview().unwrap().0, 0);
        w.key("2").unwrap();
        w.pointer(4, 8).unwrap();
        w.left_button(false).unwrap();
        w.key("3").unwrap();
        w.pump_until("west typed", TIMEOUT, |w| {
            applied(w, MARKERS[1]) && w.shows("WEST>23")
        })
        .unwrap();
        // No intervening frame. The server moves twice while the client
        // still sees WEST, and each digit belongs to a different pane.
        w.key("l").unwrap();
        w.key("4").unwrap();
        w.key("h").unwrap();
        assert!(w.focus_preview().is_none());
        w.key("5").unwrap();
        w.pump_until("rapid reversal", TIMEOUT, |w| {
            applied(w, MARKERS[1]) && w.shows("WEST>235") && w.shows("EAST>14")
        })
        .unwrap();
        finish(
            w,
            "focus preview",
            ["", "235", "14"].map(String::from),
            records,
        );
    });
}

#[test]
fn focus_preview_padding_press_then_right_types_in_middle_pane() {
    let markers = ["LEFT>", "MIDDLE>", "RIGHT>"];
    with_recorders(
        RECORD,
        &format!("{CONFIG}pane_frames false\nfocus_follows_mouse false\n"),
        markers,
        |root| {
            let [a, b, c] = recorders(root, markers);
            format!(r#"layout {{ pane split_direction="vertical" {{ {a}; {b}; {c}; }}; }}"#)
        },
        |w, records| {
            w.pump_until("left", TIMEOUT, |w| {
                applied(w, markers[0]) && markers.iter().all(|m| w.shows(m))
            })
            .unwrap();
            w.resize(yinz_types::pane_size::Size { rows: 20, cols: 75 })
                .unwrap();
            w.key("l").unwrap();
            w.pump_until("middle", TIMEOUT, |w| {
                applied(w, markers[1])
                    && w.state().size().cols == 75
                    && w.pane_metrics_confirmed()
                    && w.state().navigation().is_some()
            })
            .unwrap();
            w.rest_in_left_padding(10);
            w.left_button(true).unwrap();
            w.left_button(false).unwrap();
            assert!(w.focus_preview().is_none());
            w.key("l").unwrap();
            assert!(w.focus_preview().is_none());
            w.key("7").unwrap();
            w.pump_until("middle typed", TIMEOUT, |w| {
                applied(w, markers[1]) && w.shows("MIDDLE>7")
            })
            .unwrap_or_else(|e| panic!("{e} {:?} {:?}", w.applied_rows(), records()));
            assert_eq!(records(), ["", "7", ""]);
        },
    );
}

#[test]
fn focus_preview_defers_vertical_stack_moves_and_types_in_selected_members() {
    let markers = ["UPPER>", "FIRST>", "MIDDLE>", "LAST>", "LOWER>"];
    let config = r#"
        show_startup_tips false
        stacked_pane_list true
        keybinds clear-defaults=true {
            normal {
                bind "k" { MoveFocus "Up"; }
                bind "j" { MoveFocus "Down"; }
            }
        }
    "#;
    with_recorders(
        RECORD,
        config,
        markers,
        |root| {
            let [upper, first, middle, last, lower] = recorders(root, markers);
            let last = last.replacen("pane ", "pane expanded=true focus=true ", 1);
            format!(
                r#"layout {{
                    {upper}
                    pane stacked=true size="60%" {{ {first}; {middle}; {last}; }}
                    {lower}
                }}"#
            )
        },
        |w, records| {
            w.pump_until("last member", TIMEOUT, |w| {
                applied(w, markers[3]) && w.shows(markers[0]) && w.shows(markers[4])
            })
            .unwrap();
            w.resize(yinz_types::pane_size::Size { rows: 30, cols: 70 })
                .unwrap();
            w.pump_until("measured stack", TIMEOUT, |w| {
                applied(w, markers[3])
                    && w.state().size().cols == 70
                    && w.state().navigation().is_some()
                    && w.pane_metrics_confirmed()
            })
            .unwrap();
            w.key("k").unwrap();
            assert!(w.focus_preview().is_none());
            w.key("1").unwrap();
            w.pump_until("middle typed", TIMEOUT, |w| {
                applied(w, markers[2]) && w.shows("MIDDLE>1") && w.pane_metrics_confirmed()
            })
            .unwrap();
            w.key("j").unwrap();
            assert!(w.focus_preview().is_none());
            w.key("2").unwrap();
            w.pump_until("last typed", TIMEOUT, |w| {
                applied(w, markers[3]) && w.shows("LAST>2")
            })
            .unwrap();
            assert_eq!(records(), ["", "", "1", "2", ""]);
        },
    );
}

#[test]
fn focus_preview_defers_default_right_then_down_until_server_delivery() {
    let markers = ["NW>", "NE>", "SW>", "SE>"];
    with_recorders(
        RECORD,
        "show_startup_tips false",
        markers,
        |root| {
            let [nw, ne, sw, se] = recorders(root, markers);
            format!(
                r#"layout {{
                    pane split_direction="vertical" {{
                        pane split_direction="horizontal" {{ {nw}; {sw}; }}
                        pane split_direction="horizontal" {{ {ne}; {se}; }}
                    }}
                }}"#
            )
        },
        |w, records| {
            w.pump_until("top left", TIMEOUT, |w| {
                applied(w, markers[0]) && markers.iter().all(|m| w.shows(m))
            })
            .unwrap();
            // Publish the viewer measurements with a real grid change.
            w.resize(yinz_types::pane_size::Size { rows: 20, cols: 70 })
                .unwrap();
            w.pump_until("measured top left", TIMEOUT, |w| {
                applied(w, markers[0])
                    && w.state().size().cols == 70
                    && w.state().navigation().is_some()
                    && w.pane_metrics_confirmed()
            })
            .unwrap();
            // Leave both replies queued until the digit has been sent.
            w.alt_right().unwrap();
            assert!(w.focus_preview().is_none());
            w.alt_down().unwrap();
            assert!(applied(w, markers[0]));
            assert!(w.focus_preview().is_none());
            w.key("7").unwrap();
            w.pump_until("bottom right typed", TIMEOUT, |w| {
                applied(w, markers[3]) && w.shows("SE>7")
            })
            .unwrap_or_else(|e| panic!("{e} {:?} {:?}", w.applied_rows(), records()));
            assert_eq!(records(), ["", "", "", "7"]);
        },
    );
}

#[test]
fn focus_preview_defers_pane_cycle_then_right_until_server_delivery() {
    for (config, first) in [
        ("show_startup_tips false", "p"),
        (
            r#"show_startup_tips false
keybinds {
    normal {
        bind "q" { SwitchFocus; SwitchToMode "Pane"; }
        bind "l" { MoveFocus "Right"; }
    }
}"#,
            "q",
        ),
    ] {
        with_recorders(
            RECORD,
            config,
            MARKERS,
            |root| {
                let [a, b, c] = recorders(root, MARKERS);
                format!(r#"layout {{ pane split_direction="vertical" {{ {a}; {b}; {c}; }}; }}"#)
            },
            |w, records| {
                w.pump_until("three panes", TIMEOUT, |w| {
                    applied(w, MARKERS[0]) && MARKERS.iter().all(|m| w.shows(m))
                })
                .unwrap();
                w.resize(yinz_types::pane_size::Size { rows: 20, cols: 75 })
                    .unwrap();
                if first == "p" {
                    w.control('p').unwrap();
                }
                let key = first.parse().unwrap();
                w.pump_until("measured and routed", TIMEOUT, |w| {
                    applied(w, MARKERS[0])
                        && w.state().size().cols == 75
                        && w.pane_metrics_confirmed()
                        && w.state().navigation().is_some_and(|nav| {
                            nav.redirects
                                .as_ref()
                                .is_some_and(|keys| keys.contains(&key))
                        })
                })
                .unwrap();
                w.key(first).unwrap();
                assert!(w.focus_preview().is_none());
                w.key("l").unwrap();
                assert!(applied(w, MARKERS[0]));
                assert!(w.focus_preview().is_none());
                w.enter().unwrap();
                w.key("7").unwrap();
                w.pump_until("rightmost typed", TIMEOUT, |w| {
                    applied(w, MARKERS[2]) && w.shows("EAST>7")
                })
                .unwrap_or_else(|e| panic!("{e} {:?} {:?}", w.applied_rows(), records()));
                assert_eq!(records(), ["", "", "7"]);
            },
        );
    }
}
