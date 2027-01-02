//! `SetInputLayer`: keys go through the real router, whose screen and server ends answer here.
use super::*;
use crate::capturing_os::CapturingOs;
use crate::panes::PaneId;
use crate::plugins::PluginInstruction;
use crate::route::route_thread_main;
use crate::screen::{ScreenInstruction, FOCUSED_DIALOG_WANTS_KEY};
use crate::session_shutdown_tests::empty_session;
use crate::thread_bus::ThreadSenders;
use crate::{
    change_client_mode, change_key_passthrough, remove_client_and_flush_forwards, ServerInstruction,
};
use interprocess::local_socket::{prelude::*, GenericFilePath, ListenerOptions};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use yinz_config::config::Config;
use yinz_ipc::ipc::{ClientToServerMsg, IpcReceiverWithContext, IpcSenderWithContext};
use yinz_runtime::channels::{self, SenderWithContext};
use yinz_types::data::LayerBinding;
use yinz_types::internal_ids::TerminalId;

const OLD: u64 = 11;
const NEW: u64 = 12;
const TIMEOUT: Duration = Duration::from_secs(30);

fn key(text: &str) -> KeyWithModifier {
    KeyWithModifier::from_str(text).unwrap()
}

/// An action that names whoever ran it.
fn ran(name: &str) -> Vec<Action> {
    vec![Action::WriteChars { chars: name.into() }]
}

fn write(text: &str, raw_bytes: &[u8]) -> Vec<Action> {
    vec![Action::Write {
        key_with_modifier: Some(key(text)),
        bytes: raw_bytes.to_vec(),
        is_kitty_keyboard_protocol: false,
    }]
}

fn layer(bindings: &[(&str, Vec<Action>)], swallow_unmatched: bool) -> InputLayer {
    InputLayer {
        bindings: bindings
            .iter()
            .map(|(text, actions)| LayerBinding {
                keys: vec![key(text)],
                actions: actions.clone(),
            })
            .collect(),
        swallow_unmatched,
    }
}

/// Like `layer`, for bindings of several keys.
fn sequences(bindings: &[(&[&str], Vec<Action>)], swallow_unmatched: bool) -> InputLayer {
    InputLayer {
        bindings: bindings
            .iter()
            .map(|(keys, actions)| LayerBinding {
                keys: keys.iter().map(|text| key(text)).collect(),
                actions: actions.clone(),
            })
            .collect(),
        swallow_unmatched,
    }
}

fn config(kdl: &str) -> Config {
    Config::from_kdl(kdl, None).unwrap()
}

/// A session with two attached clients.
struct Fixture {
    data: Arc<RwLock<Option<SessionMetaData>>>,
    state: Arc<RwLock<SessionState>>,
    first: ClientId,
    second: ClientId,
    /// The keys an intercepting plugin got from the overlay check, while there is such a plugin.
    intercepted: Mutex<Option<Vec<KeyWithModifier>>>,
    /// Whether a dialog's pane has the client's focus.
    dialog_focused: AtomicBool,
    /// How often the router told agents to forget an Esc.
    escape_resets: AtomicUsize,
    /// Runs once, while the router waits for the next overlay check.
    during_overlay_check: Mutex<Option<DuringOverlayCheck>>,
}

type DuringOverlayCheck = Box<dyn FnOnce(&Fixture) + Send>;

impl Fixture {
    fn new(config: Config) -> Self {
        let mut session = empty_session();
        session.senders = ThreadSenders {
            context: Some(crate::test_context()),
            ..Default::default()
        }
        .or_sink();
        let mut state = SessionState {
            attachments: session.senders.session.clone(),
            ..SessionState::new()
        };
        let mut attach = || {
            let client = state.new_client().unwrap();
            state.attach_interactive(client, true);
            session
                .session_configuration
                .set_client_runtime_configuration(client, config.clone());
            let mode = session
                .session_configuration
                .get_client_default_input_mode(&client);
            session.current_input_modes.insert(client, mode);
            client
        };
        let (first, second) = (attach(), attach());
        Self {
            data: Arc::new(RwLock::new(Some(session))),
            state: Arc::new(RwLock::new(state)),
            first,
            second,
            intercepted: Mutex::new(None),
            dialog_focused: AtomicBool::new(false),
            escape_resets: AtomicUsize::new(0),
            during_overlay_check: Mutex::new(None),
        }
    }

    fn with<R>(&self, f: impl FnOnce(&mut SessionMetaData) -> R) -> R {
        f(self.data.write().unwrap().as_mut().unwrap())
    }

    fn set(&self, client: ClientId, generation: u64, layer: InputLayer) {
        self.request(generation, Some(client), Some(layer)).unwrap();
    }

    fn request(
        &self,
        generation: u64,
        client: Option<ClientId>,
        layer: Option<InputLayer>,
    ) -> Result<(), String> {
        let (reply, answer) = channels::bounded(1);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                set_input_layer(
                    generation,
                    client,
                    layer,
                    Some(reply),
                    &self.state,
                    &self.data,
                );
            });
            let answer = answer.recv_timeout(TIMEOUT).unwrap();
            // The change is made and the lock released by the time the plugin hears of it.
            assert!(self.data.try_write().is_ok());
            answer
        })
    }

    fn mode(&self, client: ClientId, mode: InputMode) {
        self.with(|session| session.change_input_mode(client, mode, None))
            .unwrap();
    }

    fn layers(&self) -> usize {
        self.with(|session| session.input_layers.0.values().map(Vec::len).sum())
    }

    /// The clients in the middle of a sequence, with the keys held for them.
    fn held(&self) -> HashMap<ClientId, Vec<KeyWithModifier>> {
        self.with(|session| session.input_layers.1.clone())
    }

    fn passthrough(&self, client: ClientId, on: bool) {
        let pane = PaneId::Terminal(TerminalId::new(1));
        change_key_passthrough(client, pane, on, None, false, &self.state, &self.data).unwrap();
    }

    fn disconnect(&self, client: ClientId) {
        let mut os: Box<dyn crate::os_input_output::ServerOsApi> = Box::new(CapturingOs::default());
        remove_client_and_flush_forwards(client, &mut os, &self.state, &self.data).unwrap();
    }

    fn press(&self, client: ClientId, text: &str) -> Vec<Action> {
        let raw_bytes = match text {
            "Enter" => vec![13],
            "Esc" => vec![27],
            "Ctrl g" => vec![7],
            _ => text.as_bytes().to_vec(),
        };
        self.press_raw(client, text, raw_bytes, false)
    }

    /// A legacy terminal's LF, which can be Enter or Ctrl+J.
    fn press_lf(&self, client: ClientId) -> Vec<Action> {
        self.press_raw(client, "Ctrl j", vec![10], false)
    }

    /// Sends one key through the client's router and returns the actions it ran. With `overlay`,
    /// an open menu takes the key.
    fn press_raw(
        &self,
        client: ClientId,
        text: &str,
        raw_bytes: Vec<u8>,
        overlay: bool,
    ) -> Vec<Action> {
        let (to_screen, screen) = channels::unbounded();
        let (to_plugin, plugin) = channels::unbounded();
        let (to_server, server) = channels::unbounded();
        let to_server = SenderWithContext::new(to_server);
        let idle = self.with(|session| {
            let idle = session.senders.clone();
            session.senders.to_screen = Some(SenderWithContext::new(to_screen));
            session.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
            session.senders.to_server = Some(to_server.clone());
            idle
        });

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keys.sock");
        let name = || path.as_path().to_fs_name::<GenericFilePath>().unwrap();
        let listener = ListenerOptions::new().name(name()).create_sync().unwrap();
        let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(
            LocalSocketStream::connect(name()).unwrap(),
        );
        let receiver = IpcReceiverWithContext::new(listener.accept().unwrap());
        sender
            .send_client_msg(ClientToServerMsg::Key {
                key: key(text),
                raw_bytes,
                is_kitty_keyboard_protocol: false,
            })
            .unwrap();
        drop(sender);

        std::thread::scope(|scope| {
            scope.spawn(|| {
                while let Ok((instruction, _)) = screen.recv() {
                    match instruction {
                        ScreenInstruction::ContextMenuHandleKeyIfOpen {
                            completion: Some(mut completion),
                            intercept_as,
                            ..
                        } => {
                            let change = self.during_overlay_check.lock().unwrap().take();
                            if let Some(change) = change {
                                change(self);
                            }
                            let mut intercepted = self.intercepted.lock().unwrap();
                            let taken = match (intercepted.as_mut(), intercept_as) {
                                (Some(keys), Some(key)) => {
                                    keys.push(key);
                                    true
                                },
                                _ => overlay,
                            };
                            let dialog_focused = self.dialog_focused.load(Ordering::SeqCst);
                            completion.set_stdout_message(if !taken && dialog_focused {
                                FOCUSED_DIALOG_WANTS_KEY.to_owned()
                            } else {
                                taken.to_string()
                            });
                        },
                        ScreenInstruction::ResetAgentEscape(_) => {
                            self.escape_resets.fetch_add(1, Ordering::SeqCst);
                        },
                        _ => {},
                    }
                }
            });
            scope.spawn(|| {
                while let Ok((instruction, _)) = server.recv() {
                    if let ServerInstruction::ChangeMode(client, mode, completion) = instruction {
                        change_client_mode(client, mode, completion, &self.state, &self.data)
                            .unwrap();
                    }
                }
            });
            route_thread_main(
                self.data.clone(),
                self.state.clone(),
                Box::new(CapturingOs::default()),
                to_server,
                receiver,
                client,
                TIMEOUT,
            )
            .unwrap();
            // Closes the queues, so that the threads above finish.
            self.with(|session| session.senders = idle);
        });
        plugin
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PluginInstruction::UserInput {
                    client_id, action, ..
                } => {
                    assert_eq!(client_id, client);
                    Some(action)
                },
                _ => None,
            })
            .collect()
    }
}

/// Normal is the default mode, with nothing bound in it.
fn unbound() -> Fixture {
    Fixture::new(config(
        "default_mode \"normal\"\nkeybinds clear-defaults=true {}",
    ))
}

fn normal_bindings(bindings: &str) -> Fixture {
    Fixture::new(config(&format!(
        "default_mode \"normal\"\nkeybinds clear-defaults=true {{\nnormal {{\n{bindings}\n}}\n}}"
    )))
}

#[test]
fn the_newest_layer_wins_and_replacing_keeps_the_order() {
    let fixture = unbound();
    let client = fixture.first;
    fixture.set(
        client,
        OLD,
        layer(&[("x", ran("old x")), ("o", ran("old o"))], false),
    );
    fixture.set(client, NEW, layer(&[("x", ran("new x"))], false));
    assert_eq!(fixture.press(client, "x"), ran("new x"));
    assert_eq!(fixture.press(client, "o"), ran("old o"));

    fixture.set(client, OLD, layer(&[("x", ran("replaced"))], false));
    assert_eq!(fixture.press(client, "x"), ran("new x"));
    assert_eq!(fixture.press(client, "o"), write("o", b"o"));

    fixture.request(NEW, Some(client), None).unwrap();
    assert_eq!(fixture.press(client, "x"), ran("replaced"));
}

#[test]
fn layers_belong_to_one_client() {
    let fixture = unbound();
    fixture.set(fixture.first, OLD, layer(&[("x", ran("first"))], true));
    assert_eq!(fixture.press(fixture.second, "x"), write("x", b"x"));
    fixture.set(fixture.second, OLD, layer(&[("x", ran("second"))], false));
    assert_eq!(fixture.press(fixture.first, "x"), ran("first"));
    assert_eq!(fixture.press(fixture.second, "x"), ran("second"));

    fixture.request(OLD, Some(fixture.first), None).unwrap();
    assert_eq!(fixture.press(fixture.first, "x"), write("x", b"x"));
    assert_eq!(fixture.press(fixture.second, "x"), ran("second"));
}

#[test]
fn a_user_binding_wins_even_when_it_is_empty() {
    let fixture = normal_bindings("bind \"x\" { WriteChars \"user\"; }\nbind \"e\" {}\n");
    let client = fixture.first;
    let bindings = [
        ("x", ran("layer")),
        ("e", ran("layer")),
        ("l", ran("layer")),
    ];
    fixture.set(client, OLD, layer(&bindings, true));
    assert_eq!(fixture.press(client, "x"), ran("user"));
    assert_eq!(fixture.press(client, "e"), []);
    assert_eq!(fixture.press(client, "l"), ran("layer"));
}

#[test]
fn a_legacy_line_feed_respects_the_users_ctrl_j_and_enter() {
    let enter = || [("Enter", ran("layer"))];
    for swallow in [false, true] {
        let empty = normal_bindings("bind \"Ctrl j\" {}\n");
        empty.set(empty.first, OLD, layer(&enter(), swallow));
        assert_eq!(empty.press_lf(empty.first), []);
        // A real Enter is not Ctrl+J.
        assert_eq!(empty.press(empty.first, "Enter"), ran("layer"));

        let bound = normal_bindings("bind \"Ctrl j\" { WriteChars \"user\"; }");
        bound.set(bound.first, OLD, layer(&enter(), swallow));
        assert_eq!(bound.press_lf(bound.first), ran("user"));

        let user_enter = normal_bindings("bind \"Enter\" { WriteChars \"user\"; }");
        let without_layer = user_enter.press_lf(user_enter.first);
        user_enter.set(user_enter.first, OLD, layer(&enter(), swallow));
        assert_eq!(user_enter.press_lf(user_enter.first), without_layer);

        let neither = unbound();
        neither.set(neither.first, OLD, layer(&enter(), swallow));
        assert_eq!(neither.press_lf(neither.first), ran("layer"));
    }
}

#[test]
fn unmatched_keys_pass_through_unless_a_layer_swallows_them() {
    let fixture = unbound();
    let client = fixture.first;
    fixture.set(client, OLD, layer(&[("o", ran("old"))], false));
    fixture.set(
        client,
        NEW,
        layer(&[("n", ran("new")), ("e", vec![])], false),
    );
    assert_eq!(fixture.press(client, "u"), write("u", b"u"));
    assert_eq!(fixture.press(client, "o"), ran("old"));
    assert_eq!(fixture.press(client, "e"), []);

    fixture.set(client, NEW, layer(&[("n", ran("new"))], true));
    assert_eq!(fixture.press(client, "n"), ran("new"));
    assert_eq!(fixture.press(client, "u"), [Action::NoOp]);
    assert_eq!(fixture.press(client, "o"), [Action::NoOp]);

    // A swallowing layer at the bottom leaves the ones above it working.
    fixture.set(client, NEW, layer(&[("n", ran("new"))], false));
    fixture.set(client, OLD, layer(&[("o", ran("old"))], true));
    assert_eq!(fixture.press(client, "n"), ran("new"));
    assert_eq!(fixture.press(client, "o"), ran("old"));
    assert_eq!(fixture.press(client, "u"), [Action::NoOp]);
}

#[test]
fn ctrl_g_leaves_a_swallowing_layer_for_locked_mode() {
    let mut config = Config::from_default_assets().unwrap();
    config.options.default_mode = Some(InputMode::Normal);
    let fixture = Fixture::new(config);
    let client = fixture.first;
    fixture.set(client, OLD, layer(&[], true));
    assert_eq!(fixture.press(client, "x"), [Action::NoOp]);
    assert_eq!(
        fixture.press(client, "Ctrl g"),
        [Action::SwitchToMode {
            input_mode: InputMode::Locked
        }]
    );
    assert_eq!(fixture.press(client, "x"), write("x", b"x"));
}

#[test]
fn layers_do_nothing_outside_normal_mode() {
    let fixture = unbound();
    let client = fixture.first;
    for mode in [
        InputMode::RenameTab,
        InputMode::EnterSearch,
        InputMode::Scroll,
        InputMode::Locked,
    ] {
        fixture.mode(client, mode);
        let before = fixture.press(client, "x");
        fixture.set(client, OLD, layer(&[("x", ran("layer"))], true));
        assert_eq!(fixture.press(client, "x"), before, "{mode:?}");
        fixture.mode(client, InputMode::Normal);
        assert_eq!(fixture.press(client, "x"), ran("layer"), "{mode:?}");
        fixture.request(OLD, Some(client), None).unwrap();
    }
}

#[test]
fn layers_do_nothing_under_the_palette_or_passthrough() {
    let fixture = unbound();
    let client = fixture.first;
    fixture.set(client, OLD, layer(&[("x", ran("layer"))], true));

    fixture
        .with(|session| session.set_command_palette_open(client, true))
        .unwrap();
    assert_eq!(fixture.press(client, "x"), write("x", b"x"));
    fixture
        .with(|session| session.set_command_palette_open(client, false))
        .unwrap();
    assert_eq!(fixture.press(client, "x"), ran("layer"));

    fixture.with(|session| {
        session
            .key_passthrough_clients
            .insert(client, PaneId::Terminal(TerminalId::new(1)))
    });
    assert_eq!(fixture.press(client, "x"), write("x", b"x"));
}

#[test]
fn a_client_locked_by_default_uses_layers_only_once_unlocked() {
    let fixture = Fixture::new(config(
        "default_mode \"locked\"\nkeybinds clear-defaults=true {}",
    ));
    let client = fixture.first;
    fixture.set(client, OLD, layer(&[("x", ran("layer"))], true));
    assert_eq!(fixture.press(client, "x"), write("x", b"x"));
    fixture.mode(client, InputMode::Normal);
    assert_eq!(fixture.press(client, "x"), ran("layer"));
    assert_eq!(fixture.press(client, "u"), [Action::NoOp]);
}

#[test]
fn an_open_menu_takes_enter_and_esc_before_a_layer() {
    let fixture = unbound();
    let client = fixture.first;
    let bindings = [("Enter", ran("layer")), ("Esc", ran("layer"))];
    fixture.set(client, OLD, layer(&bindings, false));
    for (text, byte) in [("Enter", 13), ("Esc", 27)] {
        assert_eq!(fixture.press_raw(client, text, vec![byte], true), []);
        assert_eq!(
            fixture.press_raw(client, text, vec![byte], false),
            ran("layer")
        );
    }
}

#[test]
fn a_plugin_intercepting_keys_gets_them_before_a_layer() {
    let fixture = normal_bindings("bind \"b\" { WriteChars \"user\"; }");
    let client = fixture.first;
    let bindings = [
        ("Esc", ran("layer")),
        ("e", vec![]),
        ("Enter", ran("layer")),
    ];
    fixture.set(client, OLD, layer(&bindings, true));
    *fixture.intercepted.lock().unwrap() = Some(vec![]);

    // Bound by the layer, bound to nothing, and swallowed.
    for text in ["Esc", "e", "c"] {
        assert_eq!(fixture.press(client, text), [], "{text}");
    }
    // Without layers a legacy LF is written, and so intercepted, as Ctrl+J.
    assert_eq!(fixture.press_lf(client), []);
    // The user's own binding is not intercepted, as without layers.
    assert_eq!(fixture.press(client, "b"), ran("user"));
    assert_eq!(
        fixture.intercepted.lock().unwrap().take(),
        Some(vec![key("Esc"), key("e"), key("c"), key("Ctrl j")])
    );

    assert_eq!(fixture.press(client, "Esc"), ran("layer"));
    assert_eq!(fixture.press(client, "c"), [Action::NoOp]);
}

#[test]
fn a_focused_dialog_gets_keys_before_a_layer() {
    let fixture = normal_bindings("bind \"b\" { WriteChars \"user\"; }");
    let client = fixture.first;
    let bindings = [
        ("Esc", ran("layer")),
        ("e", vec![]),
        // The layer writes other bytes under the same key.
        ("w", write("w", b"layer")),
    ];
    fixture.set(client, OLD, layer(&bindings, true));

    fixture.dialog_focused.store(true, Ordering::SeqCst);
    // Bound by the layer, bound to nothing, and swallowed.
    assert_eq!(fixture.press(client, "Esc"), write("Esc", b"\x1b"));
    // An agent in an overlay sees a repeated Esc, as without layers.
    assert_eq!(fixture.escape_resets.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.press(client, "e"), write("e", b"e"));
    assert_eq!(fixture.press(client, "w"), write("w", b"w"));
    assert_eq!(fixture.press(client, "Enter"), write("Enter", b"\r"));
    assert_eq!(fixture.press_lf(client), write("Ctrl j", b"\n"));
    // The user's own binding still applies, and an open menu still comes first.
    assert_eq!(fixture.press(client, "b"), ran("user"));
    assert_eq!(fixture.press_raw(client, "Esc", vec![27], true), []);

    fixture.dialog_focused.store(false, Ordering::SeqCst);
    fixture.escape_resets.store(0, Ordering::SeqCst);
    assert_eq!(fixture.press(client, "Esc"), ran("layer"));
    assert_eq!(fixture.escape_resets.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.press(client, "w"), write("w", b"layer"));
    assert_eq!(fixture.press(client, "c"), [Action::NoOp]);
}

#[test]
fn a_focused_dialog_gets_only_what_it_would_without_layers() {
    let fixture = Fixture::new(config(
        "default_mode \"locked\"\nkeybinds clear-defaults=true {}",
    ));
    let client = fixture.first;
    fixture.mode(client, InputMode::Normal);
    fixture.dialog_focused.store(true, Ordering::SeqCst);
    let without_layers = fixture.press(client, "x");
    fixture.set(client, OLD, layer(&[("x", ran("layer"))], true));
    assert_eq!(fixture.press(client, "x"), without_layers);
    assert_eq!(without_layers, [Action::NoOp]);
}

#[test]
fn a_client_without_layers_resolves_keys_as_before() {
    let mut config = Config::from_default_assets().unwrap();
    config.options.default_mode = Some(InputMode::Normal);
    let fixture = Fixture::new(config);
    let client = fixture.first;
    // Another client's layer must not matter either.
    fixture.set(fixture.second, OLD, layer(&[("x", ran("layer"))], true));
    for mode in [InputMode::Normal, InputMode::Scroll, InputMode::RenameTab] {
        for (text, raw_bytes) in [
            ("x", b"x".as_slice()),
            ("j", b"j"),
            ("Enter", b"\r"),
            ("Esc", b"\x1b"),
            ("Alt n", b"\x1bn"),
            ("Ctrl g", b"\x07"),
        ] {
            fixture.mode(client, mode);
            let expected = fixture.with(|session| {
                let (keybinds, mode, default_mode) =
                    session.get_client_keybinds_and_mode(&client).unwrap();
                keybinds.get_actions_for_key_in_mode_or_default_action(
                    mode,
                    &key(text),
                    raw_bytes.to_vec(),
                    default_mode,
                    false,
                )
            });
            assert_eq!(
                fixture.press_raw(client, text, raw_bytes.to_vec(), false),
                expected,
                "{text} in {mode:?}"
            );
        }
    }
}

#[test]
fn an_upper_case_letter_is_the_same_key_as_its_shift_chord() {
    let fixture = unbound();
    let client = fixture.first;
    fixture.set(client, OLD, layer(&[("Shift a", ran("layer"))], false));
    assert_eq!(fixture.press(client, "A"), ran("layer"));
    assert_eq!(fixture.press(client, "a"), write("a", b"a"));
}

#[test]
fn a_disconnect_removes_the_clients_layers_and_later_requests_are_refused() {
    let fixture = unbound();
    let (gone, stays) = (fixture.first, fixture.second);
    fixture.set(gone, OLD, layer(&[], true));
    fixture.set(stays, OLD, layer(&[("x", ran("layer"))], false));
    let mut os: Box<dyn crate::os_input_output::ServerOsApi> = Box::new(CapturingOs::default());
    remove_client_and_flush_forwards(gone, &mut os, &fixture.state, &fixture.data).unwrap();
    assert_eq!(fixture.layers(), 1);

    for request in [Some(layer(&[], true)), None] {
        let error = fixture.request(OLD, Some(gone), request).unwrap_err();
        assert!(error.contains("not attached"), "{error}");
    }
    assert_eq!(fixture.layers(), 1);
    assert_eq!(fixture.press(stays, "x"), ran("layer"));
}

#[test]
fn a_reply_arrives_once_the_layer_is_in_place() {
    let fixture = unbound();
    let client = fixture.first;
    let set = layer(&[("x", ran("layer"))], true);
    assert_eq!(
        fixture.request(OLD, Some(client), Some(set.clone())),
        Ok(())
    );
    fixture.with(|session| {
        assert_eq!(session.input_layers.0[&client], [(OLD, set)]);
    });
    assert_eq!(fixture.request(OLD, Some(client), None), Ok(()));
    assert_eq!(fixture.layers(), 0);
}

#[test]
fn removal_covers_every_client_but_only_one_owner() {
    let fixture = unbound();
    fixture.request(OLD, Some(fixture.first), None).unwrap();
    fixture.request(OLD, None, None).unwrap();
    for client in [fixture.first, fixture.second] {
        fixture.set(client, OLD, layer(&[("x", ran("old"))], false));
    }
    fixture.set(fixture.first, NEW, layer(&[("n", ran("new"))], false));
    assert_eq!(fixture.layers(), 3);

    fixture.request(OLD, None, None).unwrap();
    assert_eq!(fixture.layers(), 1);
    assert_eq!(fixture.press(fixture.first, "n"), ran("new"));
    assert_eq!(fixture.press(fixture.first, "x"), write("x", b"x"));

    let error = fixture.request(OLD, None, Some(layer(&[], true)));
    assert!(error.unwrap_err().contains("needs a client"));
    assert_eq!(fixture.layers(), 1);
}

#[test]
fn a_sequence_runs_its_actions_once_and_writes_none_of_its_keys() {
    let fixture = unbound();
    let client = fixture.first;
    let bindings: [(&[&str], _); 3] = [
        (&["Ctrl x", "b"], ran("two")),
        (&["Ctrl x", "c", "d"], ran("three")),
        (&["o"], ran("one")),
    ];
    for swallow in [false, true] {
        fixture.set(client, OLD, sequences(&bindings, swallow));
        for _ in 0..2 {
            assert_eq!(fixture.press(client, "Ctrl x"), [Action::NoOp]);
            assert_eq!(fixture.press(client, "b"), ran("two"));
            assert!(fixture.held().is_empty());

            assert_eq!(fixture.press(client, "Ctrl x"), [Action::NoOp]);
            assert_eq!(fixture.press(client, "c"), [Action::NoOp]);
            assert_eq!(
                fixture.held(),
                HashMap::from([(client, vec![key("Ctrl x"), key("c")])])
            );
            assert_eq!(fixture.press(client, "d"), ran("three"));
            assert!(fixture.held().is_empty());
        }
        assert_eq!(fixture.press(client, "o"), ran("one"));
    }
}

#[test]
fn a_wrong_key_is_dropped_and_ends_the_sequence() {
    let fixture = unbound();
    let client = fixture.first;
    let bindings: [(&[&str], _); 2] =
        [(&["x", "a", "b"], ran("sequence")), (&["o"], ran("single"))];
    fixture.set(client, OLD, sequences(&bindings, false));
    // `o` has its own binding and `x` starts the sequence, but after a prefix neither is looked up
    // alone.
    for prefix in [&["x"][..], &["x", "a"]] {
        for wrong in ["u", "o", "x"] {
            for text in prefix {
                assert_eq!(fixture.press(client, text), [Action::NoOp]);
            }
            assert_eq!(fixture.press(client, wrong), [Action::NoOp]);
            assert!(fixture.held().is_empty());
            assert_eq!(fixture.press(client, "u"), write("u", b"u"));
            assert_eq!(fixture.press(client, "o"), ran("single"));
        }
    }
}

#[test]
fn two_layers_can_share_a_prefix() {
    let fixture = unbound();
    let client = fixture.first;
    let old: [(&[&str], _); 3] = [
        (&["x", "a"], ran("old a")),
        (&["x", "s"], ran("old s")),
        (&["y"], ran("old y")),
    ];
    let new: [(&[&str], _); 3] = [
        (&["x", "b"], ran("new b")),
        (&["x", "s"], ran("new s")),
        (&["y", "y"], ran("new y y")),
    ];
    fixture.set(client, OLD, sequences(&old, false));
    fixture.set(client, NEW, sequences(&new, false));
    let after = |prefix: &str, text: &str| {
        assert_eq!(fixture.press(client, prefix), [Action::NoOp]);
        fixture.press(client, text)
    };
    assert_eq!(after("x", "a"), ran("old a"));
    assert_eq!(after("x", "b"), ran("new b"));
    assert_eq!(after("x", "s"), ran("new s"));
    // The newest layer decides, even with only part of a sequence.
    assert_eq!(after("y", "y"), ran("new y y"));

    // A swallowing layer hides the older one in the middle of a sequence too.
    fixture.set(client, NEW, sequences(&new, true));
    assert_eq!(after("x", "b"), ran("new b"));
    assert_eq!(after("x", "a"), [Action::NoOp]);
    assert!(fixture.held().is_empty());
}

#[test]
fn a_user_binding_wins_only_for_the_first_key_of_a_sequence() {
    let fixture = normal_bindings("bind \"s\" { WriteChars \"user\"; }\nbind \"e\" {}\n");
    let client = fixture.first;
    let bindings: [(&[&str], _); 3] = [
        (&["s", "a"], ran("never")),
        (&["x", "s"], ran("bound second")),
        (&["x", "e"], ran("empty second")),
    ];
    fixture.set(client, OLD, sequences(&bindings, false));
    assert_eq!(fixture.press(client, "s"), ran("user"));
    assert_eq!(fixture.press(client, "a"), write("a", b"a"));
    for (second, name) in [("s", "bound second"), ("e", "empty second")] {
        assert_eq!(fixture.press(client, "x"), [Action::NoOp]);
        assert_eq!(fixture.press(client, second), ran(name));
    }
    assert_eq!(fixture.press(client, "s"), ran("user"));
}

#[test]
fn ctrl_g_ends_a_sequence_and_then_locks() {
    let mut config = Config::from_default_assets().unwrap();
    config.options.default_mode = Some(InputMode::Normal);
    let fixture = Fixture::new(config);
    let client = fixture.first;
    fixture.set(
        client,
        OLD,
        sequences(&[(&["x", "b"], ran("sequence"))], true),
    );
    assert_eq!(fixture.press(client, "x"), [Action::NoOp]);
    assert_eq!(fixture.press(client, "Ctrl g"), [Action::NoOp]);
    assert_eq!(
        fixture.press(client, "Ctrl g"),
        [Action::SwitchToMode {
            input_mode: InputMode::Locked
        }]
    );
    assert_eq!(fixture.press(client, "b"), write("b", b"b"));
}

#[test]
fn a_key_that_a_menu_takes_leaves_the_sequence_alone() {
    let fixture = unbound();
    let client = fixture.first;
    let bindings: [(&[&str], _); 1] = [(&["Enter", "x"], ran("sequence"))];
    fixture.set(client, OLD, sequences(&bindings, false));
    assert_eq!(fixture.press_raw(client, "Enter", vec![13], true), []);
    assert_eq!(fixture.press(client, "x"), write("x", b"x"));

    assert_eq!(fixture.press(client, "Enter"), [Action::NoOp]);
    // Neither a wrong key nor the one that would finish it counts.
    for text in ["Esc", "x"] {
        assert_eq!(fixture.press_raw(client, text, vec![0], true), []);
    }
    assert_eq!(fixture.press(client, "x"), ran("sequence"));
}

#[test]
fn the_palette_leaves_the_sequence_alone() {
    let fixture = unbound();
    let client = fixture.first;
    let bindings: [(&[&str], _); 1] = [(&["x", "b"], ran("sequence"))];
    fixture.set(client, OLD, sequences(&bindings, false));
    let palette = |open| {
        fixture
            .with(|session| session.set_command_palette_open(client, open))
            .unwrap();
    };
    assert_eq!(fixture.press(client, "x"), [Action::NoOp]);
    palette(true);
    assert_eq!(fixture.press(client, "b"), write("b", b"b"));
    fixture.with(|session| session.change_mode_for_all_clients(InputMode::Scroll));
    palette(false);
    assert_eq!(fixture.press(client, "b"), ran("sequence"));
}

#[test]
fn an_intercepting_plugin_gets_the_keys_of_a_sequence_that_the_user_has_not_bound() {
    let fixture = normal_bindings("bind \"s\" { WriteChars \"user\"; }");
    let client = fixture.first;
    let bindings: [(&[&str], _); 2] = [
        (&["x", "b"], ran("sequence")),
        (&["x", "s"], ran("bound second")),
    ];
    fixture.set(client, OLD, sequences(&bindings, false));
    assert_eq!(fixture.press(client, "x"), [Action::NoOp]);
    *fixture.intercepted.lock().unwrap() = Some(vec![]);
    assert_eq!(fixture.press(client, "b"), []);
    // Interception never gets the user's bindings, so this key goes on to the sequence.
    assert_eq!(fixture.press(client, "s"), ran("bound second"));
    assert_eq!(
        fixture.intercepted.lock().unwrap().take(),
        Some(vec![key("b")])
    );
    assert_eq!(fixture.press(client, "b"), write("b", b"b"));
}

#[test]
fn a_key_for_a_dialog_or_a_nested_session_ends_the_sequence() {
    let fixture = unbound();
    let client = fixture.first;
    let bindings: [(&[&str], _); 1] = [(&["x", "a", "b"], ran("sequence"))];
    fixture.set(client, OLD, sequences(&bindings, false));
    let dialog = |focused| fixture.dialog_focused.store(focused, Ordering::SeqCst);

    // A dialog that also got the prefix does not start a sequence.
    dialog(true);
    assert_eq!(fixture.press(client, "x"), write("x", b"x"));
    assert!(fixture.held().is_empty());
    dialog(false);
    assert_eq!(fixture.press(client, "x"), [Action::NoOp]);
    dialog(true);
    assert_eq!(fixture.press(client, "a"), write("a", b"a"));
    dialog(false);
    assert!(fixture.held().is_empty());
    assert_eq!(fixture.press(client, "a"), write("a", b"a"));

    assert_eq!(fixture.press(client, "x"), [Action::NoOp]);
    fixture.passthrough(client, true);
    assert!(fixture.held().is_empty());
    assert_eq!(fixture.press(client, "a"), write("a", b"a"));
    fixture.passthrough(client, false);
    assert_eq!(fixture.press(client, "a"), write("a", b"a"));
}

#[test]
fn two_clients_can_be_in_different_sequences() {
    let fixture = unbound();
    let (first, second) = (fixture.first, fixture.second);
    let bindings: [(&[&str], _); 2] = [(&["x", "a"], ran("x a")), (&["y", "a"], ran("y a"))];
    for client in [first, second] {
        fixture.set(client, OLD, sequences(&bindings, false));
    }
    assert_eq!(fixture.press(first, "x"), [Action::NoOp]);
    assert_eq!(fixture.press(second, "y"), [Action::NoOp]);
    assert_eq!(fixture.press(first, "a"), ran("x a"));
    assert_eq!(fixture.press(second, "a"), ran("y a"));
}

#[test]
fn a_sequence_continues_against_the_layers_there_when_the_next_key_arrives() {
    let fixture = unbound();
    let client = fixture.first;
    let set = |generation, second: &str| {
        let bindings: [(&[&str], _); 1] = [(&["x", second], ran(second))];
        fixture.set(client, generation, sequences(&bindings, false));
    };
    set(OLD, "a");
    assert_eq!(fixture.press(client, "x"), [Action::NoOp]);
    set(OLD, "b");
    assert_eq!(fixture.press(client, "b"), ran("b"));

    assert_eq!(fixture.press(client, "x"), [Action::NoOp]);
    fixture.set(client, OLD, layer(&[("b", ran("single"))], false));
    assert_eq!(fixture.press(client, "b"), [Action::NoOp]);
    assert_eq!(fixture.press(client, "b"), ran("single"));

    // Another layer keeps the sequence going when one is removed.
    set(OLD, "a");
    set(NEW, "b");
    assert_eq!(fixture.press(client, "x"), [Action::NoOp]);
    fixture.request(NEW, Some(client), None).unwrap();
    assert_eq!(fixture.press(client, "a"), ran("a"));
}

#[test]
fn a_sequence_does_not_outlive_its_layers_mode_or_client() {
    type End = fn(&Fixture, ClientId);
    let ends: [(&str, End); 6] = [
        ("removed", |fixture, client| {
            fixture.request(OLD, Some(client), None).unwrap();
        }),
        ("removed for every client", |fixture, _| {
            fixture.request(OLD, None, None).unwrap();
        }),
        ("mode", |fixture, client| {
            fixture.mode(client, InputMode::Scroll);
        }),
        ("mode of every client", |fixture, _| {
            fixture.with(|session| session.change_mode_for_all_clients(InputMode::Locked));
        }),
        ("passthrough", |fixture, client| {
            fixture.passthrough(client, true);
        }),
        ("disconnect", |fixture, client| fixture.disconnect(client)),
    ];
    let bindings: [(&[&str], _); 1] = [(&["x", "a", "b"], ran("sequence"))];
    for (name, end) in ends {
        // The change comes between two keys, or while the router waits for the overlay check.
        for during_check in [false, true] {
            let fixture = unbound();
            let client = fixture.first;
            fixture.set(client, OLD, sequences(&bindings, false));
            assert_eq!(fixture.press(client, "x"), [Action::NoOp]);
            assert_eq!(fixture.held().len(), 1);
            if during_check {
                *fixture.during_overlay_check.lock().unwrap() =
                    Some(Box::new(move |fixture| end(fixture, client)));
                assert_eq!(fixture.press(client, "a"), [Action::NoOp]);
                assert!(fixture.during_overlay_check.lock().unwrap().is_none());
            } else {
                end(&fixture, client);
            }
            assert!(fixture.held().is_empty(), "{name}, {during_check}");
            if name == "disconnect" {
                continue;
            }

            // Back as it was, without a key in between.
            fixture.mode(client, InputMode::Normal);
            fixture.passthrough(client, false);
            fixture.set(client, OLD, sequences(&bindings, false));
            assert_eq!(
                fixture.press(client, "a"),
                write("a", b"a"),
                "{name}, {during_check}"
            );
        }
    }
}

#[test]
fn keys_are_held_only_for_a_client_that_can_continue_a_sequence() {
    let fixture = unbound();
    let client = fixture.first;
    let hold = || {
        fixture.with(|session| session.hold_layer_keys(client, vec![key("x")]));
        fixture.held().len()
    };
    let bindings: [(&[&str], _); 1] = [(&["x", "a"], ran("sequence"))];
    assert_eq!(hold(), 0);
    fixture.set(client, OLD, sequences(&bindings, false));
    assert_eq!(hold(), 1);
    fixture.with(|session| session.hold_layer_keys(client, vec![]));
    assert!(fixture.held().is_empty());
    fixture.mode(client, InputMode::Scroll);
    assert_eq!(hold(), 0);
    fixture.mode(client, InputMode::Normal);
    fixture.passthrough(client, true);
    assert_eq!(hold(), 0);
    fixture.passthrough(client, false);
    assert_eq!(hold(), 1);
    fixture.request(OLD, Some(client), None).unwrap();
    assert_eq!(hold(), 0);
}

#[test]
fn an_action_that_ends_a_sequence_can_change_the_mode() {
    let fixture = unbound();
    let client = fixture.first;
    let lock = vec![Action::SwitchToMode {
        input_mode: InputMode::Locked,
    }];
    fixture.set(
        client,
        OLD,
        sequences(&[(&["x", "l"], lock.clone())], false),
    );
    assert_eq!(fixture.press(client, "x"), [Action::NoOp]);
    assert_eq!(fixture.press(client, "l"), lock);
    assert_eq!(fixture.press(client, "x"), write("x", b"x"));
}

#[test]
fn navigation_metadata_matches_actual_routing_without_a_geometry_change() {
    use yinz_types::{geometry::Direction, structured_render::NavigationAction as Nav};
    let fixture = normal_bindings(
        r#"bind "n" { GoToNextTab; }
bind "h" { MoveFocus "Left"; }
bind "l" { MoveFocus "Right"; }
bind "x" { GoToNextTab; GoToPreviousTab; }
bind "q" { SwitchFocus; }
bind "s" { WriteChars "private"; }"#,
    );
    let client = fixture.first;
    let shortcuts = |viewer| fixture.with(|session| session.navigation_shortcuts(viewer));
    assert_eq!(shortcuts(client).redirects, [key("q"), key("x")]);
    let normal = vec![
        (key("h"), Nav::Focus(Direction::Left)),
        (key("l"), Nav::Focus(Direction::Right)),
        (key("n"), Nav::NextTab),
    ];
    assert_eq!(shortcuts(client).direct, normal);
    assert_eq!(fixture.press(client, "n"), [Action::GoToNextTab]);
    fixture.passthrough(client, true);
    assert!(shortcuts(client).direct.is_empty());
    for k in ["n", "h", "l"] {
        assert_eq!(fixture.press(client, k), write(k, k.as_bytes()));
    }
    assert_eq!(shortcuts(fixture.second).direct, normal);
    fixture.passthrough(client, false);
    assert_eq!(shortcuts(client).direct, normal);
    fixture.mode(client, InputMode::Locked);
    assert!(shortcuts(client).direct.is_empty());
    fixture.mode(client, InputMode::Normal);
    fixture.set(
        client,
        OLD,
        sequences(&[(&["g", "n"], vec![Action::GoToPreviousTab])], true),
    );
    assert_eq!(shortcuts(client).direct, normal);
    assert_eq!(shortcuts(client).redirects, [key("g"), key("q"), key("x")]);
    fixture.press(client, "g");
    assert_eq!(shortcuts(client).direct, [(key("n"), Nav::PreviousTab)]);
    assert!(shortcuts(client).redirects.is_empty());
    assert_eq!(fixture.press(client, "n"), [Action::GoToPreviousTab]);
    assert_eq!(shortcuts(client).direct, normal);
}

#[test]
fn held_focus_continuation_is_directional_until_canceled_or_consumed() {
    use yinz_types::{geometry::Direction, structured_render::NavigationAction as Nav};
    let fixture = normal_bindings(r#"bind "l" { MoveFocus "Left"; }"#);
    let client = fixture.first;
    let right = Action::MoveFocus {
        direction: Direction::Right,
    };
    fixture.set(
        client,
        OLD,
        sequences(&[(&["g", "l"], vec![right.clone()])], false),
    );
    let shortcuts = || fixture.with(|session| session.navigation_shortcuts(client));
    let normal = shortcuts();
    assert_eq!(normal.direct, [(key("l"), Nav::Focus(Direction::Left))]);
    assert_eq!(normal.redirects, [key("g")]);
    assert!(!normal.held_prefix);
    for (first, action) in [("Alt Right", Action::NoOp), ("l", right)] {
        assert_eq!(fixture.press(client, "g"), [Action::NoOp]);
        let held = shortcuts();
        assert!(held.held_prefix);
        assert_eq!(held.direct, [(key("l"), Nav::Focus(Direction::Right))]);
        assert!(held.redirects.is_empty());
        assert_eq!(fixture.press(client, first), [action]);
        assert_eq!(shortcuts(), normal);
        assert_eq!(
            fixture.press(client, "l"),
            [Action::MoveFocus {
                direction: Direction::Left,
            }]
        );
    }
}

/// What the window of an app knows about this client's keys.
fn app_keys(fixture: &Fixture, client: ClientId) -> yinz_types::structured_render::AppKeys {
    yinz_types::structured_render::AppKeys {
        keys: fixture.with(|session| session.app_keys(client)),
        ..Default::default()
    }
}

#[test]
fn an_app_gets_exactly_the_keys_that_the_router_would_type_into_its_pane() {
    use yinz_types::structured_render::KeyUse;
    use InputMode::*;
    let modes = [
        Normal,
        Locked,
        Resize,
        Pane,
        Tab,
        Scroll,
        EnterSearch,
        Search,
        RenameTab,
        RenamePane,
        Session,
        Move,
        Tmux,
        Agent,
        Select,
        Notifications,
    ];
    let keys = [
        "a",
        "h",
        "n",
        "Ctrl g",
        "Ctrl p",
        "Ctrl x",
        "Alt n",
        "Alt Right",
        "Enter",
        "Esc",
        "Tab",
        "F1",
        "Backspace",
        "Left",
    ];
    for kdl in ["", "default_mode \"locked\"", "default_mode \"pane\""] {
        let defaults = Config::from_default_assets().unwrap();
        let fixture = Fixture::new(Config::from_kdl(kdl, Some(defaults)).unwrap());
        let client = fixture.first;
        for mode in modes {
            for text in keys {
                fixture.mode(client, mode);
                let report = app_keys(&fixture, client);
                let typed = matches!(
                    fixture.press(client, text).as_slice(),
                    [Action::Write { key_with_modifier: Some(pressed), .. }] if *pressed == key(text)
                );
                assert_eq!(
                    report.use_of(&key(text)) == KeyUse::Pane,
                    typed,
                    "{text} in {mode:?} with {kdl:?}: {report:?}"
                );
                let takes_text = !matches!(mode, Normal | Locked);
                assert_eq!(report.keys.unwrap().text, takes_text, "{mode:?}");
            }
        }
    }
}

#[test]
fn only_keys_that_change_neither_the_mode_nor_the_focus_are_steady() {
    use yinz_types::structured_render::KeyUse::{Moving, Pane, Steady};
    let fixture = Fixture::new(config(
        r#"default_mode "normal"
keybinds clear-defaults=true {
    normal {
        bind "a" { Resize "Increase"; }
        bind "b" { Resize "Increase"; MoveFocus "Left"; }
        bind "c" { NewPane; }
        bind "d" { WriteChars "x"; }
        bind "e" {}
        bind "u" { ScrollUp; }
    }
    scroll {
        bind "d" { WriteChars "x"; }
        bind "j" { ScrollDown; }
        bind "u" { ScrollUp; }
    }
}"#,
    ));
    let client = fixture.first;
    let uses = |keys: &str| -> Vec<_> {
        let report = app_keys(&fixture, client);
        keys.chars()
            .map(|letter| report.use_of(&key(&letter.to_string())))
            .collect()
    };
    assert_eq!(
        uses("abcdeuz"),
        [Steady, Moving, Moving, Steady, Steady, Moving, Pane]
    );
    fixture.mode(client, InputMode::Scroll);
    assert_eq!(uses("djuz"), [Moving, Moving, Steady, Moving]);
    fixture.mode(client, InputMode::RenamePane);
    assert_eq!(uses("z"), [Steady]);
    let report = app_keys(&fixture, client);
    assert_eq!(report.use_of(&key("Backspace")), Steady);
    assert_eq!(report.use_of(&key("Left")), Moving);
}

#[test]
fn the_keys_of_a_layer_and_of_its_sequences_are_not_for_an_app() {
    use yinz_types::structured_render::KeyUse::{Moving, Pane, Steady};
    let fixture = normal_bindings(r#"bind "b" { MoveFocus "Left"; }"#);
    let client = fixture.first;
    let uses = || {
        let report = app_keys(&fixture, client);
        ["b", "g", "x", "n", "z"].map(|text| report.use_of(&key(text)))
    };
    assert_eq!(uses(), [Moving, Pane, Pane, Pane, Pane]);
    let bindings: &[(&[&str], _)] = &[(&["g", "n"], ran("n")), (&["x"], ran("x"))];
    fixture.set(client, OLD, sequences(bindings, false));
    assert_eq!(uses(), [Moving, Moving, Steady, Pane, Pane]);
    // Whatever follows belongs to the sequence.
    fixture.press(client, "g");
    assert_eq!(uses(), [Moving; 5]);
    fixture.press(client, "z");
    assert_eq!(uses(), [Moving, Moving, Steady, Pane, Pane]);
    fixture.set(client, OLD, sequences(bindings, true));
    assert_eq!(uses(), [Moving, Moving, Steady, Moving, Moving]);
    // Typed text takes no part in any of that.
    assert!(!app_keys(&fixture, client).keys.unwrap().text);
    // Layers do nothing in another mode.
    fixture.mode(client, InputMode::Locked);
    assert_eq!(uses(), [Pane; 5]);
    // Another session gets the keys as they are.
    fixture.mode(client, InputMode::Normal);
    fixture.passthrough(client, true);
    assert_eq!(app_keys(&fixture, client).keys, None);
}

/// What the screen heard about the keys since the last call.
fn published(
    screen: &channels::Receiver<(ScreenInstruction, yinz_types::diagnostics::ErrorContext)>,
) -> Vec<(ClientId, Option<KeySet>)> {
    let heard = screen
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ScreenInstruction::AppKeys(client, AppKeysStep::Keys(keys)) => Some((client, keys)),
            _ => None,
        });
    heard.collect()
}

#[test]
fn the_screen_hears_of_every_change_of_the_keys_of_a_window_that_asked() {
    use yinz_types::render_negotiation::{Agreement, Decision, Offer, Request, APP_KEYS};
    let fixture = normal_bindings(r#"bind "b" { MoveFocus "Left"; }"#);
    let client = fixture.first;
    let (to_screen, screen) = channels::unbounded();
    fixture.with(|session| session.senders.to_screen = Some(SenderWithContext::new(to_screen)));
    let now = || Some((client, fixture.with(|session| session.app_keys(client))));
    // Nothing for a window that cannot use it.
    let offer = |features| {
        let mut offer = Offer::reader(None);
        offer.features |= features;
        Request::Offer(offer)
    };
    fixture.with(|session| session.observe_native_request(client, &offer(0)));
    fixture.mode(client, InputMode::Locked);
    assert_eq!(published(&screen), []);
    // The screen has them before it answers the offer, so the first frame can say them.
    fixture.with(|session| session.observe_native_request(client, &offer(APP_KEYS)));
    assert_eq!(published(&screen).pop(), now());

    let agreed = |features| {
        Decision::Selected(Agreement {
            features,
            ..Agreement::default()
        })
    };
    fixture.with(|session| session.observe_native_decision(client, &agreed(APP_KEYS)));
    published(&screen);
    let changes: [&dyn Fn(); 6] = [
        &|| fixture.mode(client, InputMode::Normal),
        &|| fixture.set(client, OLD, layer(&[("x", ran("x"))], false)),
        &|| fixture.passthrough(client, true),
        &|| fixture.passthrough(client, false),
        &|| fixture.with(|session| session.change_mode_for_all_clients(InputMode::Pane)),
        &|| fixture.request(OLD, Some(client), None).unwrap(),
    ];
    for change in changes {
        change();
        assert_eq!(published(&screen).pop(), now());
    }
    // An older client agreed to nothing of that.
    fixture.with(|session| session.observe_native_decision(client, &agreed(0)));
    fixture.mode(client, InputMode::Normal);
    assert_eq!(published(&screen), []);
}
