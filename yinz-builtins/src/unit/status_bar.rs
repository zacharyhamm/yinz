use super::*;
use serde_json::json;
use std::{cell::Cell, rc::Rc};
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    types::{
        self as yinz_types,
        data::{InputMode, PluginInfo, SessionListSnapshot},
        input::actions::Action,
        text::sanitize,
    },
    v1,
};

const A: Actor = Actor {
    id: 1,
    generation: None,
};
struct Status {
    bar: Harness<StatusBar>,
    now: Rc<Cell<(i64, u64)>>,
}
fn session(id: u32) -> SessionInfo {
    SessionInfo {
        is_current_session: true,
        plugins: [(
            PluginId::new(id),
            PluginInfo {
                location: "yinz:agent-service".into(),
                ..Default::default()
            },
        )]
        .into(),
        ..Default::default()
    }
}
impl Status {
    fn new(classic: bool) -> Self {
        Self::start(classic, true)
    }

    fn start(classic: bool, discover: bool) -> Self {
        use EventType::*;
        let now = Rc::new(Cell::new((0, 0)));
        let clock = now.clone();
        let mut bar = Harness::start(StatusBar::with_clock(move || clock.get()), parent()).unwrap();
        bar.expect_refused(
            PluginCommand::FsMetadata {
                path: "/tmp/status-bar-tips.cache".into(),
                follow_symlinks: false,
            },
            "unavailable",
        )
        .unwrap();
        let mut s = Self { bar, now };
        s.command(PluginCommand::SetSelectable(false));
        s.zone(0, Some(0));
        s.timer(60.);
        s.command(PluginCommand::Subscribe(
            [
                Timer,
                ModifiersHeld,
                ModeUpdate,
                TabUpdate,
                PaneUpdate,
                SessionUpdate,
                CopyToClipboard,
                InputReceived,
                SystemClipboardFailure,
                InitialKeybinds,
                Mouse,
            ]
            .into(),
        ));
        s.command(PluginCommand::Subscribe([StatusSegments].into()));
        if discover {
            s.bar
                .expect(
                    PluginCommand::GetSessionList,
                    TypedReply::SessionList(SessionListSnapshot {
                        live_sessions: vec![session(42)],
                        ..Default::default()
                    }),
                )
                .unwrap();
            s.subscribe(42);
        } else {
            s.bar
                .expect_refused(PluginCommand::GetSessionList, "unavailable")
                .unwrap();
        }
        assert!(
            s.bar
                .load(A, [("classic".into(), classic.to_string())].into(), false)
                .unwrap()
                .loaded
        );
        s.bar.verify().unwrap();
        s
    }

    fn command(&mut self, c: PluginCommand) {
        self.bar.expect(c, TypedReply::Unit(())).unwrap();
    }

    fn subscribe(&mut self, id: u32) {
        self.command(PluginCommand::MessageToPlugin(
            MessageToPlugin::new("agent_counts_subscribe")
                .with_destination_plugin_id(PluginId::new(id)),
        ))
    }

    fn zone(&mut self, wall: i64, offset: Option<i32>) {
        let cmd = PluginCommand::GetLocalUtcOffset {
            epoch_ms: SignedUnixMillis::new(wall),
            client_id: None,
            timezone: None,
        };
        if offset.is_some() {
            self.bar
                .expect(cmd, TypedReply::NullableSigned(offset))
                .unwrap()
        } else {
            self.bar.expect_refused(cmd, "unavailable").unwrap()
        }
    }

    fn timer(&mut self, seconds: f64) {
        self.command(PluginCommand::SetTimeout(FractionalSeconds::new(seconds)))
    }

    fn event(&mut self, value: Value) -> bool {
        self.bar
            .update(A, serde_json::from_value(value).unwrap())
            .unwrap()
            .render_requested
    }

    fn pipe(&mut self, value: Value) -> bool {
        self.bar
            .pipe(A, serde_json::from_value(value).unwrap())
            .unwrap()
            .render_requested
    }

    fn count_message(&mut self, sender: u32, seq: u64, payload: Value) -> bool {
        self.pipe(json!({
            "source":{"Plugin":sender}, "name":"agent_counts", "payload":payload.to_string(),
            "args":{"seq":seq.to_string()}, "is_private":true
        }))
    }

    fn counts(&mut self, busy: u64, waiting: u64, idle: u64) -> bool {
        let payload = json!({
            "total":busy+waiting+idle, "busy":busy, "waiting":waiting, "idle":idle,
            "held":0,"exited":0,"unknown":0
        });
        self.count_message(42, self.bar.plugin().shared.stream.seq + 1, payload)
    }

    fn visible(&self) -> Value {
        let c = self.bar.plugin().shared.stream.counts;
        json!({"busy":c.busy,"waiting":c.waiting,"idle":c.idle})
    }

    fn set_time(&self, t: u64) {
        self.now.set((t as i64, t))
    }

    fn advance(&mut self, t: u64) -> bool {
        self.set_time(t);
        self.event(json!({"Timer":0}))
    }

    fn named(&self, name: &str) -> Vec<Value> {
        self.bar
            .commands()
            .iter()
            .map(|c| json!(c.decoded))
            .filter(|c| c.get(name).is_some())
            .collect()
    }

    fn frame(&mut self, actor: Actor, rows: usize, cols: usize) -> String {
        let v1::Value::Frame(frame) = self.bar.render(actor, rows, cols).unwrap().value.unwrap()
        else {
            panic!()
        };
        frame
    }

    fn render(&mut self, rows: usize, cols: usize) -> String {
        let output = self.frame(A, rows, cols);
        sanitize(&output) + &rendered_text(&output)
    }

    fn tab(&mut self) {
        self.event(json!({"TabUpdate":[TabInfo{active:true,selectable_tiled_panes_count:1,..Default::default()}]}));
    }

    fn mode(&mut self, mode: Value) {
        self.event(json!({"ModeUpdate":mode}));
    }
}

#[test]
fn shared_classic_keeps_owner_keys_after_retirement() {
    let mut s = Status::new(true);
    let b = Actor {
        id: 2,
        generation: Some("00000000-0000-0000-0000-000000000002".into()),
    };
    let keys = |key: &str| {
        Event::InitialKeybinds(vec![(
            InputMode::Normal,
            vec![(
                key.parse().unwrap(),
                vec![Action::SwitchToMode {
                    input_mode: InputMode::Pane,
                }],
            )],
        )])
    };
    s.bar.update(A, keys("Ctrl x")).unwrap();
    s.zone(0, Some(0));
    s.timer(60.);
    s.bar.update(b.clone(), keys("Ctrl z")).unwrap();
    for (actor, own, other) in [(A, "<x>", "<z>"), (b.clone(), "<z>", "<x>")] {
        s.bar
            .update(actor.clone(), Event::ModeUpdate(ModeInfo::default()))
            .unwrap();
        let row = sanitize(&s.frame(actor, 1, 300));
        assert!(row.contains(own) && !row.contains(other), "{row}");
    }
    s.bar
        .call(None, v1::Operation::RetireClient(v1::Retire { client: b }))
        .unwrap();
    assert_eq!(s.bar.plugin().views.len(), 1);
    s.bar
        .update(A, Event::ModeUpdate(ModeInfo::default()))
        .unwrap();
    let row = s.render(1, 301);
    assert!(row.contains("<x>") && !row.contains("<z>"), "{row}");
    s.zone(0, Some(0));
    s.timer(60.);
    let fresh = Actor {
        id: 2,
        generation: Some("00000000-0000-0000-0000-000000000003".into()),
    };
    assert!(!sanitize(&s.frame(fresh, 1, 300)).contains("<z>"));
    s.bar.verify().unwrap();
}

#[test]
fn clock_steps_and_hourly_retry() {
    let mut s = Status::new(false);
    for (wall, mono, offset, delay, time) in [
        (3600000, 60000, Some(19800), 60., "06:30"),
        (3599000, 120000, Some(-18000), 1., "19:59"),
        (7200000, 121000, None, 60., "02:00"),
        (10800000, 181000, Some(3600), 60., "04:00"),
    ] {
        s.zone(wall, offset);
        s.timer(delay);
        s.now.set((wall, mono));
        assert!(s.event(json!({"Timer":0})));
        assert!(s.render(1, 200).contains(time));
    }
    s.bar.verify().unwrap();
}

#[test]
fn status_clock_and_tip_draw_in_single_and_classic_rows() {
    let mut status = Status::new(false);
    assert!(status.render(1, 80).contains("00:00"));
    status.tab();
    assert!(status.render(2, 200).contains("open new pane"));
    assert_eq!(status.named("SetTimeout"), vec![json!({"SetTimeout":60.0})]);
    let mut classic = Status::new(true);
    classic.tab();
    assert!(classic.render(2, 200).contains("open new pane"));
    for rows in [0, 1, 2] {
        for cols in [0, 1, 20, 80, 200] {
            classic.render(rows, cols);
        }
    }
}

#[test]
fn status_deduplicates_alt_pointer_and_late_timer_events() {
    let mut status = Status::new(false);
    status.render(1, 80);
    status.timer(3.);
    for _ in 0..20 {
        status.event(json!({"ModifiersHeld":{"modifiers":["Alt"],"is_live":false}}));
        status.event(json!({"Mouse":{"Hover":[0,0]}}));
        status.event(json!({"Mouse":{"Hover":[0,65535]}}));
    }
    assert_eq!(
        status.named("SetTimeout"),
        vec![json!({"SetTimeout":60.0}), json!({"SetTimeout":3.0})]
    );
    assert!(status.advance(3000));
    assert_eq!(status.named("SetTimeout").len(), 2);
    status.timer(60.);
    status.advance(60000);
    assert_eq!(status.named("SetTimeout").len(), 3);
    assert!(status.render(1, 80).contains("00:01"));
    status.timer(60.);
    status.advance(120000);
    assert_eq!(status.named("SetTimeout").len(), 4);
    assert!(status.render(1, 80).contains("00:02"));
}

#[test]
fn revealing_shortcuts_with_no_matching_bindings_leaves_the_clock_visible() {
    let mut status = Status::new(false);
    let mode = ModeInfo {
        keybinds: vec![],
        ..Default::default()
    };
    status.mode(json!(mode));
    status.timer(30.);
    assert!(status.render(1, 80).contains("00:00"));
    status.event(json!({"ModifiersHeld":{"modifiers":["Alt"],"is_live":true}}));
    assert!(status.render(1, 80).contains("00:00"));
}

#[test]
fn status_clipboard_and_live_alt_release_restore_clock_and_mouse_actions() {
    let mut status = Status::new(false);
    let mut mode = serde_json::to_value(ModeInfo::default()).unwrap();
    mode["keybinds"] = json!([["Normal",[
        [{"bare_key":{"Char":"n"},"key_modifiers":["Alt"]},[{"NewPane":{"direction":null,"pane_name":null,"start_suppressed":false}}]],
        [{"bare_key":{"Char":"p"},"key_modifiers":["Ctrl"]},[{"SwitchToMode":{"input_mode":"Pane"}}]],
        [{"bare_key":{"Char":"f"},"key_modifiers":["Alt"]},["ToggleFloatingPanes"]]
    ]]]);
    status.mode(mode);
    status.timer(30.);
    status.event(json!({"ModifiersHeld":{"modifiers":["Alt"],"is_live":true}}));
    // Sweep the boundaries between the full and short labels, including
    // when the mode indicator leaves only one or two cells for shortcuts.
    for cols in 1..=100 {
        status.render(1, cols);
        let frame = &status.bar.plugin().views[&(1, None)].frame;
        for target in [&frame.new_pane, &frame.floating].into_iter().flatten() {
            assert!(
                !target.is_empty() && target.end <= cols,
                "{target:?} in {cols}"
            );
        }
    }
    assert!(status.render(1, 200).contains("New Pane"));

    let frame = &status.bar.plugin().views[&(1, None)].frame;
    let col = frame.new_pane.as_ref().unwrap().start;
    let float = frame.floating.as_ref().unwrap().start;
    for _ in 0..2 {
        status.command(PluginCommand::NewPane);
        status.event(json!({"Mouse":{"LeftClick":[0,col]}}));
        status.command(PluginCommand::ToggleFloatingPanes { tab_id: None });
        status.event(json!({"Mouse":{"LeftClick":[0,float]}}));
    }
    status.event(json!({"Mouse":{"LeftClick":[1,col]}}));
    status.render(0, 0);
    status.event(json!({"Mouse":{"LeftClick":[0,col]}}));
    status.bar.verify().unwrap();
    status.event(json!({"Mouse":{"Hover":[0,65535]}}));
    status.event(json!({"ModifiersHeld":{"modifiers":[],"is_live":true}}));
    assert!(status.render(1, 200).contains("00:00"));
    status.event(json!({"CopyToClipboard":"System"}));
    assert!(status
        .render(1, 200)
        .contains("Text copied to system clipboard"));
    status.event(json!("SystemClipboardFailure"));
    assert!(status
        .render(1, 200)
        .contains("Text copied to system clipboard"));
    status.event(json!("InputReceived"));
    assert!(status.render(1, 200).contains("00:00"));
    status.event(json!("SystemClipboardFailure"));
    assert!(status
        .render(1, 200)
        .contains("Error using the system clipboard"));
}

#[test]
fn classic_and_multi_row_tab_hints_preserve_group_navigation() {
    use yinz_types::{data::InputMode, input::actions::Action, keys::KeyWithModifier};

    let mut mode = ModeInfo {
        mode: InputMode::Tab,
        keybinds: vec![(
            InputMode::Tab,
            vec![
                (
                    "Ctrl Shift j".parse::<KeyWithModifier>().unwrap(),
                    vec![Action::GoToPreviousTabGroup],
                ),
                (
                    "Ctrl Shift k".parse::<KeyWithModifier>().unwrap(),
                    vec![Action::GoToNextTabGroup],
                ),
            ],
        )],
        ..Default::default()
    };
    for (classic, rows, visible) in [
        (true, 1, true),
        (true, 2, true),
        (false, 2, true),
        (false, 1, false),
    ] {
        let mut status = Status::new(classic);
        status.tab();
        status.mode(json!(mode));
        let frame = status.render(rows, 300);
        assert_eq!(frame.contains("Switch group"), visible, "{frame}");
        if visible {
            assert!(frame.contains("Ctrl-Shift + <j|k> Switch group"), "{frame}");
        }
        let bindings = std::mem::take(&mut mode.keybinds[0].1);
        status.mode(json!(mode));
        let frame = status.render(rows, 300);
        assert!(
            !frame.contains("Switch group") && !frame.contains("Groups"),
            "{frame}"
        );
        mode.keybinds[0].1 = bindings;
    }
}

#[test]
fn status_mode_hints_prefer_tab_arrows_and_open_agents() {
    let mut status = Status::new(true);
    status.tab();
    let mut mode = serde_json::to_value(ModeInfo::default()).unwrap();
    let done =
        json!([{"bare_key":"Enter","key_modifiers":[]},[{"SwitchToMode":{"input_mode":"Normal"}}]]);
    mode["mode"] = json!("Tab");
    let mut bindings = vec![];
    for (bare, action) in [
        (json!("Left"), "GoToPreviousTab"),
        (json!("Up"), "GoToPreviousTab"),
        (json!({"Char":"h"}), "GoToPreviousTab"),
        (json!("Right"), "GoToNextTab"),
        (json!("Down"), "GoToNextTab"),
        (json!({"Char":"l"}), "GoToNextTab"),
    ] {
        bindings.push(json!([{"bare_key":bare,"key_modifiers":[]},[action,{"SwitchToMode":{"input_mode":"Normal"}}]]));
    }
    bindings.push(done.clone());
    mode["keybinds"] = json!([["Tab", bindings]]);
    status.mode(mode.clone());
    let frame = status.render(2, 200);
    assert!(frame.contains("<←→> Change focus"), "{frame}");
    mode["mode"] = json!("Agent");
    mode["keybinds"] = json!([["Agent", [
        [{"bare_key":{"Char":"a"},"key_modifiers":[]}, [
            {"SwitchToMode":{"input_mode":"Normal"}}, "OpenAgents"
        ]], done
    ]]]);
    status.mode(mode);
    let frame = status.render(2, 200);
    assert!(frame.contains("<a> Agents"), "{frame}");
    assert!(!frame.contains("Move panel"), "{frame}");
}

#[test]
fn session_mode_hints_name_the_palette_after_returning_to_the_base_mode() {
    let mut status = Status::new(true);
    status.tab();
    for base in ["Normal", "Locked"] {
        let mut mode = serde_json::to_value(ModeInfo::default()).unwrap();
        mode["mode"] = json!("Session");
        mode["base_mode"] = json!(base);
        mode["keybinds"] = json!([["Session", [
            [{"bare_key":{"Char":"w"},"key_modifiers":[]},[
                {"SwitchToMode":{"input_mode":base}}, "ToggleCommandPalette"
            ]]
        ]]]);
        status.mode(mode);
        let frame = status.render(2, 200);
        assert!(frame.contains("<w> Command palette"), "{frame}");
        assert!(!frame.contains("Manager"), "{frame}");
    }
}

#[test]
fn status_counts_agents_without_animation_timers() {
    let mut status = Status::new(false);
    status.render(1, 200);
    assert!(status.counts(2, 1, 1));
    assert!(!status.counts(2, 1, 1));
    assert_eq!(status.visible(), json!({"busy":2,"waiting":1,"idle":1}));
    assert_eq!(status.named("SetTimeout"), vec![json!({"SetTimeout":60.0})]);
    let narrow = status.render(1, 12);
    assert!(narrow.contains("1w 2b 1i"), "{narrow:?}");
    assert!(!narrow.contains("00:00"));
    let frame = status.render(1, 200);
    assert!(frame.contains("1w"));
    assert!(frame.contains("2b"));
    assert!(frame.contains("1i"));
    for now in [125, 500, 999] {
        status.set_time(now);
        assert_eq!(status.render(1, 200), frame);
    }
    assert_eq!(status.named("SetTimeout"), vec![json!({"SetTimeout":60.0})]);
    status.timer(59.);
    assert!(!status.advance(1000));
    status.timer(60.);
    assert!(status.advance(60000));
    assert!(status.render(1, 200).contains("00:01"));
    for mode_name in [
        "Normal",
        "Locked",
        "Pane",
        "Tab",
        "Resize",
        "Move",
        "Scroll",
        "Select",
        "EnterSearch",
        "Search",
        "Session",
        "Notifications",
        "Agent",
        "Tmux",
        "RenamePane",
        "RenameTab",
        "Prompt",
    ] {
        let mut mode = serde_json::to_value(ModeInfo::default()).unwrap();
        mode["mode"] = json!(mode_name);
        status.mode(mode);
        for rows in [1, 2] {
            for cols in [0, 1, 20, 80, 200] {
                status.render(rows, cols);
            }
        }
    }
}

#[test]
fn status_agent_transitions_are_static_across_fonts_widths_and_layouts() {
    for (classic, rows) in [(false, 1), (true, 1), (false, 2), (true, 2)] {
        for simple in [false, true] {
            let mut status = Status::new(classic);
            status.tab();
            let mut mode = ModeInfo::default();
            mode.capabilities.arrow_fonts = simple;
            status.mode(json!(mode));
            for (state, glyph) in [
                ("Busy", "●1"),
                ("Waiting", "◆1"),
                ("Idle", "·1"),
                ("Exited", ""),
            ] {
                let counts = (
                    u64::from(state == "Busy"),
                    u64::from(state == "Waiting"),
                    u64::from(state == "Idle"),
                );
                assert!(status.counts(counts.0, counts.1, counts.2));
                assert!(!status.counts(counts.0, counts.1, counts.2));
                if !classic && rows == 1 {
                    let expected = if simple {
                        match state {
                            "Busy" => "1b",
                            "Waiting" => "1w",
                            "Idle" => "1i",
                            _ => "",
                        }
                    } else {
                        glyph
                    };
                    assert!(status.render(rows, 200).contains(expected));
                }
                for cols in [0, 1, 20, 80, 200] {
                    status.set_time(0);
                    let frame = status.frame(A, rows, cols);
                    for now in [125, 499, 500, 999] {
                        status.set_time(now);
                        assert_eq!(status.frame(A, rows, cols), frame);
                    }
                }
                assert_eq!(status.named("SetTimeout"), vec![json!({"SetTimeout":60.0})]);
            }
            assert_eq!(status.visible(), json!({"busy":0,"waiting":0,"idle":0}));
        }
    }
}

#[test]
fn status_counts_reject_invalid_messages_and_clear_on_service_changes() {
    let mut status = Status::new(false);
    assert_eq!(status.named("MessageToPlugin").len(), 1);
    assert!(status.counts(2, 1, 3));
    let valid = json!({"total":1,"busy":1,"waiting":0,"idle":0,"held":0,"exited":0,"unknown":0});
    assert!(!status.count_message(99, 2, valid.clone()));
    assert!(!status.count_message(42, 1, valid.clone()));
    for args in [
        json!({}),
        json!({"seq":"no"}),
        json!({"seq":"-1"}),
        json!({"seq":"1.5"}),
    ] {
        assert!(!status.pipe(json!({"source":{"Plugin":42},"name":"agent_counts","payload":valid.to_string(),"args":args,"is_private":true})));
    }
    assert!(!status.pipe(json!({"source":{"Plugin":42},"name":"agent_counts","payload":"{","args":{"seq":"2"},"is_private":true})));
    assert!(!status.pipe(json!({"source":{"Plugin":99},"name":"agent_hello","payload":null,"args":{},"is_private":false})));
    for invalid in [json!({}), json!([]), json!(null), json!("bad")] {
        assert!(!status.count_message(42, 2, invalid));
    }
    for field in [
        "total", "busy", "waiting", "idle", "held", "exited", "unknown",
    ] {
        for value in [json!(-1), json!(1.5), json!("1"), json!(null)] {
            let mut invalid = valid.clone();
            invalid[field] = value;
            assert!(!status.count_message(42, 2, invalid));
        }
    }
    assert_eq!(status.visible(), json!({"busy":2,"waiting":1,"idle":3}));
    assert!(status.count_message(42, 2, valid));
    assert!(!status.event(json!({"PaneUpdate":{"panes":{}}})));
    status.subscribe(42);
    assert!(status.pipe(json!({"source":{"Plugin":42},"name":"agent_hello","payload":null,"args":{},"is_private":false})));
    assert_eq!(status.named("MessageToPlugin").len(), 2);
    assert_eq!(status.visible(), json!({"busy":0,"waiting":0,"idle":0}));
    assert!(status.counts(1, 0, 0));

    assert!(
        status
            .bar
            .update(A, Event::SessionUpdate(vec![], vec![]))
            .unwrap()
            .render_requested
    );
    assert!(!status.counts(2, 0, 0));
    status.subscribe(43);
    assert!(
        !status
            .bar
            .update(A, Event::SessionUpdate(vec![session(43)], vec![]))
            .unwrap()
            .render_requested
    );
    assert_eq!(status.named("MessageToPlugin").len(), 3);
    assert!(status.count_message(
        43,
        1,
        json!({"total":1,"busy":1,"waiting":0,"idle":0,"held":0,"exited":0,"unknown":0})
    ));
}

#[test]
fn weekly_usage_renders_between_counts_and_clock_and_clears() {
    let mut status = Status::new(false);
    status.tab();
    let panes = |focused: &[u32]| {
        let entries = [1, 2, 3].map(|id| yinz_types::data::PaneInfo {
            process: yinz_types::data::PaneInfoProcess {
                agent: Some(
                    serde_json::from_value(json!({"kind":"demo-agent","state":"Busy"})).unwrap(),
                ),
                session_usage: Some(
                    serde_json::from_value(json!({"total_tokens":id * 100})).unwrap(),
                ),
                ..Default::default()
            },
            id: yinz_types::pane_id::PaneId::from_legacy(id, false),
            focus: yinz_types::data::PaneInfoFocus {
                is_focused: focused.contains(&id),
                ..Default::default()
            },
            ..Default::default()
        });
        json!({"PaneUpdate":{"panes":{"0":entries}}})
    };
    let payload = json!({"total":1,"busy":1,"waiting":0,"idle":0,"held":0,"exited":0,"unknown":0,"weekly_remaining_by_pane":{"1":72,"2":41},"weekly_stale_by_pane":{"2":true}});
    let peer = Actor {
        id: 2,
        generation: None,
    };
    status.zone(0, Some(0));
    status.timer(60.);
    status
        .bar
        .update(
            peer.clone(),
            Event::TabUpdate(vec![TabInfo {
                active: true,
                ..Default::default()
            }]),
        )
        .unwrap();
    let shared: Event = serde_json::from_value(panes(&[1, 2])).unwrap();
    let focus = |status: &mut Status, actor, id| {
        status
            .bar
            .expect(
                PluginCommand::GetFocusedPaneInfo,
                TypedReply::FocusedPaneInfo(yinz_plugin_sdk::protocol::FocusedPaneInfo {
                    tab_id: 0,
                    pane_id: yinz_types::pane_id::PaneId::from_legacy(id, false),
                }),
            )
            .unwrap();
        status
            .bar
            .update(actor, shared.clone())
            .unwrap()
            .render_requested
    };
    focus(&mut status, A, 1);
    focus(&mut status, peer.clone(), 2);
    assert!(status.count_message(42, 1, payload.clone()));
    assert!(sanitize(&status.frame(peer.clone(), 1, 200)).contains("◔ 41% stale 200 tok"));
    assert!(status.render(1, 200).contains("◔ 72% 100 tok"));
    assert!(focus(&mut status, peer.clone(), 1));
    assert!(focus(&mut status, A, 2));
    assert!(sanitize(&status.frame(peer, 1, 200)).contains("◔ 72% 100 tok"));
    assert!(status.render(1, 200).contains("◔ 41% stale 200 tok"));
    status
        .bar
        .expect_refused(PluginCommand::GetFocusedPaneInfo, "timeout")
        .unwrap();
    assert!(
        status
            .bar
            .update(A, shared.clone())
            .unwrap()
            .render_requested
    );
    assert!(!status.render(1, 200).contains("◔"));
    assert!(!status.render(1, 200).contains(" tok"));
    assert!(focus(&mut status, A, 1));
    status.bar.verify().unwrap();
    let mut inactive = payload.clone();
    inactive["weekly_remaining_by_pane"]["3"] = json!(0);
    assert!(!status.count_message(42, 2, inactive));
    let frame = status.render(1, 200);
    let usage = frame.find("◔ 72%").unwrap();
    assert!(frame.find("●1").or_else(|| frame.find("1b")).unwrap() < usage);
    assert!(usage < frame.find("00:00").unwrap());
    for cols in 0..100 {
        status.render(1, cols);
    }
    // Focus switches use the cached quotas immediately, without another service message.
    assert!(status.event(panes(&[2])));
    assert!(status.render(1, 200).contains("◔ 41%"));
    assert!(status.event(panes(&[3])));
    assert!(status.render(1, 200).contains("◔ 0%"));
    assert!(status.event(panes(&[1])));
    assert!(status.render(1, 200).contains("◔ 72%"));
    status.event(json!({"TabUpdate":[TabInfo {active:false,..Default::default()}]}));
    assert!(!status.render(1, 200).contains("◔"));
    status.tab();
    assert!(status.render(1, 200).contains("◔ 72%"));
    assert!(!status.count_message(99, 3, payload));
    assert!(status.count_message(
        42,
        3,
        json!({"total":1,"busy":1,"waiting":0,"idle":0,"held":0,"exited":0,"unknown":0})
    ));
    assert!(!status.render(1, 200).contains("◔"));
}

#[test]
fn weekly_usage_shows_unknown_and_stale_then_recovers_without_changing_percentage() {
    let mut status = Status::new(false);
    status.tab();
    status.event(json!({"PaneUpdate":{"panes":{"0":[
            yinz_types::data::PaneInfo {
    id: yinz_types::pane_id::PaneId::from_legacy(1, false),
    focus: yinz_types::data::PaneInfoFocus {
    is_focused: true,
    ..Default::default()
    },
    ..Default::default()
    }
        ]}}}));
    let mut payload = json!({"total":1,"busy":1,"waiting":0,"idle":0,"held":0,"exited":0,"unknown":0,
        "weekly_remaining_by_pane":{"1":null},"weekly_stale_by_pane":{"1":true}});
    assert!(status.count_message(42, 1, payload.clone()));
    let frame = status.render(1, 200);
    assert!(frame.contains("◔ ?"), "{frame}");
    assert!(!frame.contains("0%"));
    payload["weekly_remaining_by_pane"]["1"] = json!(72);
    assert!(status.count_message(42, 2, payload.clone()));
    assert!(status.render(1, 200).contains("◔ 72% stale"));
    for cols in 0..100 {
        status.render(1, cols);
    }
    payload["weekly_stale_by_pane"]["1"] = json!(false);
    assert!(status.count_message(42, 3, payload));
    let frame = status.render(1, 200);
    assert!(frame.contains("◔ 72%"));
    assert!(!frame.contains("stale"));
    // A service replacement must remove both the old value and its freshness marker.
    status
        .bar
        .update(A, Event::SessionUpdate(vec![], vec![]))
        .unwrap();
    assert!(!status.render(1, 200).contains("◔"));
}
fn rendered_text(output: &str) -> String {
    output
        .split("\u{1b}Py")
        .skip(1)
        .flat_map(|component| {
            component
                .split("\u{1b}\\")
                .next()
                .unwrap()
                .split(';')
                .skip(1)
                .filter(|field| !field.contains('/'))
                .map(|body| {
                    let text = body
                        .rsplit('$')
                        .next()
                        .unwrap()
                        .trim_start_matches(['x', 'z', 'd', '|']);
                    String::from_utf8(
                        text.split(',')
                            .filter(|byte| !byte.is_empty())
                            .map(|byte| byte.parse::<u8>().unwrap())
                            .collect(),
                    )
                    .unwrap()
                })
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn discovery_failure_and_unload_leave_no_live_timers() {
    let mut s = Status::start(false, false);
    assert!(s.render(1, 200).contains("00:00"));
    assert!(!s.counts(1, 0, 0));
    s.subscribe(42);
    s.bar
        .update(A, Event::SessionUpdate(vec![session(42)], vec![]))
        .unwrap();
    assert!(s.counts(1, 0, 0));
    s.bar
        .call(Some(A), v1::Operation::Unload)
        .unwrap()
        .value
        .unwrap();
    assert!(s.bar.plugin().views.is_empty());
    assert!(s.bar.plugin().shared.stream.service.is_none());
    let before = s.bar.commands().len();
    let late = s
        .bar
        .update(A, Event::Timer(FractionalSeconds::new(60.)))
        .unwrap();
    assert_eq!(late.value, Ok(v1::Value::Unit));
    assert!(!late.render_requested);
    assert!(s.bar.plugin().views.is_empty());
    assert_eq!(s.bar.commands().len(), before);
    s.bar.verify_script().unwrap();
}

#[test]
fn forward_step_arms_an_earlier_minute_before_an_outstanding_timer() {
    let mut s = Status::new(false);
    s.timer(3.);
    assert!(s.event(json!({"ModifiersHeld":{"modifiers":["Alt"],"is_live":false}})));
    for (mono, delay, time) in [
        (3000, Some(27.), "00:02"),
        (30000, None, "00:03"),
        (60000, Some(30.), "00:03"),
        (90000, Some(60.), "00:04"),
    ] {
        s.now.set((150000 + mono as i64, mono));
        if let Some(delay) = delay {
            s.timer(delay)
        }
        s.event(json!({"Timer":0}));
        assert!(s.render(1, 200).contains(time));
    }
    s.bar.verify().unwrap();
}

#[test]
fn hover_extends_live_alt_without_duplicate_redraws() {
    let mut s = Status::new(false);
    let normal = s.render(1, 200);
    let alt = json!({"ModifiersHeld":{"modifiers":["Alt"],"is_live":true}});
    let hover = json!({"Mouse":{"Hover":[0,0]}});
    s.timer(30.);
    assert!(s.event(alt.clone()));
    assert!(!s.event(alt));
    s.set_time(1000);
    assert!(!s.event(hover.clone()));
    s.set_time(2000);
    assert!(!s.event(hover));
    s.timer(2.);
    assert!(!s.advance(30000));
    assert!(s.advance(32000));
    assert_eq!(s.render(1, 200), normal);
    s.bar.verify().unwrap();
}

fn segment(text: &str, handle: Option<&str>) -> StatusSegmentView {
    StatusSegmentView {
        text: text.into(),
        style: yinz_plugin_sdk::StatusStyle::Emphasis,
        handle: handle.map(str::to_owned),
    }
}

impl Status {
    fn segments(&mut self, actor: Actor, rows: Vec<StatusSegmentView>) -> bool {
        self.bar
            .update(actor, Event::StatusSegments(rows))
            .unwrap()
            .render_requested
    }

    fn provider(&mut self, visible: bool) {
        self.provider_page(0, visible);
    }

    fn provider_page(&mut self, page: usize, visible: bool) {
        self.command(PluginCommand::CommandPalette(if visible {
            palette::Command::Register {
                id: format!("status-bar-{page}"),
                title: "Status bar".into(),
                registration: format!("status-bar-{page}"),
                static_actions: true,
            }
        } else {
            palette::Command::Unregister {
                registration: format!("status-bar-{page}"),
            }
        }));
    }
}

#[test]
fn renews_actions_without_redrawing_and_ignores_withdrawn_or_clipped_buttons() {
    for (classic, rows) in [(false, 1), (true, 1), (true, 2)] {
        let mut s = Status::new(classic);
        s.tab();
        let baseline = s.frame(A, rows, 100);
        assert!(!s.segments(A, vec![]));
        let build = |handle| segment("建造", Some(handle));
        assert!(s.segments(A, vec![build("old")]));
        s.provider(true);
        let original = s.frame(A, rows, 100);
        assert!(original.contains("建造"));
        let range = s.bar.plugin().views[&(1, None)].frame.segment_actions[0]
            .0
            .clone();
        assert_eq!(range.len(), 4);
        let wide = segment(&"界".repeat(100), Some("hidden"));
        assert!(!s.segments(A, vec![wide, build("new")]));
        assert!(!s.event(json!({"Mouse":{"Hover":[0,range.start]}})));
        s.command(PluginCommand::ActivateStatusSegment("new".into()));
        assert!(!s.event(json!({"Mouse":{"LeftClick":[0,range.end-1]}})));
        assert_eq!(s.frame(A, rows, 100), original);
        s.provider(false);
        s.frame(A, rows, 2);
        assert!(!s.segments(A, vec![build("last")]));
        assert!(s.bar.plugin().views[&(1, None)]
            .frame
            .segment_actions
            .is_empty());
        s.provider(true);
        assert_eq!(s.frame(A, rows, 100), original);
        assert!(s.segments(A, vec![]));
        // Click before the host has repainted the batch.
        s.timer(30.);
        s.event(json!({"Mouse":{"LeftClick":[0,range.start]}}));
        s.provider(false);
        assert_eq!(s.frame(A, rows, 100), baseline);
        s.bar.verify().unwrap();
    }
}

#[test]
fn timed_hints_mode_and_clipboard_recompute_the_available_cells() {
    let mut s = Status::new(false);
    let mut mode = ModeInfo {
        keybinds: vec![(
            InputMode::Normal,
            vec![
                (
                    "Alt n".parse().unwrap(),
                    vec![crate::bar_hints::new_pane(None)],
                ),
                ("Alt f".parse().unwrap(), vec![Action::ToggleFloatingPanes]),
            ],
        )],
        ..Default::default()
    };
    s.mode(json!(mode));
    let baseline = s.render(1, 46);
    assert!(s.segments(A, vec![segment("Build 123456789", None)]));
    let ordinary = s.render(1, 46);
    assert!(
        ordinary.contains("Build 123456789") && ordinary.contains("00:00"),
        "{ordinary}"
    );
    s.timer(3.);
    assert!(s.event(json!({"ModifiersHeld":{"modifiers":["Alt"],"is_live":false}})));
    let hints = s.render(1, 46);
    assert!(
        hints.contains("Floating") && !hints.contains("Build"),
        "{hints}"
    );
    assert!(!s.segments(A, vec![segment("Build 987654321", None)]));
    assert!(s.advance(3000));
    assert!(s.render(1, 46).contains("Build 987654321"));
    mode.mode = InputMode::Pane;
    s.mode(json!(mode));
    let pane = s.render(1, 46);
    assert!(pane.contains("Build") && !pane.contains("00:00"));
    s.event(json!({"CopyToClipboard":"System"}));
    assert!(s.render(1, 46).contains("Text copied"));
    assert!(!s.segments(A, vec![]));
    s.event(json!("InputReceived"));
    mode.mode = InputMode::Normal;
    s.mode(json!(mode));
    assert_eq!(s.render(1, 46), baseline);
    s.bar.verify().unwrap();
}

#[test]
fn each_viewer_uses_its_own_handle_and_retirement_forgets_it() {
    let mut s = Status::new(false);
    let peer = Actor {
        id: 2,
        generation: Some("00000000-0000-0000-0000-000000000002".into()),
    };
    s.frame(A, 1, 100);
    s.zone(0, Some(0));
    s.timer(60.);
    s.frame(peer.clone(), 1, 100);
    s.provider(true);
    for (actor, handle) in [(A, "one"), (peer.clone(), "two")] {
        assert!(s.segments(actor.clone(), vec![segment("Build", Some(handle))]));
        s.frame(actor, 1, 100);
    }
    let col = s.bar.plugin().views[&(1, None)].frame.segment_actions[0]
        .0
        .start;
    let click = Event::Mouse(Mouse::LeftClick(0, col));
    for (actor, handle) in [(peer.clone(), "two"), (A, "one")] {
        s.command(PluginCommand::ActivateStatusSegment(handle.into()));
        s.bar.update(actor.clone(), click.clone()).unwrap();
        assert_eq!(
            s.bar.commands().last().unwrap().call.actor,
            Some(Some(actor))
        );
    }
    s.bar
        .call(
            None,
            v1::Operation::RetireClient(v1::Retire {
                client: peer.clone(),
            }),
        )
        .unwrap();
    s.bar.update(peer, click.clone()).unwrap();
    assert_eq!(s.bar.plugin().views.len(), 1);
    s.bar
        .call(Some(A), v1::Operation::Unload)
        .unwrap()
        .value
        .unwrap();
    s.bar.update(A, click).unwrap();
    assert!(s.bar.plugin().views.is_empty());
    s.bar.verify().unwrap();
}

fn bar_in_active_tab() -> Status {
    let mut s = Status::new(false);
    s.tab();
    s.event(
        json!({"PaneUpdate":{"panes":{"0":[yinz_types::data::PaneInfo {
            id: PaneId::Plugin(PluginId::new(parent().plugin.id)),
            ..Default::default()
        }]}}}),
    );
    s.frame(A, 1, 80);
    s
}

#[test]
fn palette_rechecks_the_tab_and_current_visible_handle() {
    let mut s = bar_in_active_tab();
    assert!(s.segments(A, vec![segment("Build", Some("old"))]));
    s.provider(true);
    s.frame(A, 1, 80);
    assert!(!s.segments(A, vec![segment("Build", Some("new"))]));
    let scope = palette::Scope {
        registration: "status-bar-0".into(),
        opening: 1,
        view: 1,
        revision: 1,
    };
    let tab = TabInfo::default().tab_id.get() as u64;
    for (tab_id, handle, valid) in [
        (tab, "old", false),
        (tab + 1, "new", false),
        (tab, "new", true),
        (tab, "new", false),
    ] {
        let context = palette::Context {
            client_id: A.id,
            pane_id: PaneId::from_legacy(1, false),
            tab_id,
            current_project: None,
            timezone: None,
            viewport: None,
        };
        let result = if valid {
            s.command(PluginCommand::ActivateStatusSegment(handle.into()));
            Ok(Reply::Close)
        } else {
            Err("This status action is no longer available".into())
        };
        s.command(PluginCommand::CommandPalette(palette::Command::Reply {
            scope: scope.clone(),
            result,
        }));
        s.bar
            .execute(A, scope.clone(), context, handle.into(), None)
            .unwrap();
        if valid {
            s.provider(false);
            s.frame(A, 1, 2);
        }
    }
    s.bar.verify().unwrap();
}

#[test]
fn wide_bar_keeps_actions_beyond_one_palette_reply() {
    let mut s = bar_in_active_tab();
    assert!(s.segments(
        A,
        (0..100)
            .map(|n| segment("x", Some(&n.to_string())))
            .chain([segment("**Build**", Some("100"))])
            .collect()
    ));
    s.provider(true);
    s.provider_page(1, true);
    s.frame(A, 1, 300);
    let buttons = &s.bar.plugin().views[&(1, None)].frame.segment_actions;
    assert_eq!(buttons.len(), 101);
    let scope = palette::Scope {
        registration: "status-bar-1".into(),
        opening: 1,
        view: 1,
        revision: 1,
    };
    let context = palette::Context {
        client_id: A.id,
        pane_id: PaneId::from_legacy(1, false),
        tab_id: TabInfo::default().tab_id.get() as u64,
        current_project: None,
        timezone: None,
        viewport: None,
    };
    let action = palette::Action {
        id: buttons[100].0.start.to_string(),
        label: r"Status bar: \*\*Build\*\*".into(),
        handle: "100".into(),
        description: String::new(),
        aliases: vec![],
        cells: None,
        status: false,
        resolves: None,
    };
    s.command(PluginCommand::CommandPalette(palette::Command::Reply {
        scope: scope.clone(),
        result: Ok(Reply::Actions {
            actions: vec![action],
        }),
    }));
    s.bar.discover(A, scope, context, "", None).unwrap();
    s.provider_page(1, false);
    s.frame(A, 1, 80);
    s.bar.verify().unwrap();
}

#[test]
fn session_usage_refreshes_without_quota_and_clears_on_replacement() {
    let mut status = Status::new(false);
    status.tab();
    let mut pane = yinz_types::data::PaneInfo {
        id: PaneId::from_legacy(7, false),
        ..Default::default()
    };
    pane.focus.is_focused = true;
    for (session, usage, expected) in [
        (
            "one",
            json!({"total_tokens":10,"cost":{"micros":50,"currency":"USD","estimated":false}}),
            "10 tok <0.01 USD",
        ),
        ("one", json!({"total_tokens":20}), "20 tok"),
        ("two", Value::Null, ""),
        ("two", json!({"total_tokens":30}), "30 tok"),
    ] {
        pane.process.agent = Some(serde_json::from_value(json!({"kind":"demo-agent","state":yinz_types::agent::AgentState::Busy,"session_id":session})).unwrap());
        pane.process.session_usage = serde_json::from_value(usage).unwrap();
        let update = json!({"PaneUpdate":{"panes":{"0":[pane]}}});
        assert!(status.event(update.clone()));
        let frame = status.render(1, 200);
        assert_eq!(frame.contains(" tok"), !expected.is_empty());
        assert!(frame.contains(expected), "{frame}");
        assert_eq!(frame.contains("USD"), expected.contains("USD"));
        assert!(!status.event(update));
    }
    status.event(json!({"TabUpdate":[TabInfo {active:true,position:yinz_types::internal_ids::TabPosition::new(1),..Default::default()}]}));
    assert!(!status.render(1, 200).contains(" tok"));
    status.tab();
    assert!(status.render(1, 200).contains("30 tok"));

    // Even a retained snapshot must disappear on exit or return to a shell.
    pane.process.exited = true;
    assert!(status.event(json!({"PaneUpdate":{"panes":{"0":[pane]}}})));
    assert!(!status.render(1, 200).contains(" tok"));
    pane.process.exited = false;
    pane.process.process_serial = Some(2);
    pane.process.session_usage = serde_json::from_value(json!({"total_tokens":40})).unwrap();
    assert!(status.event(json!({"PaneUpdate":{"panes":{"0":[pane]}}})));
    assert!(status.render(1, 200).contains("40 tok"));
    pane.process.agent = None;
    assert!(status.event(json!({"PaneUpdate":{"panes":{"0":[pane]}}})));
    assert!(!status.render(1, 200).contains(" tok"));
    status.bar.verify().unwrap();
}
