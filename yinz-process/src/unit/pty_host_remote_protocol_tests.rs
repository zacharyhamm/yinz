use super::*;

#[test]
fn legacy_remote_status_does_not_verify_group_termination() {
    let status: BrokerToServerMsg = serde_json::from_str(
        r#"{"StatusReport":{"cwd":null,"shell_argv":null,"foreground_argv":null}}"#,
    )
    .unwrap();
    assert!(matches!(
        status,
        BrokerToServerMsg::StatusReport {
            child_group_terminated: false,
            ..
        }
    ));
}

use crate::pty_host::tests::sample_run_command;
use hegel::generators;
use std::io::Cursor;

fn sample_question() -> crate::questions::HookQuestion {
    crate::questions::HookQuestion::new(
        "my-agent",
        "conversation",
        vec![crate::questions::Question {
            id: "q".into(),
            header: String::new(),
            question: "Which?".into(),
            options: vec![crate::questions::Choice {
                label: "Blue".into(),
                description: String::new(),
            }],
            multiple: false,
            custom: false,
            secret: false,
        }],
    )
}

fn sample_permission() -> crate::questions::HookQuestion {
    crate::questions::HookQuestion::for_tool(
        "my-agent",
        "conversation",
        "Bash".to_owned(),
        serde_json::json!({"command":"ls"}),
    )
}

fn server_messages() -> Vec<ServerToBrokerMsg> {
    vec![
        ServerToBrokerMsg::Hello {
            windows_input: false,
            questions: false,
            permissions: false,
            protocol_version: REMOTE_PROTOCOL_VERSION,
            yinz_version: yinz_runtime::consts::VERSION.to_owned(),
        },
        ServerToBrokerMsg::Spawn {
            cmd: sample_run_command(),
            // Non-empty, so the round-trip actually exercises the carried
            // environment rather than an absent one.
            env: vec![
                ("TERM".to_owned(), "xterm-256color".to_owned()),
                ("LC_TIME".to_owned(), "C".to_owned()),
            ],
            terminal_id: 7,
            initial_size: Some(WireWinsize {
                cols: 80,
                rows: 24,
                width_in_pixels: 640,
                height_in_pixels: 384,
            }),
            owner: Some("owner".to_owned()),
        },
        ServerToBrokerMsg::Resize {
            size: WireWinsize {
                cols: 120,
                rows: 40,
                width_in_pixels: 0,
                height_in_pixels: 0,
            },
            temporary: true,
        },
        ServerToBrokerMsg::SignalChild(ChildSignal::Hup),
        ServerToBrokerMsg::SignalChild(ChildSignal::Int),
        ServerToBrokerMsg::SignalChild(ChildSignal::Kill),
        ServerToBrokerMsg::Terminate,
        ServerToBrokerMsg::Resume {
            pane_token: "abc123".to_owned(),
            received: 123_456,
            owner: Some("owner".to_owned()),
        },
        ServerToBrokerMsg::CheckHolder {
            pane_token: "abc123".to_owned(),
        },
        ServerToBrokerMsg::Pong,
        ServerToBrokerMsg::OpenQuestion {
            pane_token: "abc123".to_owned(),
            question: sample_question(),
        },
        ServerToBrokerMsg::OpenQuestion {
            pane_token: "abc123".to_owned(),
            question: sample_permission(),
        },
        ServerToBrokerMsg::AnswerQuestion {
            token: "question".to_owned(),
            answer: serde_json::json!({"q":{"choices":["Blue"],"text":null}}),
        },
        ServerToBrokerMsg::Release,
        ServerToBrokerMsg::ListPanes,
    ]
}

fn broker_messages() -> Vec<BrokerToServerMsg> {
    vec![
        BrokerToServerMsg::HelloAck {
            windows_input: false,
            questions: false,
            permissions: false,
            protocol_version: REMOTE_PROTOCOL_VERSION,
            yinz_version: yinz_runtime::consts::VERSION.to_owned(),
            checks_holders: true,
        },
        BrokerToServerMsg::Ping,
        BrokerToServerMsg::HolderChecked {
            holder: HolderCheck::CannotAsk,
        },
        BrokerToServerMsg::QuestionReply { refused: None },
        BrokerToServerMsg::QuestionOffered {
            question: sample_question(),
        },
        BrokerToServerMsg::QuestionOffered {
            question: sample_permission(),
        },
        BrokerToServerMsg::QuestionsCurrent,
        BrokerToServerMsg::QuestionClosed {
            token: "question".to_owned(),
        },
        BrokerToServerMsg::QuestionAnswered {
            token: "question".to_owned(),
            delivered: true,
        },
        BrokerToServerMsg::Spawned {
            pane_token: "abc123".to_owned(),
        },
        BrokerToServerMsg::Resumed {
            at_least: false,
            dropped: 0,
        },
        BrokerToServerMsg::Resumed {
            at_least: false,
            dropped: 4096,
        },
        BrokerToServerMsg::OutputGap { dropped: 4096 },
        BrokerToServerMsg::ResumeRefused {
            kind: ResumeRefusal::Unknown,
            reason: "no such pane".to_owned(),
        },
        BrokerToServerMsg::ResumeRefused {
            kind: ResumeRefusal::AlreadyAttached,
            reason: "another server still holds this pane".to_owned(),
        },
        BrokerToServerMsg::ResumeRefused {
            kind: ResumeRefusal::AdoptedElsewhere,
            reason: "another server has adopted this pane".to_owned(),
        },
        BrokerToServerMsg::SpawnFailed {
            kind: SpawnFailureKind::CommandNotFound,
            message: "no such command".to_owned(),
        },
        BrokerToServerMsg::ChildExited { status: Some(130) },
        BrokerToServerMsg::ChildExited { status: None },
        BrokerToServerMsg::StatusReport {
            resolved_theme: None,
            detected_theme: None,
            child_group_terminated: false,
            cwd: Some("/home/me/work".to_owned()),
            shell_argv: Some(vec!["/bin/zsh".to_owned()]),
            foreground_argv: Some(vec!["claude".to_owned(), "--resume".to_owned()]),
        },
        BrokerToServerMsg::StatusReport {
            resolved_theme: None,
            detected_theme: None,
            child_group_terminated: false,
            cwd: None,
            shell_argv: None,
            foreground_argv: None,
        },
        BrokerToServerMsg::Released,
        BrokerToServerMsg::PaneList {
            entries: vec![],
            incomplete: false,
        },
        BrokerToServerMsg::PaneList {
            incomplete: true,
            entries: vec![
                RemotePaneEntry {
                    pane_token: "abc123".to_owned(),
                    command: "/bin/zsh".to_owned(),
                    argv: Some(vec!["/bin/zsh".to_owned()]),
                    attached: true,
                    unattached_secs: None,
                },
                RemotePaneEntry {
                    pane_token: "def456".to_owned(),
                    command: "cargo watch -x test".to_owned(),
                    argv: None,
                    attached: false,
                    unattached_secs: Some(1_800),
                },
            ],
        },
    ]
}

#[test]
fn control_messages_round_trip_in_both_directions() {
    for msg in server_messages() {
        let mut buf: Vec<u8> = Vec::new();
        write_control(&mut buf, &msg).expect("write failed");
        let frame = read_frame(&mut Cursor::new(buf))
            .expect("read failed")
            .expect("unexpected EOF");
        let got: ServerToBrokerMsg = frame.decode_control().expect("decode failed");
        assert_eq!(got, msg);
    }
    for msg in broker_messages() {
        let mut buf: Vec<u8> = Vec::new();
        write_control(&mut buf, &msg).expect("write failed");
        let frame = read_frame(&mut Cursor::new(buf))
            .expect("read failed")
            .expect("unexpected EOF");
        let got: BrokerToServerMsg = frame.decode_control().expect("decode failed");
        assert_eq!(got, msg);
    }
}

#[test]
fn pane_list_argv_is_compatible_with_legacy_readers_and_writers() {
    #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    struct LegacyEntry {
        pane_token: String,
        command: String,
        attached: bool,
        unattached_secs: Option<u64>,
    }
    #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    enum LegacyMessage {
        PaneList { entries: Vec<LegacyEntry> },
    }
    let legacy = LegacyMessage::PaneList {
        entries: vec![LegacyEntry {
            pane_token: "abc123".to_owned(),
            command: "display text".to_owned(),
            attached: false,
            unattached_secs: Some(90),
        }],
    };
    let mut bytes = vec![];
    write_control(&mut bytes, &legacy).unwrap();
    let decoded: BrokerToServerMsg = read_frame(&mut Cursor::new(bytes))
        .unwrap()
        .unwrap()
        .decode_control()
        .unwrap();
    let BrokerToServerMsg::PaneList {
        mut entries,
        incomplete: false,
    } = decoded
    else {
        panic!("expected a pane list")
    };
    assert_eq!(entries[0].argv, None);
    assert!(serde_json::to_value(&entries[0])
        .unwrap()
        .get("argv")
        .is_none());
    entries[0].argv = Some(vec![
        "/my shell".to_owned(),
        "".to_owned(),
        "one two".to_owned(),
    ]);
    let message = BrokerToServerMsg::PaneList {
        entries,
        incomplete: true,
    };
    let mut bytes = vec![];
    write_control(&mut bytes, &message).unwrap();
    let frame = read_frame(&mut Cursor::new(bytes)).unwrap().unwrap();
    assert_eq!(frame.decode_control::<LegacyMessage>().unwrap(), legacy);
    assert_eq!(
        frame.decode_control::<BrokerToServerMsg>().unwrap(),
        message
    );
    assert_eq!(REMOTE_PROTOCOL_VERSION, 9);
}

/// The kind byte is the whole reason pty bytes can stay raw. If output were ever
/// read back as input — or either as a control body — a pane's keystrokes and
/// its output would cross, so pin the discrimination rather than trusting it.
#[test]
fn a_frames_kind_survives_the_round_trip() {
    let payload = b"\x1b[31mred\x1b[0m \xff\xfe not utf-8".to_vec();
    let mut buf: Vec<u8> = Vec::new();
    write_output(&mut buf, &payload).expect("write failed");
    write_input(&mut buf, &payload).expect("write failed");
    write_control(&mut buf, &ServerToBrokerMsg::Terminate).expect("write failed");

    let mut cursor = Cursor::new(buf);
    let read = |cursor: &mut Cursor<Vec<u8>>| {
        read_frame(cursor)
            .expect("read failed")
            .expect("unexpected EOF")
    };
    assert_eq!(read(&mut cursor), Frame::Output(payload.clone()));
    assert_eq!(read(&mut cursor), Frame::Input(payload));
    assert!(matches!(read(&mut cursor), Frame::Control(_)));
    assert!(
        read_frame(&mut cursor).expect("read failed").is_none(),
        "expected a clean EOF after the last frame"
    );
}

/// Pty output is arbitrary bytes — half-written UTF-8, raw escape sequences, and
/// embedded NULs — so the framing must be byte-transparent for anything at all.
#[hegel::test]
fn any_byte_payload_survives_the_frame_round_trip(tc: hegel::TestCase) {
    let payload = tc.draw(generators::binary().max_size(4096));
    let mut buf: Vec<u8> = Vec::new();
    write_output(&mut buf, &payload).expect("write failed");

    let mut cursor = Cursor::new(buf);
    let mut got: Vec<u8> = Vec::new();
    while let Some(frame) = read_frame(&mut cursor).expect("read failed") {
        match frame {
            Frame::Output(bytes) => got.extend_from_slice(&bytes),
            other => panic!("expected an output frame, got {other:?}"),
        }
    }
    assert_eq!(got, payload, "payload did not survive framing");
}

/// A frame is a natural read rather than a coalesced batch, so anything larger
/// than one read's worth is split rather than refused.
#[test]
fn an_oversized_payload_is_split_rather_than_refused() {
    let payload = vec![b'x'; MAX_STREAM_PAYLOAD * 2 + 7];
    let mut buf: Vec<u8> = Vec::new();
    write_output(&mut buf, &payload).expect("write failed");

    let mut cursor = Cursor::new(buf);
    let mut frames = 0;
    let mut got: Vec<u8> = Vec::new();
    while let Some(frame) = read_frame(&mut cursor).expect("read failed") {
        match frame {
            Frame::Output(bytes) => {
                assert!(
                    bytes.len() <= MAX_STREAM_PAYLOAD,
                    "a frame carried {} bytes, over the {MAX_STREAM_PAYLOAD} cap",
                    bytes.len()
                );
                got.extend_from_slice(&bytes);
                frames += 1;
            },
            other => panic!("expected an output frame, got {other:?}"),
        }
    }
    assert_eq!(frames, 3);
    assert_eq!(got, payload);
}

/// The reader must not trust a length it has not read, or a hostile or corrupt
/// peer allocates whatever it likes on this side.
#[test]
fn a_frame_claiming_an_absurd_length_is_refused() {
    let mut buf = (MAX_FRAME_LEN + 1).to_le_bytes().to_vec();
    buf.push(KIND_OUTPUT);
    assert!(read_frame(&mut Cursor::new(buf)).is_err());
}

#[test]
fn a_frame_with_no_kind_byte_is_refused() {
    let buf = 0u32.to_le_bytes().to_vec();
    assert!(read_frame(&mut Cursor::new(buf)).is_err());
}

/// An unknown kind is a version skew or a corrupt stream. Either way it must be
/// an error rather than a frame silently dropped or guessed at.
#[test]
fn an_unknown_frame_kind_is_refused() {
    let mut buf = 2u32.to_le_bytes().to_vec();
    buf.push(0x7f);
    buf.push(b'!');
    assert!(read_frame(&mut Cursor::new(buf)).is_err());
}

/// A stream frame carries no JSON, so asking for a control body must fail rather
/// than parse whatever the pty happened to print.
#[test]
fn a_stream_frame_is_not_mistaken_for_a_control_body() {
    let frame = Frame::Output(b"{\"Terminate\":null}".to_vec());
    assert!(frame.decode_control::<ServerToBrokerMsg>().is_err());
}

#[test]
fn a_clean_eof_at_a_frame_boundary_is_not_an_error() {
    let buf: Vec<u8> = Vec::new();
    assert!(read_frame(&mut Cursor::new(buf))
        .expect("a clean EOF is not an error")
        .is_none());
}

/// Frames arrive over ssh, so a read returning less than a whole frame is the
/// normal case rather than an edge case.
#[test]
fn frames_read_back_the_same_through_a_one_byte_at_a_time_reader() {
    struct OneByteAtATime<R: std::io::Read>(R);
    impl<R: std::io::Read> std::io::Read for OneByteAtATime<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            self.0.read(&mut buf[..1])
        }
    }

    let mut buf: Vec<u8> = Vec::new();
    write_control(&mut buf, &ServerToBrokerMsg::Terminate).expect("write failed");
    write_output(&mut buf, b"hello").expect("write failed");

    let mut reader = OneByteAtATime(Cursor::new(buf));
    let frame = read_frame(&mut reader)
        .expect("read failed")
        .expect("unexpected EOF");
    let got: ServerToBrokerMsg = frame.decode_control().expect("decode failed");
    assert_eq!(got, ServerToBrokerMsg::Terminate);
    assert_eq!(
        read_frame(&mut reader)
            .expect("read failed")
            .expect("unexpected EOF"),
        Frame::Output(b"hello".to_vec())
    );
}

#[test]
fn spawn_json_is_compatible_with_legacy_editor_fallback() {
    // The removed field was optional without an explicit serde default.
    #[derive(serde::Deserialize)]
    enum LegacyMessage {
        Spawn {
            cmd: RunCommand,
            failover_cmd: Option<RunCommand>,
        },
    }

    let message = ServerToBrokerMsg::Spawn {
        cmd: sample_run_command(),
        initial_size: None,
        env: vec![],
        terminal_id: 7,
        owner: None,
    };
    let json = serde_json::to_value(&message).unwrap();
    assert!(json["Spawn"].get("failover_cmd").is_none());
    let LegacyMessage::Spawn { cmd, failover_cmd } = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(cmd, sample_run_command());
    assert!(failover_cmd.is_none());

    for fallback in [
        None,
        Some(serde_json::Value::Null),
        Some(serde_json::to_value(sample_run_command()).unwrap()),
    ] {
        let mut incoming = json.clone();
        if let Some(fallback) = fallback {
            incoming["Spawn"]["failover_cmd"] = fallback;
        }
        let mut frame = Vec::new();
        write_control(&mut frame, &incoming).unwrap();
        let decoded: ServerToBrokerMsg = read_frame(&mut Cursor::new(frame))
            .unwrap()
            .unwrap()
            .decode_control()
            .unwrap();
        assert_eq!(decoded, message);
    }
}

/// The cross-platform guard, pinned rather than left to review.
///
/// `WireTermios` ships raw termios flag words and control characters by index,
/// and those constants differ between Linux and the BSDs. Sending one across a
/// machine boundary would not fail loudly — it would set a plausible-looking
/// garbage terminal mode — so a `Spawn` that grew a termios field back would be
/// a silent, and very confusing, bug.
#[test]
fn a_remote_spawn_carries_no_termios() {
    let spawn = ServerToBrokerMsg::Spawn {
        cmd: sample_run_command(),
        initial_size: None,
        env: vec![],
        terminal_id: 0,
        owner: None,
    };
    let encoded = serde_json::to_string(&spawn).expect("encode failed");
    assert!(
        !encoded.to_lowercase().contains("termios"),
        "a remote Spawn must not carry platform-shaped termios data, got {encoded}"
    );
}

/// The two protocols version independently on purpose: a supervisor outlives the
/// server that spawned it, so bumping `PROTOCOL_VERSION` orphans running panes,
/// while a broker is reached by ssh-ing to a binary that either matches or does
/// not. Tying them together would make every remote-protocol tweak cost a pane.
#[test]
fn the_remote_protocol_versions_independently_of_the_supervisor_protocol() {
    // v2: a Spawn may carry no command, meaning "this machine's login shell".
    // v3: Release/Released, so a pane can be handed to another server rather
    // than only picked back up by the one that lost it, and ListPanes, so one
    // stranded by a failed handoff can be found again.
    // v4: `Spawn` carries a `PaneTarget` instead of a loose host field.
    // v5: `AgentReport`, a hook's event relayed on the pane's channel.
    // v6: `GetGitProbe` selects a directory independently of the process cwd.
    // v7: refresh tokens correlate requests with completed probes.
    // v8: OutputGap reports losses incurred during catch-up.
    // v9: Detected palettes and palette retention on the execution host.
    assert_eq!(
        REMOTE_PROTOCOL_VERSION, 9,
        "bumping this is cheap; make sure it is deliberate"
    );
    assert_eq!(
        crate::pty_host::protocol::PROTOCOL_VERSION,
        2,
        "the supervisor protocol must not be dragged along by a remote change"
    );
}

/// What crosses is the terminal, not the filesystem. A `PATH` or a `HOME` from
/// the asking machine names directories that do not exist on the far one, so the
/// far side recomputes those from its own passwd entry instead.
#[test]
fn a_remote_spawn_carries_the_asking_sides_terminal_but_not_its_filesystem() {
    let spawn = ServerToBrokerMsg::Spawn {
        cmd: sample_run_command(),
        initial_size: None,
        env: crate::pty_host::remote::env::select_carried(
            [
                ("TERM", "xterm-256color"),
                ("PATH", "/home/me/.local/bin"),
                ("HOME", "/home/me"),
                ("SSH_AUTH_SOCK", "/tmp/agent"),
            ]
            .into_iter()
            .map(|(name, value)| (name.into(), value.into())),
        ),
        terminal_id: 3,
        owner: None,
    };
    let encoded = serde_json::to_string(&spawn).expect("encode failed");

    assert!(encoded.contains("xterm-256color"));
    for absent in ["/home/me", "SSH_AUTH_SOCK"] {
        assert!(
            !encoded.contains(absent),
            "a remote Spawn must not carry {absent}, got {encoded}"
        );
    }
}

#[test]
fn legacy_spawn_frame_preserves_numeric_ids() {
    let payload = br#"{"Spawn":{"cmd":{"command":"/bin/sh","args":[],"cwd":null,"hold_on_close":false,"hold_on_start":false,"originating_plugin":{"plugin_id":4294967295,"client_id":65535,"context":{}},"use_terminal_title":false,"target":"Local","remote_default_shell":false},"failover_cmd":null,"initial_size":null,"env":[],"terminal_id":0}}"#;
    let mut frame = (payload.len() as u32 + 1).to_le_bytes().to_vec();
    frame.push(KIND_CONTROL);
    frame.extend_from_slice(payload);
    let Frame::Control(body) = read_frame(&mut Cursor::new(&frame)).unwrap().unwrap() else {
        panic!("expected a control frame");
    };
    let message: ServerToBrokerMsg = serde_json::from_slice(&body).unwrap();
    assert!(matches!(
        message,
        ServerToBrokerMsg::Spawn { terminal_id: 0, .. }
    ));
    let mut encoded = Vec::new();
    write_control(&mut encoded, &message).unwrap();
    let Frame::Control(body) = read_frame(&mut Cursor::new(encoded)).unwrap().unwrap() else {
        panic!("expected a control frame");
    };
    let mut expected: serde_json::Value = serde_json::from_slice(payload).unwrap();
    expected["Spawn"]
        .as_object_mut()
        .unwrap()
        .remove("failover_cmd");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
        expected
    );
}

/// The messages of the release that introduced v9, which has neither owners nor holder checks.
/// Both ends of a connection may still be running it.
mod first_v9_release {
    use super::*;
    use serde_json::{json, Value};

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    enum OldServerToBrokerMsg {
        Resize(WireWinsize),
        Spawn {
            cmd: RunCommand,
            initial_size: Option<WireWinsize>,
            env: Vec<(String, String)>,
            terminal_id: u32,
        },
        Resume {
            pane_token: String,
            received: u64,
        },
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    enum OldBrokerToServerMsg {
        HelloAck {
            protocol_version: u32,
            yinz_version: String,
        },
    }

    fn cross<T: serde::de::DeserializeOwned>(message: &impl Serialize) -> T {
        let mut wire = Vec::new();
        write_control(&mut wire, message).unwrap();
        read_frame(&mut Cursor::new(wire))
            .unwrap()
            .unwrap()
            .decode_control()
            .unwrap()
    }

    #[test]
    fn a_redraw_is_an_ordinary_resize_to_an_older_broker() {
        let size = WireWinsize {
            cols: 79,
            rows: 24,
            width_in_pixels: 640,
            height_in_pixels: 480,
        };
        let old = OldServerToBrokerMsg::Resize(size);
        assert_eq!(
            cross::<OldServerToBrokerMsg>(&ServerToBrokerMsg::Resize {
                size,
                temporary: true
            }),
            old
        );
        assert_eq!(
            cross::<ServerToBrokerMsg>(&old),
            ServerToBrokerMsg::Resize {
                size,
                temporary: false
            }
        );
    }

    #[test]
    fn its_requests_are_understood_and_name_no_owner() {
        assert_eq!(
            cross::<ServerToBrokerMsg>(&OldServerToBrokerMsg::Resume {
                pane_token: "token".to_owned(),
                received: 7,
            }),
            ServerToBrokerMsg::Resume {
                pane_token: "token".to_owned(),
                received: 7,
                owner: None,
            }
        );
        let spawn: ServerToBrokerMsg = cross(&OldServerToBrokerMsg::Spawn {
            cmd: sample_run_command(),
            initial_size: None,
            env: vec![],
            terminal_id: 7,
        });
        assert!(matches!(
            spawn,
            ServerToBrokerMsg::Spawn { owner: None, .. }
        ));
    }

    #[test]
    fn it_understands_requests_that_name_an_owner() {
        assert_eq!(
            cross::<OldServerToBrokerMsg>(&ServerToBrokerMsg::Resume {
                pane_token: "token".to_owned(),
                received: 7,
                owner: Some("owner".to_owned()),
            }),
            OldServerToBrokerMsg::Resume {
                pane_token: "token".to_owned(),
                received: 7,
            }
        );
        assert!(matches!(
            cross(&ServerToBrokerMsg::Spawn {
                cmd: sample_run_command(),
                initial_size: None,
                env: vec![],
                terminal_id: 7,
                owner: Some("owner".to_owned()),
            }),
            OldServerToBrokerMsg::Spawn { terminal_id: 7, .. }
        ));
    }

    #[test]
    fn a_hello_ack_works_both_ways_and_announces_holder_checks_only_from_here() {
        let old = OldBrokerToServerMsg::HelloAck {
            protocol_version: 9,
            yinz_version: "old".to_owned(),
        };
        assert_eq!(
            cross::<BrokerToServerMsg>(&old),
            BrokerToServerMsg::HelloAck {
                windows_input: false,
                questions: false,
                permissions: false,
                protocol_version: 9,
                yinz_version: "old".to_owned(),
                checks_holders: false,
            }
        );
        let new = BrokerToServerMsg::HelloAck {
            windows_input: false,
            questions: false,
            permissions: false,
            protocol_version: 9,
            yinz_version: "old".to_owned(),
            checks_holders: true,
        };
        assert_eq!(cross::<OldBrokerToServerMsg>(&new), old);
        assert_eq!(
            cross::<Value>(&new)["HelloAck"]["checks_holders"],
            json!(true)
        );
    }
}

/// v0.1.2 and v0.1.3 speak the same protocol version. They end a pane at a message they do not
/// know, and ignore a field.
#[test]
fn what_is_new_is_left_out_unless_it_says_something() {
    let hello = |windows_input| {
        serde_json::to_value(ServerToBrokerMsg::Hello {
            protocol_version: REMOTE_PROTOCOL_VERSION,
            yinz_version: "0.1.3".to_owned(),
            windows_input,
            questions: windows_input,
            permissions: windows_input,
        })
        .unwrap()
    };
    assert_eq!(hello(true)["Hello"]["windows_input"], true);
    let old = hello(false);
    assert!(old["Hello"].get("windows_input").is_none(), "{old}");
    assert!(old["Hello"].get("questions").is_none(), "{old}");
    assert!(old["Hello"].get("permissions").is_none(), "{old}");
    let question = serde_json::to_value(sample_question()).unwrap();
    assert!(question.get("permission").is_none(), "{question}");
    assert!(matches!(
        serde_json::from_value(old).unwrap(),
        ServerToBrokerMsg::Hello {
            windows_input: false,
            questions: false,
            permissions: false,
            ..
        }
    ));

    let old = serde_json::json!({"Resumed": {"dropped": 7}});
    let resumed = BrokerToServerMsg::Resumed {
        dropped: 7,
        at_least: false,
    };
    assert_eq!(serde_json::to_value(&resumed).unwrap(), old);
    assert_eq!(
        serde_json::from_value::<BrokerToServerMsg>(old).unwrap(),
        resumed
    );
}
