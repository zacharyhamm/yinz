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

fn layout(root: &str) -> String {
    let [home, west, east] = MARKERS.map(|marker| {
        format!(r#"pane command="bash" {{ args "{root}/record" "{marker}" "{root}/{marker}"; }}"#)
    });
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
    use interprocess::os::unix::uds_local_socket::Stream;
    use std::os::unix::net::UnixStream;
    let local = Local::new();
    let root = local.root();
    let name = unique("nav");
    let opts = local.configure("quic");
    std::fs::write(root.join("config/config.kdl"), CONFIG).unwrap();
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
        MARKERS.map(|marker| std::fs::read_to_string(root.join(marker)).unwrap())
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
