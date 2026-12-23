//! `SetInputLayer`: keys go through the real router, whose screen and server ends answer here.
use super::*;
use crate::capturing_os::CapturingOs;
use crate::panes::PaneId;
use crate::plugins::PluginInstruction;
use crate::route::route_thread_main;
use crate::screen::{ScreenInstruction, FOCUSED_DIALOG_WANTS_KEY};
use crate::session_shutdown_tests::empty_session;
use crate::thread_bus::ThreadSenders;
use crate::{change_client_mode, remove_client_and_flush_forwards, ServerInstruction};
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
}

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
