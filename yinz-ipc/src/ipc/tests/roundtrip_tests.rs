use super::test_framework::*;
use crate::ipc::{
    ClientToServerMsg, ColorRegister, ExitReason, PixelDimensions, ServerToClientMsg,
};
use prost::Message;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use strum::VariantNames;
use yinz_types::command::PaneTarget;
use yinz_types::data::ClientId;
use yinz_types::geometry::{PercentOrFixed, SplitDirection, SplitSize};
use yinz_types::input::cli_assets::CliAssets;
use yinz_types::internal_ids::ProcessId;
use yinz_types::internal_ids::SupervisorId;
use yinz_types::internal_ids::TabId;
use yinz_types::internal_ids::TabNumber;
use yinz_types::keys::{BareKey, KeyModifier, KeyWithModifier};
use yinz_types::mouse::{MouseEvent, MouseEventType};

use yinz_types::pane_size::{Size, SizeInPixels};
use yinz_types::position::Position;
use yinz_types::style::HostTerminalThemeMode;
use yinz_types::{
    agent::{AgentInfo, AgentSource, AgentState},
    geometry::{Direction, FloatingPaneCoordinates, Resize},
};
use {
    yinz_types::data::CommandOrPlugin, yinz_types::data::InputMode, yinz_types::data::LayoutInfo,
    yinz_types::data::LayoutMetadata, yinz_types::data::NewPanePlacement,
    yinz_types::data::OriginatingPlugin, yinz_types::data::PaneId, yinz_types::data::PluginTag,
    yinz_types::data::RemotePaneHandoff, yinz_types::data::SessionConnection,
    yinz_types::data::UnblockCondition, yinz_types::data::WarpPlacement,
    yinz_types::data::WarpedPane, yinz_types::data::WarpedTab,
};
use {
    yinz_types::input::actions::Action, yinz_types::input::actions::SearchDirection,
    yinz_types::input::actions::SearchOption,
};
use {
    yinz_types::input::command::OpenFilePayload, yinz_types::input::command::RunCommand,
    yinz_types::input::command::RunCommandAction,
};
use {
    yinz_types::input::layout::FloatingPaneLayout, yinz_types::input::layout::LayoutConstraint,
    yinz_types::input::layout::PluginAlias, yinz_types::input::layout::PluginUserConfiguration,
    yinz_types::input::layout::Run, yinz_types::input::layout::RunPlugin,
    yinz_types::input::layout::RunPluginLocation, yinz_types::input::layout::RunPluginOrAlias,
    yinz_types::input::layout::TiledPaneLayout,
};
use {
    yinz_types::input::options::Clipboard, yinz_types::input::options::HostNotificationProtocol,
    yinz_types::input::options::NestedSessionHandling,
    yinz_types::input::options::NotificationPosition, yinz_types::input::options::OnForceClose,
    yinz_types::input::options::Options, yinz_types::input::options::PaneFrameStyle,
};

const ROUNDTRIP_TEST_STACK_SIZE: usize = 32 * 1024 * 1024;

#[test]
fn native_handoff_capabilities_roundtrip_and_default_off() {
    use crate::client_server_contract::client_server_contract::CliAssets as ProtoCliAssets;

    for (checked_native_layout, retains_source_on_switch) in
        [(true, false), (false, true), (true, true)]
    {
        let assets = CliAssets {
            checked_native_layout,
            retains_source_on_switch,
            defer_cli_switch: true,
            ..Default::default()
        };
        let wire = ProtoCliAssets::from(assets.clone()).encode_to_vec();
        assert_eq!(
            CliAssets::try_from(ProtoCliAssets::decode(wire.as_slice()).unwrap()).unwrap(),
            assets
        );
    }
    let legacy = ProtoCliAssets::from(CliAssets::default()).encode_to_vec();
    assert!(!legacy
        .windows(2)
        .any(|tag| matches!(tag, [0xb8, 1] | [0xc0, 1])));
    let decoded = CliAssets::try_from(ProtoCliAssets::decode(legacy.as_slice()).unwrap()).unwrap();
    assert!(!decoded.checked_native_layout);
    assert!(!decoded.retains_source_on_switch);
    assert!(!decoded.defer_cli_switch);
    let mut json = serde_json::to_value(decoded).unwrap();
    let fields = json.as_object_mut().unwrap();
    fields.remove("checked_native_layout");
    fields.remove("retains_source_on_switch");
    fields.remove("defer_cli_switch");
    let legacy: CliAssets = serde_json::from_value(json).unwrap();
    assert!(!legacy.checked_native_layout);
    assert!(!legacy.retains_source_on_switch);
    assert!(!legacy.defer_cli_switch);
}

#[test]
fn parked_focus_keeps_legacy_focus_loss_and_rejects_contradictory_reports() {
    use crate::client_server_contract::client_server_contract as wire;
    use wire::client_to_server_msg::Message::HostTerminalFocusChanged;

    for (focused, shown) in [(true, false), (false, true)] {
        let mut packet =
            wire::ClientToServerMsg::try_from(ClientToServerMsg::HostTerminalParked).unwrap();
        let Some(HostTerminalFocusChanged(report)) = packet.message.as_mut() else {
            panic!("older servers must see a focus report")
        };
        assert!(!report.focused && report.parked && !report.shown);
        report.focused = focused;
        report.shown = shown;
        assert!(ClientToServerMsg::try_from(packet).is_err());
    }
    let old = wire::HostTerminalFocusChangedMsg::decode(&b""[..]).unwrap();
    assert!(!old.focused && !old.parked && !old.shown);
}

#[test]
fn client_ids_preserve_detach_bytes() {
    use crate::client_server_contract::client_server_contract::ClientToServerMsg as ProtoClientToServerMsg;
    use prost::Message;

    let bytes = [0x0a, 0x08, 0x0a, 0x06, 0x00, 0xff, 0xff, 0xff, 0xff, 0x0f];
    let proto = ProtoClientToServerMsg::decode(bytes.as_slice()).unwrap();
    let message = ClientToServerMsg::try_from(proto).unwrap();
    assert_eq!(
        message,
        ClientToServerMsg::DetachSession {
            client_ids: vec![ClientId::new(0), ClientId::new(u32::MAX)],
        }
    );
    assert_eq!(
        ProtoClientToServerMsg::try_from(message)
            .unwrap()
            .encode_to_vec(),
        bytes
    );
}

#[test]
fn server_client_contract() {
    std::thread::Builder::new()
        .stack_size(ROUNDTRIP_TEST_STACK_SIZE)
        .spawn(|| {
            test_client_messages();
            pane_grid_reports_and_mouse_roundtrip();
            compact_pane_text_size_round_trips_and_rejects_unknown_choices();
            a_mouse_offset_is_one_more_field_of_the_action_an_older_server_reads();
            pixel_motion_and_its_mouse_request_round_trip();
            test_server_messages();
            test_native_update_messages();

            // Coverage is asserted inside the same thread, and after both halves have run, so it
            // sees every invocation regardless of the order the test harness picks. The
            // invocations below are hand-written values; without this, adding a variant to
            // either enum and forgetting to test it is silent.
            for marker in [
                ClientToServerMsg::RetiredPlugin("legacy plugin".into()),
                ClientToServerMsg::RetiredArrangePanesByProject,
                ClientToServerMsg::RefusedNativeUpdate,
            ] {
                let variant = <&'static str as From<&ClientToServerMsg>>::from(&marker);
                assert!(
                    crate::ipc::ProtoClientToServerMsg::try_from(marker).is_err(),
                    "the {variant} marker is receive-only"
                );
                record_covered(Which::Client, variant);
            }
            let uncovered = uncovered_variants(Which::Client, ClientToServerMsg::VARIANTS);
            assert!(
                uncovered.is_empty(),
                "no test_client_roundtrip! invocation builds these ClientToServerMsg variants, \
                 so their protobuf conversion is untested: {uncovered:?}"
            );
            let uncovered = uncovered_variants(Which::Server, ServerToClientMsg::VARIANTS);
            assert!(
                uncovered.is_empty(),
                "no test_server_roundtrip! invocation builds these ServerToClientMsg variants, \
                 so their protobuf conversion is untested: {uncovered:?}"
            );
        })
        .expect("failed to spawn roundtrip test thread")
        .join()
        .expect("roundtrip test thread panicked");
}

fn test_native_update_messages() {
    use yinz_types::{
        internal_ids::TerminalId,
        session_update::ServerIdentity,
        update_client::{
            NativeBaselineHeader, NativeClaim, NativeControl, NativeControlKind, NativeGrant,
            NativeMeasurement, NativeProjectionRefusal, NativeProjectionRefusalReason,
            NATIVE_RESUME_REVISION,
        },
    };

    let grant = NativeGrant {
        revision: NATIVE_RESUME_REVISION,
        operation: "8a2328e7-6ecc-4ecb-9534-31228ac5a5ad".into(),
        source_client: ClientId::new(7),
        claim: NativeClaim {
            attempt: "80b18ee3-2902-4134-98a2-80989dba2280".parse().unwrap(),
            generation: 2,
            destination: ServerIdentity {
                server_pid: 101,
                server_instance: "destination".into(),
            },
        },
    };
    let measurement = NativeMeasurement {
        revision: 3,
        cols: 80,
        rows: 24,
        window_pixels: Some([800, 480]),
        cell_pixels: Some([10, 20]),
    };
    let baseline = NativeBaselineHeader {
        grant: grant.clone(),
        measurement,
        sequence: 4,
        receipt: "7fd3af5d-e624-4b43-98ae-0f39c2f0d92c".parse().unwrap(),
        tab: TabId::new(8),
        pane: PaneId::Terminal(TerminalId::new(1)),
    };
    for control in [
        NativeControlKind::Measure(measurement),
        NativeControlKind::Ack {
            measurement: measurement.revision,
            sequence: baseline.sequence,
            receipt: baseline.receipt,
        },
        NativeControlKind::Cancel,
    ] {
        test_client_roundtrip!(ClientToServerMsg::NativeUpdateControl(NativeControl {
            grant: grant.clone(),
            control,
        }));
    }
    test_server_roundtrip!(ServerToClientMsg::NativeUpdateGrant(grant.clone()));
    for transition in [
        yinz_types::update_client::NativeTransition::Consume,
        yinz_types::update_client::NativeTransition::Activate,
    ] {
        test_client_roundtrip!(ClientToServerMsg::NativeTransition(
            yinz_types::update_client::NativeTransitionRequest {
                grant: grant.clone(),
                transition,
            }
        ));
        for result in [
            Ok(()),
            Err(yinz_types::update_client::NativeTransitionRefusal::Retired),
            Err(yinz_types::update_client::NativeTransitionRefusal::Superseded),
        ] {
            test_server_roundtrip!(ServerToClientMsg::NativeTransitionDecision(
                yinz_types::update_client::NativeTransitionDecision { transition, result }
            ));
        }
    }
    test_server_roundtrip!(ServerToClientMsg::NativeUpdateBaseline {
        header: baseline,
        frame: vec![0, 1, 255],
    });
    test_server_roundtrip!(ServerToClientMsg::NativeUpdateProjectionRefused(
        NativeProjectionRefusal {
            grant,
            measurement: measurement.revision,
            reason: NativeProjectionRefusalReason::PaneTextUnavailable,
        }
    ));
}

/// `yinz plugin -- file:keys.scm` is parsed in the client and loaded in the server, so the name
/// as the user wrote it has to survive this hop - without it the server can only look for
/// `$cwd/keys.scm`, and the user's plugin folder is never searched.
///
/// Asserted on the field rather than through `test_client_roundtrip!`, because `RunPlugin`'s
/// `PartialEq` deliberately ignores `relative_path`: a whole-message comparison would pass just
/// as happily with the field dropped.
#[test]
fn git_plugins_survive_the_client_server_wire() {
    use crate::client_server_contract::client_server_contract::RunPluginLocationData;
    let original = RunPluginLocation::Git(yinz_types::input::git_plugin::GitPlugin {
        repo: "https://example.com/plugin.git".into(),
        entrypoint: "src/plugin.kdl".into(),
        revision: Some(yinz_types::input::git_plugin::GitRevision::Branch(
            "main".into(),
        )),
    });
    let protobuf: RunPluginLocationData = original.clone().into();
    assert_eq!(RunPluginLocation::try_from(protobuf).unwrap(), original);
}

#[test]
fn a_relative_plugin_path_survives_the_client_server_contract() {
    use crate::client_server_contract::client_server_contract::RunPlugin as ProtoRunPlugin;

    let original = RunPlugin {
        location: RunPluginLocation::File(PathBuf::from("/somewhere/keys.scm")),
        relative_path: Some(PathBuf::from("keys.scm")),
        declared_path: Some(PathBuf::from("/somewhere/current.scm")),
        ..Default::default()
    };
    let protobuf: ProtoRunPlugin = original.clone().into();
    let decoded: RunPlugin = protobuf.try_into().expect("decode");

    assert_eq!(decoded.relative_path, original.relative_path);
    assert_eq!(decoded.declared_path, original.declared_path);
}

#[test]
fn a_remote_handoff_without_a_command_arrives_as_no_remote_pane() {
    // Fail closed. A handoff with no command is not a handoff: the adopting
    // session would hold a running process it could not name, re-run on the
    // right machine, or title. Dropping the whole `remote` makes the adoption
    // fail with "no supervisor" and the warp roll back, which is recoverable;
    // arriving half there is not.
    use crate::client_server_contract::client_server_contract::{
        action::ActionType, Action as ProtoAction, AdoptPaneAction as ProtoAdoptPaneAction,
        RemotePaneHandoff as ProtoRemotePaneHandoff, WarpPlacement as ProtoWarpPlacement,
    };

    let adopt_pane = |cmd| ProtoAction {
        action_type: Some(ActionType::AdoptPane(ProtoAdoptPaneAction {
            metadata_json: None,
            terminal_state: None,
            launch_model: None,
            launch_effort: None,
            agent_tracking_json: None,
            agent_theme_json: None,
            bracketed_paste: false,
            agent_input: None,
            held: None,
            group: None,
            host_id: String::new(),
            control_socket: String::new(),
            title: None,
            caption: None,
            contents: None,
            borderless: false,
            placement: ProtoWarpPlacement::NewTab as i32,
            remote: Some(ProtoRemotePaneHandoff {
                host: "build-box".to_owned(),
                pane_token: "d6a7b8c9e0f1".to_owned(),
                received: 4096,
                cmd,
            }),
            agent: None,
        })),
    };

    match Action::try_from(adopt_pane(None)) {
        Ok(Action::AdoptPane { payload, .. }) => assert_eq!(
            payload.remote, None,
            "a handoff with no command was let through half-built",
        ),
        other => panic!("expected an AdoptPane, got {other:?}"),
    }

    // The same message with a command keeps its handoff, so the assertion above
    // is about the missing command rather than about this shape never surviving.
    let cmd = Some(RunCommandAction {
        command: PathBuf::from("/usr/bin/cargo"),
        args: vec!["watch".to_owned()],
        target: PaneTarget::Ssh {
            host: "build-box".to_owned(),
        },
        ..Default::default()
    })
    .map(|cmd| cmd.into());
    match Action::try_from(adopt_pane(cmd)) {
        Ok(Action::AdoptPane { payload, .. }) => {
            let remote = payload.remote.expect("the handoff should have survived");
            assert_eq!(remote.host, "build-box");
            assert_eq!(remote.cmd.target.ssh_host(), Some("build-box"));
        },
        other => panic!("expected an AdoptPane, got {other:?}"),
    }
}

fn test_client_messages() {
    use yinz_types::{session_update, update_client};
    for result in [
        Ok(update_client::ClientReply::Pending),
        Ok(update_client::ClientReply::Participant(
            serde_json::json!({"installed": "v2", "ready": true}),
        )),
        Ok(update_client::ClientReply::Restarting),
        Ok(update_client::ClientReply::Resumed {
            operation: "operation".into(),
            source_client: ClientId::new(42),
        }),
        Err("publication failed".into()),
    ] {
        test_client_roundtrip!(ClientToServerMsg::UpdateReply(update_client::Reply {
            token: "reply-token".into(),
            result,
        }));
    }
    for command in [
        session_update::Command::Identity,
        session_update::Command::Status,
        session_update::Command::PrepareUpdate,
        session_update::Command::Start,
        session_update::Command::StartPrerelease,
        session_update::Command::StartSource,
        session_update::Command::ReleaseMigration {
            snapshot: "/tmp/session snapshot.json".into(),
            forward_agent_reports: true,
            destination_pane_metadata: true,
            destination_app_panes: true,
        },
        session_update::Command::TakeAgentReports,
        session_update::Command::ReplayAgentReports { reports: vec![] },
        session_update::Command::RestoreClients {
            clients: vec![session_update::Client {
                native_update: false,
                native_remote: false,
                id: ClientId::new(42),
                supports_update: true,
                supports_source_update: true,
                resumed: Some(("operation".into(), ClientId::new(7))),
                configuration: "default_mode \"locked\"\n".into(),
                themes: Some("themes {\n}\n".into()),
                mode: InputMode::Locked,
            }],
        },
        session_update::Command::Client {
            client: ClientId::new(42),
            request: update_client::Request {
                token: "nested-token".into(),
                request: update_client::ClientRequest::Restart {
                    native: None,
                    operation: "operation".into(),
                    source_client: ClientId::new(42),
                    executable: "/opt/yinz".into(),
                    target: SessionConnection {
                        name: Some("session".into()),
                        ..Default::default()
                    },
                },
            },
        },
    ] {
        test_client_roundtrip!(ClientToServerMsg::SessionUpdate(session_update::Request {
            token: "request-token".into(),
            operation: "operation".into(),
            command,
        }));
    }
    assert!(
        serde_json::from_value::<session_update::Command>(serde_json::json!("Cancel")).is_err()
    );
    use yinz_types::session_destination::*;
    test_client_roundtrip!(ClientToServerMsg::RequestRepaint);
    for result in [
        Ok(ClientReply::Pending),
        Ok(ClientReply::Ready),
        Ok(ClientReply::Complete),
        Err("unreachable host".into()),
        Ok(ClientReply::RemoteSessions {
            id: "listing".into(),
            host: "host-b".into(),
            entries: vec![Entry {
                destination: Destination::Remote("host-b".into()),
                name: Some("work".into()),
                status: "Running".into(),
                current: false,
                saved: false,
            }],
        }),
        Ok(ClientReply::Inventory(Inventory {
            current_machine: Destination::Remote("host-a".into()),
            entries: vec![Entry {
                destination: Destination::Local,
                name: Some("same".into()),
                status: "Running".into(),
                current: false,
                saved: false,
            }],
            bookmarks: vec![Bookmark {
                destination: Destination::Local,
                name: "same".into(),
                slot: 3,
            }],
            current_server_only: false,
            supports_remote_session_listing: false,
            supports_reserved_local_bookmark: false,
        })),
    ] {
        test_client_roundtrip!(ClientToServerMsg::SessionReply(Reply {
            token: "client-token".into(),
            result
        }));
    }
    use yinz_types::agent::control::AgentRequest;
    use {yinz_types::agent::report::AgentReport, yinz_types::agent::report::AgentReportState};
    let pane_id = PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7));
    for expected_session_id in [None, Some("conversation-7".to_owned())] {
        for request in [
            AgentRequest::Restart {
                pane_id,
                prompt: Some("Resolve conflicts".into()),
                session: yinz_types::agent::control::AgentRestartSession::Resume,
            },
            AgentRequest::Restart {
                pane_id,
                prompt: None,
                session: yinz_types::agent::control::AgentRestartSession::Fresh,
            },
            AgentRequest::List { project: None },
            AgentRequest::Status {
                pane_id,
                expected_session_id: expected_session_id.clone(),
            },
            AgentRequest::Spawn {
                placement: Default::default(),

                spec: yinz_types::agent::AgentSpawnSpec {
                    kind: Some("codex".into()),
                    branch: Some("review-auth".into()),
                    ..Default::default()
                },
                cwd: Some("/repo".into()),
                project: None,
                remote_host: None,
            },
            AgentRequest::Prompt {
                preserve_draft: false,
                submission_id: None,
                pane_id,
                expected_session_id: expected_session_id.clone(),
                prompt: "Review this diff:\n+added line".into(),
                wait: true,
                timeout_ms: 600_000,
                accept_steered: false,
            },
            AgentRequest::Wait {
                pane_id,
                expected_session_id: expected_session_id.clone(),
                until: AgentState::Idle,
                timeout_ms: 30_000,
            },
            AgentRequest::WaitTurn {
                pane_id,
                expected_session_id: expected_session_id.clone(),
                submission_id: "submission-7".into(),
                timeout_ms: 30_000,
            },
            AgentRequest::Read {
                pane_id,
                expected_session_id: expected_session_id.clone(),
                lines: 80,
            },
            AgentRequest::ClearDraft {
                pane_id,
                expected_session_id: "conversation-7".into(),
                input_revision: 42,
                confirm_discard: true,
                interrupted: true,
                timeout_ms: 30_000,
            },
            AgentRequest::Recover {
                pane_id,
                expected_session_id: "conversation-7".into(),
                confirm_empty: true,
                interrupted: true,
            },
            AgentRequest::SendKeys {
                pane_id,
                expected_session_id: expected_session_id.clone(),
                keys: vec![KeyWithModifier::new(BareKey::Esc)],
            },
        ] {
            test_client_roundtrip!(ClientToServerMsg::AgentControl(request));
        }
    }
    for state in [
        AgentReportState::Unchanged,
        AgentReportState::Clear,
        AgentReportState::Set(AgentInfo {
            kind: "codex".into(),
            state: AgentState::Busy,
            source: AgentSource::Reported,
            detail: None,
            waiting_on: None,
            wait_reason: None,
            wait_needs_a_person: false,
            cwd: None,
            session_id: None,
            run_id: None,
        }),
    ] {
        let hook: yinz_types::agent::AgentHook =
            serde_json::from_str(r#"{"hook_event_name":"PreToolUse"}"#).unwrap();
        for event in [
            None,
            Some(yinz_types::agent::AgentEvent::from_hook(
                "codex",
                yinz_types::internal_ids::TerminalId::new(7),
                &hook,
                "{}".into(),
            )),
        ] {
            test_client_roundtrip!(ClientToServerMsg::AgentReport(AgentReport {
                report_id: "00000000-0000-4000-8000-000000000001".into(),
                pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7)),
                state: state.clone(),
                event,
                trace: true,
                process_id: ProcessId::new(42),
                kind: "claude".into(),
            }));
        }
    }

    let empty_context = BTreeMap::new();
    let mut demo_context = BTreeMap::new();
    demo_context.insert("demo_key1".to_owned(), "demo_value1".to_owned());
    demo_context.insert("demo_key2".to_owned(), "demo_value2".to_owned());
    demo_context.insert("demo_key3".to_owned(), "demo_value3".to_owned());
    let mut swap_tiled_layouts_1 = BTreeMap::new();
    swap_tiled_layouts_1.insert(
        LayoutConstraint::MaxPanes(1),
        TiledPaneLayout {
            name: Some("max_panes_1".to_owned()),
            ..Default::default()
        },
    );
    swap_tiled_layouts_1.insert(
        LayoutConstraint::MinPanes(2),
        TiledPaneLayout {
            name: Some("min_panes_2".to_owned()),
            ..Default::default()
        },
    );
    swap_tiled_layouts_1.insert(
        LayoutConstraint::ExactPanes(3),
        TiledPaneLayout {
            name: Some("exact_panes_2".to_owned()),
            ..Default::default()
        },
    );
    swap_tiled_layouts_1.insert(
        LayoutConstraint::NoConstraint,
        TiledPaneLayout {
            name: Some("no_constraint".to_owned()),
            ..Default::default()
        },
    );
    let swap_tiled_layouts_1 = (
        swap_tiled_layouts_1,
        Some("swap_tiled_layouts_1".to_owned()),
    );
    let mut swap_tiled_layouts_2 = BTreeMap::new();
    swap_tiled_layouts_2.insert(
        LayoutConstraint::MaxPanes(1),
        TiledPaneLayout {
            name: Some("max_panes_1".to_owned()),
            ..Default::default()
        },
    );
    swap_tiled_layouts_2.insert(
        LayoutConstraint::MinPanes(2),
        TiledPaneLayout {
            name: Some("min_panes_2".to_owned()),
            ..Default::default()
        },
    );
    swap_tiled_layouts_2.insert(
        LayoutConstraint::ExactPanes(3),
        TiledPaneLayout {
            name: Some("exact_panes_2".to_owned()),
            ..Default::default()
        },
    );
    swap_tiled_layouts_2.insert(
        LayoutConstraint::NoConstraint,
        TiledPaneLayout {
            name: Some("no_constraint".to_owned()),
            ..Default::default()
        },
    );
    let swap_tiled_layouts_2 = (
        swap_tiled_layouts_2,
        Some("swap_tiled_layouts_2".to_owned()),
    );
    let mut swap_tiled_layouts_3 = BTreeMap::new();
    swap_tiled_layouts_3.insert(
        LayoutConstraint::MaxPanes(1),
        TiledPaneLayout {
            name: Some("max_panes_1".to_owned()),
            ..Default::default()
        },
    );
    swap_tiled_layouts_3.insert(
        LayoutConstraint::MinPanes(2),
        TiledPaneLayout {
            name: Some("min_panes_2".to_owned()),
            ..Default::default()
        },
    );
    swap_tiled_layouts_3.insert(
        LayoutConstraint::ExactPanes(3),
        TiledPaneLayout {
            name: Some("exact_panes_2".to_owned()),
            ..Default::default()
        },
    );
    swap_tiled_layouts_3.insert(
        LayoutConstraint::NoConstraint,
        TiledPaneLayout {
            name: Some("no_constraint".to_owned()),
            ..Default::default()
        },
    );
    let swap_tiled_layouts_3 = (swap_tiled_layouts_3, None);

    let mut swap_floating_layouts_1 = BTreeMap::new();
    swap_floating_layouts_1.insert(
        LayoutConstraint::MaxPanes(1),
        vec![
            FloatingPaneLayout {
                name: Some("max_panes_1".to_owned()),
                ..Default::default()
            },
            FloatingPaneLayout {
                name: Some("max_panes_1_1".to_owned()),
                ..Default::default()
            },
        ],
    );
    swap_floating_layouts_1.insert(
        LayoutConstraint::MinPanes(2),
        vec![
            FloatingPaneLayout {
                name: Some("min_panes_2".to_owned()),
                ..Default::default()
            },
            FloatingPaneLayout {
                name: Some("min_panes_2_1".to_owned()),
                ..Default::default()
            },
        ],
    );
    swap_floating_layouts_1.insert(
        LayoutConstraint::ExactPanes(3),
        vec![
            FloatingPaneLayout {
                name: Some("exact_panes_2".to_owned()),
                ..Default::default()
            },
            FloatingPaneLayout {
                name: Some("exact_panes_2_1".to_owned()),
                ..Default::default()
            },
        ],
    );
    swap_floating_layouts_1.insert(
        LayoutConstraint::NoConstraint,
        vec![
            FloatingPaneLayout {
                name: Some("no_constraint".to_owned()),
                ..Default::default()
            },
            FloatingPaneLayout {
                name: Some("no_constraint_1".to_owned()),
                ..Default::default()
            },
        ],
    );
    let swap_floating_layouts_1 = (
        swap_floating_layouts_1,
        Some("swap_floating_layouts_1".to_owned()),
    );
    let mut swap_floating_layouts_2 = BTreeMap::new();
    swap_floating_layouts_2.insert(
        LayoutConstraint::MaxPanes(1),
        vec![
            FloatingPaneLayout {
                name: Some("max_panes_1".to_owned()),
                ..Default::default()
            },
            FloatingPaneLayout {
                name: Some("max_panes_1_1".to_owned()),
                ..Default::default()
            },
        ],
    );
    swap_floating_layouts_2.insert(
        LayoutConstraint::MinPanes(2),
        vec![
            FloatingPaneLayout {
                name: Some("min_panes_2".to_owned()),
                ..Default::default()
            },
            FloatingPaneLayout {
                name: Some("min_panes_2_1".to_owned()),
                ..Default::default()
            },
        ],
    );
    swap_floating_layouts_2.insert(
        LayoutConstraint::ExactPanes(3),
        vec![
            FloatingPaneLayout {
                name: Some("exact_panes_2".to_owned()),
                ..Default::default()
            },
            FloatingPaneLayout {
                name: Some("exact_panes_2_1".to_owned()),
                ..Default::default()
            },
        ],
    );
    swap_floating_layouts_2.insert(
        LayoutConstraint::NoConstraint,
        vec![
            FloatingPaneLayout {
                name: Some("no_constraint".to_owned()),
                ..Default::default()
            },
            FloatingPaneLayout {
                name: Some("no_constraint_1".to_owned()),
                ..Default::default()
            },
        ],
    );
    let swap_floating_layouts_2 = (
        swap_floating_layouts_2,
        Some("swap_floating_layouts_2".to_owned()),
    );
    let mut swap_floating_layouts_3 = BTreeMap::new();
    swap_floating_layouts_3.insert(
        LayoutConstraint::MaxPanes(1),
        vec![
            FloatingPaneLayout {
                name: Some("max_panes_1".to_owned()),
                ..Default::default()
            },
            FloatingPaneLayout {
                name: Some("max_panes_1_1".to_owned()),
                ..Default::default()
            },
        ],
    );
    swap_floating_layouts_3.insert(
        LayoutConstraint::MinPanes(2),
        vec![
            FloatingPaneLayout {
                name: Some("min_panes_2".to_owned()),
                ..Default::default()
            },
            FloatingPaneLayout {
                name: Some("min_panes_2_1".to_owned()),
                ..Default::default()
            },
        ],
    );
    swap_floating_layouts_3.insert(
        LayoutConstraint::ExactPanes(3),
        vec![
            FloatingPaneLayout {
                name: Some("exact_panes_2".to_owned()),
                ..Default::default()
            },
            FloatingPaneLayout {
                name: Some("exact_panes_2_1".to_owned()),
                ..Default::default()
            },
        ],
    );
    swap_floating_layouts_3.insert(
        LayoutConstraint::NoConstraint,
        vec![
            FloatingPaneLayout {
                name: Some("no_constraint".to_owned()),
                ..Default::default()
            },
            FloatingPaneLayout {
                name: Some("no_constraint_1".to_owned()),
                ..Default::default()
            },
        ],
    );
    let swap_floating_layouts_3 = (swap_floating_layouts_3, None);
    let mut demo_modifiers_1 = BTreeSet::new();
    let mut demo_modifiers_2 = BTreeSet::new();
    let mut demo_modifiers_3 = BTreeSet::new();
    let mut demo_modifiers_4 = BTreeSet::new();
    demo_modifiers_1.insert(KeyModifier::Ctrl);
    demo_modifiers_2.insert(KeyModifier::Ctrl);
    demo_modifiers_3.insert(KeyModifier::Ctrl);
    demo_modifiers_4.insert(KeyModifier::Ctrl);
    demo_modifiers_2.insert(KeyModifier::Alt);
    demo_modifiers_3.insert(KeyModifier::Alt);
    demo_modifiers_4.insert(KeyModifier::Alt);
    demo_modifiers_3.insert(KeyModifier::Shift);
    demo_modifiers_4.insert(KeyModifier::Shift);
    demo_modifiers_4.insert(KeyModifier::Super);

    test_client_roundtrip!(ClientToServerMsg::DetachSession { client_ids: vec![] });
    test_client_roundtrip!(ClientToServerMsg::DetachSession {
        client_ids: vec![ClientId::new(1)],
    });
    test_client_roundtrip!(ClientToServerMsg::DetachSession {
        client_ids: vec![ClientId::new(1), ClientId::new(2), ClientId::new(999)],
    });
    test_client_roundtrip!(ClientToServerMsg::TopRowCutout { columns: None });
    test_client_roundtrip!(ClientToServerMsg::PredictiveEcho { active: true });
    test_client_roundtrip!(ClientToServerMsg::PredictiveEcho { active: false });
    test_client_roundtrip!(ClientToServerMsg::QuicStats(
        yinz_types::tab_bar::QuicStats {
            rtt_us: 142_500,
            min_rtt_us: 980,
            sent_packets: u64::MAX,
            lost_packets: 784,
        }
    ));
    test_client_roundtrip!(ClientToServerMsg::PointerLeft);
    test_client_roundtrip!(ClientToServerMsg::WindowVisibility { visible: true });
    test_client_roundtrip!(ClientToServerMsg::WindowVisibility { visible: false });
    for request in app_pane_requests() {
        test_client_roundtrip!(ClientToServerMsg::AppPane(request));
    }
    for request in [
        yinz_types::structured_render::AppKeysRequest::Settle,
        yinz_types::structured_render::AppKeysRequest::Quote,
        yinz_types::structured_render::AppKeysRequest::Interrupt,
    ] {
        for number in [1, u64::MAX] {
            test_client_roundtrip!(ClientToServerMsg::AppKeys { number, request });
        }
    }
    test_client_roundtrip!(ClientToServerMsg::TopRowCutout {
        columns: Some(yinz_types::data::CutoutColumns {
            start: 0,
            end: 0,
            rows: 3,
        }),
    });
    test_client_roundtrip!(ClientToServerMsg::TopRowCutout {
        columns: Some(yinz_types::data::CutoutColumns {
            start: 55,
            end: 72,
            rows: 2
        }),
    });
    test_client_roundtrip!(ClientToServerMsg::TerminalPixelDimensions {
        pixel_dimensions: PixelDimensions {
            text_area_grid_size: None,
            text_area_size: None,
            character_cell_size: None,
        },
    });
    test_client_roundtrip!(ClientToServerMsg::TerminalPixelDimensions {
        pixel_dimensions: PixelDimensions {
            text_area_grid_size: Some(Size { cols: 80, rows: 30 }),
            text_area_size: Some(SizeInPixels {
                width: 800,
                height: 600
            }),
            character_cell_size: Some(SizeInPixels {
                width: 10,
                height: 20
            }),
        },
    });
    test_client_roundtrip!(ClientToServerMsg::KittyGraphicsSupport { supported: true });
    test_client_roundtrip!(ClientToServerMsg::KittyGraphicsSupport { supported: false });
    test_client_roundtrip!(ClientToServerMsg::KittyKeyboardSupport { supported: true });
    test_client_roundtrip!(ClientToServerMsg::KittyKeyboardSupport { supported: false });
    test_client_roundtrip!(ClientToServerMsg::SixelSupport { supported: true });
    test_client_roundtrip!(ClientToServerMsg::SixelSupport { supported: false });
    test_client_roundtrip!(ClientToServerMsg::SynchronizedOutputSupport { supported: true });
    test_client_roundtrip!(ClientToServerMsg::SynchronizedOutputSupport { supported: false });
    test_client_roundtrip!(ClientToServerMsg::BackgroundColor {
        color: "red".to_string(),
    });
    test_client_roundtrip!(ClientToServerMsg::BackgroundColor {
        color: "#FF0000".to_string(),
    });
    test_client_roundtrip!(ClientToServerMsg::BackgroundColor {
        color: "".to_string(),
    });
    test_client_roundtrip!(ClientToServerMsg::ForegroundColor {
        color: "blue".to_string(),
    });
    test_client_roundtrip!(ClientToServerMsg::ColorRegisters {
        color_registers: vec![],
    });
    test_client_roundtrip!(ClientToServerMsg::ColorRegisters {
        color_registers: vec![
            ColorRegister {
                index: 0,
                color: "black".to_string()
            },
            ColorRegister {
                index: 1,
                color: "red".to_string()
            },
            ColorRegister {
                index: 255,
                color: "#FFFFFF".to_string()
            },
        ],
    });
    test_client_roundtrip!(ClientToServerMsg::TerminalResize {
        new_size: Size { cols: 80, rows: 24 },
    });
    test_client_roundtrip!(ClientToServerMsg::TerminalResize {
        new_size: Size {
            cols: 200,
            rows: 50
        },
    });
    test_client_roundtrip!(ClientToServerMsg::TerminalResize {
        new_size: Size { cols: 40, rows: 38 },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets::default(),
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets::default(),
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            native_participant: None,
            native_remote: false,
            over_ssh: Some(false),
            over_quic: None,
            creates_detached: false,
            config_file_path: Some(PathBuf::from("/path/to/config/file.kdl")),
            config_dir: Some(PathBuf::from("/path/to/config/dir")),
            should_ignore_config: true,
            command_line_options: None,
            configuration_options: None,
            layout: None,
            terminal_window_size: Size { rows: 80, cols: 42 },
            data_dir: Some(PathBuf::from("/path/to/data/dir")),
            is_debug: true,
            max_panes: Some(4),
            force_run_layout_commands: true,
            cwd: Some(PathBuf::from("/path/to/cwd")),
            host_terminal_env: [("TERM".to_owned(), "xterm-kitty".to_owned())]
                .into_iter()
                .collect(),
            timezone: Some("America/Chicago".into()),
            supports_session_requests: true,
            supports_session_management: true,
            supports_bookmark_manager: true,
            supports_remote_session_listing: true,
            supports_pixel_motion: true,
            supports_reserved_local_bookmark: true,
            supports_open_url: true,
            supports_in_place_update: true,
            supports_source_update: true,
            native_update: None,
            native_resume: None,
            native_promotion: None,
            checked_native_layout: false,
            retains_source_on_switch: false,
            defer_cli_switch: false,
            update_target: None,
            update_source_session: None,
            update_configuration: None,
            update_layout: None,
            update_themes: None,
            update_incarnation: None,
            update_resume: None,
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            native_participant: None,
            native_remote: false,
            over_ssh: Some(true),
            over_quic: Some(true),
            creates_detached: false,
            config_file_path: Some(PathBuf::from("/path/to/config/file.kdl")),
            config_dir: Some(PathBuf::from("/path/to/config/dir")),
            should_ignore_config: true,
            command_line_options: None,
            configuration_options: Some(Options::default()),
            layout: None,
            terminal_window_size: Size { rows: 80, cols: 42 },
            data_dir: Some(PathBuf::from("/path/to/data/dir")),
            is_debug: true,
            max_panes: Some(4),
            force_run_layout_commands: true,
            cwd: Some(PathBuf::from("/path/to/cwd")),
            host_terminal_env: [("TERM".to_owned(), "xterm-kitty".to_owned())]
                .into_iter()
                .collect(),
            timezone: Some("America/Chicago".into()),
            supports_session_requests: true,
            supports_session_management: true,
            supports_bookmark_manager: true,
            supports_remote_session_listing: true,
            supports_pixel_motion: true,
            supports_reserved_local_bookmark: true,
            supports_open_url: true,
            supports_in_place_update: true,
            supports_source_update: true,
            native_update: None,
            native_resume: None,
            native_promotion: None,
            checked_native_layout: false,
            retains_source_on_switch: false,
            defer_cli_switch: false,
            update_target: None,
            update_source_session: None,
            update_configuration: None,
            update_layout: None,
            update_themes: None,
            update_incarnation: None,
            update_resume: None,
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            native_participant: None,
            native_remote: false,
            over_ssh: None,
            over_quic: None,
            creates_detached: false,
            config_file_path: Some(PathBuf::from("/path/to/config/file.kdl")),
            config_dir: Some(PathBuf::from("/path/to/config/dir")),
            should_ignore_config: true,
            command_line_options: None,
            configuration_options: Some(Options {
                tab_groups: Some(false),
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                simplified_ui: Some(true),
                disable_splash_screen: Some(true),
                screensaver: Some(false),
                screensaver_idle_timeout: Some(120),
                theme: Some("theme".to_owned()),
                theme_dark: Some("theme_dark".to_owned()),
                theme_light: Some("theme_light".to_owned()),
                explicit_theme_hue: Some(yinz_types::data::ThemeHue::Light),
                default_mode: Some(InputMode::Normal),
                default_shell: Some(PathBuf::from("default_shell")),
                default_cwd: Some(PathBuf::from("default_cwd")),
                default_layout: Some(PathBuf::from("default_layout")),
                layout_dir: Some(PathBuf::from("layout_dir")),
                theme_dir: Some(PathBuf::from("theme_dir")),
                user_plugin_dir: Some(PathBuf::from("user_plugin_dir")),
                mouse_mode: Some(true),
                agent_double_escape: Some(true),
                // Intentionally not carried over the wire; see the field's docs.
                detachable_panes: None,
                host_id: None,

                pane_frames: Some(true),
                pane_animations: Some(false),
                pane_frame_style: Some(PaneFrameStyle::Full),
                notification_position: Some(NotificationPosition::BottomLeft),
                notification_timeout: Some(yinz_types::units::ElapsedSeconds::new(9)),
                mirror_session: Some(true),
                on_force_close: Some(OnForceClose::Quit),
                scroll_buffer_size: Some(100000),
                max_agent_width: Some(100),
                copy_command: Some("copy_command".to_owned()),
                copy_clipboard: Some(Clipboard::System),
                copy_on_select: Some(true),
                osc8_hyperlinks: Some(true),
                scrollback_editor: Some(PathBuf::from("scrollback_editor")),
                session_name: Some("session_name".to_owned().into()),
                attach_to_session: Some(true),
                auto_layout: Some(true),
                session_serialization: Some(true),
                serialize_pane_viewport: Some(true),
                scrollback_lines_to_serialize: Some(10000),
                styled_underlines: Some(true),
                background_opacity: Some(85),
                serialization_interval: Some(1_u64.try_into().unwrap()),
                locked_escape_timeout_ms: Some(yinz_types::units::ElapsedMillis::new(500)),
                disable_session_metadata: Some(true),
                support_kitty_keyboard_protocol: Some(true),
                report_modifier_keys: Some(true),
                support_kitty_graphics_protocol: Some(false),
                stacked_resize: Some(true),
                agent_pane_min_columns: Some(100),
                agent_pane_min_rows: Some(30),
                stacked_pane_list: Some(true),
                advanced_mouse_actions: Some(true),
                mouse_scroll_resize: Some(true),
                post_command_discovery_hook: Some("post_command_discovery_hook".to_owned()),
                mouse_hover_effects: Some(false),
                mouse_hover_pane_highlight: Some(true),
                mouse_hover_tips: Some(true),
                mouse_hover_bars: Some(true),
                mouse_hover_plugins: Some(true),
                visual_bell: Some(true),
                focus_follows_mouse: Some(false),
                mouse_click_through: Some(false),
                context_menu_on_right_click: Some(true),
                context_menu_override_agent_mouse: Some(true),
                osc133_command_selection: Some(false),
                word_separators: Some("[]{}<>():".to_owned()),
                host_notification_protocol: Some(HostNotificationProtocol::Osc99),
                nested_session_handling: Some(NestedSessionHandling::Fullscreen),
                dangerously_enable_paste_buffer_read: Some(true),
            }),
            layout: None,
            terminal_window_size: Size { rows: 80, cols: 42 },
            data_dir: Some(PathBuf::from("/path/to/data/dir")),
            is_debug: true,
            max_panes: Some(4),
            force_run_layout_commands: true,
            cwd: Some(PathBuf::from("/path/to/cwd")),
            host_terminal_env: [("TERM".to_owned(), "xterm-kitty".to_owned())]
                .into_iter()
                .collect(),
            timezone: Some("America/Chicago".into()),
            supports_session_requests: true,
            supports_session_management: true,
            supports_bookmark_manager: true,
            supports_remote_session_listing: true,
            supports_pixel_motion: true,
            supports_reserved_local_bookmark: true,
            supports_open_url: true,
            supports_in_place_update: true,
            supports_source_update: true,
            native_update: None,
            native_resume: None,
            native_promotion: None,
            checked_native_layout: false,
            retains_source_on_switch: false,
            defer_cli_switch: false,
            update_target: None,
            update_source_session: None,
            update_configuration: None,
            update_layout: None,
            update_themes: None,
            update_incarnation: None,
            update_resume: None,
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                default_mode: Some(InputMode::Normal),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                default_mode: Some(InputMode::Locked),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                default_mode: Some(InputMode::Resize),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                default_mode: Some(InputMode::Pane),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                default_mode: Some(InputMode::Tab),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                default_mode: Some(InputMode::Scroll),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                default_mode: Some(InputMode::EnterSearch),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                default_mode: Some(InputMode::Search),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                default_mode: Some(InputMode::RenameTab),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                default_mode: Some(InputMode::RenamePane),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                default_mode: Some(InputMode::Session),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                default_mode: Some(InputMode::Move),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                default_mode: Some(InputMode::Prompt),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                default_mode: Some(InputMode::Tmux),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                on_force_close: Some(OnForceClose::Detach),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                copy_clipboard: Some(Clipboard::Primary),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                nested_session_handling: Some(NestedSessionHandling::Ask),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                nested_session_handling: Some(NestedSessionHandling::Fullscreen),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                nested_session_handling: Some(NestedSessionHandling::Descend),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                nested_session_handling: Some(NestedSessionHandling::Never),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    });
    test_client_roundtrip!(ClientToServerMsg::AttachClient {
        cli_assets: CliAssets::default(),
        tab_number_to_focus: None,
        pane_to_focus: None,
    });
    test_client_roundtrip!(ClientToServerMsg::AttachClient {
        cli_assets: CliAssets::default(),
        tab_number_to_focus: Some(TabNumber::new(0)),
        pane_to_focus: None,
    });
    test_client_roundtrip!(ClientToServerMsg::AttachClient {
        cli_assets: CliAssets::default(),
        tab_number_to_focus: None,
        pane_to_focus: Some(PaneId::from_legacy(0, false)),
    });
    test_client_roundtrip!(ClientToServerMsg::AttachClient {
        cli_assets: CliAssets::default(),
        tab_number_to_focus: None,
        pane_to_focus: Some(PaneId::from_legacy(100, true)),
    });
    test_client_roundtrip!(ClientToServerMsg::AttachClient {
        cli_assets: CliAssets {
            configuration_options: Some(Options {
                agent_theme_mapping: Some(yinz_types::agent::theme::AgentThemeMapping::Off),
                nested_session_handling: Some(NestedSessionHandling::Descend),
                ..Default::default()
            }),
            host_terminal_env: [("TERM".to_owned(), "xterm-256color".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        },
        tab_number_to_focus: None,
        pane_to_focus: None,
    });
    for first_run in [true, false] {
        let pane = WarpedPane {
            terminal_state: None,
            metadata: Default::default(),
            terminal_state_warning: None,
            recovery_output: vec![],
            launch_settings: Default::default(),
            agent_tracking: None,
            agent_theme: Some(yinz_types::agent::theme::AgentThemeHandoff {
                paused: vec![yinz_types::agent::theme::HandoffLaunch {
                    launch_id: "paused".into(),
                    palette: 1,
                }],
                version: 1,
                snapshots: vec![
                    yinz_types::agent::theme::AgentThemeSnapshot {
                        version: 1,
                        provider: "claude".into(),
                        provider_version: "fixture".into(),
                        theme: "dark".into(),
                        provenance: vec![],
                        availability: yinz_types::agent::theme::Availability::Available,
                        definitions: vec![],
                        collisions: vec![],
                    },
                    yinz_types::agent::theme::AgentThemeSnapshot::pending("codex"),
                ],
                associations: vec![yinz_types::agent::theme::PaletteAssociation {
                    offset: 0,
                    palette: Some(0),
                }],
                active: Some(yinz_types::agent::theme::HandoffLaunch {
                    launch_id: "launch".into(),
                    palette: 0,
                }),
            }),
            held: Some(yinz_types::data::HeldTerminal {
                launch_settings: yinz_types::agent::AgentSettings::new(Some("opus"), Some("high")),
                command: yinz_types::input::command::RunCommand {
                    command: "/usr/bin/true".into(),
                    cwd: Some("/tmp".into()),
                    ..Default::default()
                },
                first_run,
                exit_status: (!first_run).then_some(17),
                app: None,
            }),
            title: Some("saved task".into()),
            contents: Some("saved scrollback".into()),
            ..Default::default()
        };
        test_client_roundtrip!(ClientToServerMsg::Action {
            action: Action::AdoptPane {
                payload: Box::new(pane.clone()),
                placement: WarpPlacement::FocusedTab
            },
            terminal_id: None,
            client_id: None,
            is_cli_client: true,
        });
        test_client_roundtrip!(ClientToServerMsg::Action {
            action: Action::AdoptTab {
                payload: Box::new(WarpedTab {
                    tiled_panes: vec![pane],
                    ..Default::default()
                })
            },
            terminal_id: None,
            client_id: None,
            is_cli_client: true,
        });
    }
    // --- Action ---
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::Quit,
        terminal_id: None,
        client_id: None,
        is_cli_client: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::Quit,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    // Moving a pane between sessions. The placement enum and the optional pane id
    // are the parts a hand-written protobuf conversion gets wrong.
    for placement in [
        WarpPlacement::NewTab,
        WarpPlacement::FocusedTab,
        WarpPlacement::Floating,
    ] {
        test_client_roundtrip!(ClientToServerMsg::Action {
            action: Action::WarpPane {
                pane_id: None,
                to_session: "other".to_owned().into(),
                placement,
            },
            terminal_id: None,
            client_id: None,
            is_cli_client: true,
        });
        test_client_roundtrip!(ClientToServerMsg::Action {
            action: Action::WarpPane {
                pane_id: Some(PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(
                    3
                ))),
                to_session: "other".to_owned().into(),
                placement,
            },
            terminal_id: None,
            client_id: None,
            is_cli_client: true,
        });
    }
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::AdoptPane {
            payload: Box::new(WarpedPane {
                terminal_state: None,
                metadata: Default::default(),
                terminal_state_warning: None,
                recovery_output: vec![],
                launch_settings: Default::default(),
                agent_tracking: None,
                agent_theme: None,
                bracketed_paste: true,
                agent_input: Some(yinz_types::data::WarpedAgentInput {
                    kind: "codex".into(),
                    conversation: "conversation".into(),
                    consumed: true
                }),
                held: None,
                group: None,
                host_id: SupervisorId::new("a3f1c2d4e5b6".to_owned()),
                control_socket: PathBuf::from("/run/user/1000/yinz/pty/a3f1c2d4e5b6.sock"),
                title: None,
                caption: None,
                contents: None,
                borderless: false,
                remote: None,
                agent: Some(AgentInfo {
                    kind: "codex".to_owned(),
                    state: AgentState::Waiting,
                    source: AgentSource::Reported,
                    detail: None,
                    waiting_on: Some("approval".to_owned()),
                    wait_reason: None,
                    wait_needs_a_person: true,
                    cwd: Some("/work".to_owned()),
                    session_id: Some("agent-session".to_owned()),
                    // The whole point of the field: a warp is where a run id has to survive
                    // the wire, or the adopting session cannot find the run it names.
                    run_id: Some("codex:agent-session".to_owned()),
                }),
            }),
            placement: WarpPlacement::NewTab,
        },
        terminal_id: None,
        client_id: None,
        is_cli_client: true,
    });
    // Adopting a single pane whose process is on another machine. This is the
    // exact shape `yinz pty-host adopt --host <machine> <token>` builds, and
    // the only one where the pane's whole address is in `remote` — the two local
    // fields are empty because there is no supervisor here to name.
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::AdoptPane {
            payload: Box::new(WarpedPane {
                terminal_state: None,
                metadata: Default::default(),
                terminal_state_warning: None,
                recovery_output: vec![],
                launch_settings: Default::default(),
                agent_tracking: None,
                agent_theme: None,
                bracketed_paste: true,
                agent_input: Some(yinz_types::data::WarpedAgentInput {
                    kind: "codex".into(),
                    conversation: "conversation".into(),
                    consumed: true
                }),
                held: None,
                group: None,
                host_id: SupervisorId::new(String::new()),
                control_socket: PathBuf::new(),
                title: Some("cargo watch".to_owned()),
                caption: None,
                contents: None,
                borderless: false,
                remote: Some(RemotePaneHandoff {
                    host: "build-box".to_owned(),
                    pane_token: "d6a7b8c9e0f1".to_owned(),
                    received: 4_294_967_296,
                    cmd: RunCommand {
                        command: PathBuf::from("/usr/bin/cargo"),
                        args: vec!["watch".to_owned()],
                        cwd: Some(PathBuf::from("/home/build/project")),
                        target: PaneTarget::Ssh {
                            host: "build-box".to_owned()
                        },
                        remote_default_shell: true,
                        ..Default::default()
                    },
                }),
                agent: None,
            }),
            placement: WarpPlacement::NewTab,
        },
        terminal_id: None,
        client_id: None,
        is_cli_client: true,
    });
    // A warped pane carries its whole scrollback, so the payload is routinely
    // orders of magnitude larger than any other action on this wire.
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::AdoptPane {
            payload: Box::new(WarpedPane {
                terminal_state: None,
                metadata: Default::default(),
                terminal_state_warning: None,
                recovery_output: vec![],
                launch_settings: Default::default(),
                agent_tracking: None,
                agent_theme: None,
                bracketed_paste: true,
                agent_input: Some(yinz_types::data::WarpedAgentInput {
                    kind: "codex".into(),
                    conversation: "conversation".into(),
                    consumed: true
                }),
                held: None,
                group: None,
                host_id: SupervisorId::new("a3f1c2d4e5b6".to_owned()),
                control_socket: PathBuf::from("/run/user/1000/yinz/pty/a3f1c2d4e5b6.sock"),
                title: Some("vim src/main.rs".to_owned()),
                caption: None,
                contents: Some("\u{1b}[38;5;9mred\u{1b}[m ".repeat(200_000)),
                borderless: true,
                remote: None,
                agent: None,
            }),
            placement: WarpPlacement::Floating,
        },
        terminal_id: None,
        client_id: None,
        is_cli_client: true,
    });
    // Moving a whole tab. The two directions are small, but the tab itself
    // carries a nested layout and a pane list whose *order* is what places the
    // panes, so this is the one warp payload where a conversion that dropped or
    // reordered a repeated field would be silently wrong rather than obviously so.
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::WarpTab {
            tab_id: None,
            to_session: "other".to_owned().into(),
        },
        terminal_id: None,
        client_id: None,
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::WarpTab {
            tab_id: Some(TabId::new(2)),
            to_session: "other".to_owned().into(),
        },
        terminal_id: None,
        client_id: None,
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::WarpTabFrom {
            from_session: "other".to_owned().into(),
            tab_id: TabId::new(2),
        },
        terminal_id: None,
        client_id: None,
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::AdoptTab {
            payload: Box::new(WarpedTab::default()),
        },
        terminal_id: None,
        client_id: None,
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::AdoptTab {
            payload: Box::new(WarpedTab {
                source_instance_id: Some("c77b3964-7a21-4981-9da9-c18614d7eb89".into()),
                relationships: None,
                name: Some("build".to_owned()),
                user_named: true,
                tiled_layout: TiledPaneLayout {
                    children_split_direction: SplitDirection::Vertical,
                    children: vec![
                        TiledPaneLayout {
                            run: Some(Run::Command(RunCommand {
                                agent_theme: None,
                                command: PathBuf::from("vim"),
                                args: vec!["src/main.rs".to_owned()],
                                ..Default::default()
                            })),
                            split_size: Some(SplitSize::Percent(60)),
                            ..Default::default()
                        },
                        TiledPaneLayout {
                            run: Some(Run::Command(RunCommand {
                                agent_theme: None,
                                command: PathBuf::from("cargo"),
                                args: vec!["watch".to_owned()],
                                ..Default::default()
                            })),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                floating_layout: vec![FloatingPaneLayout {
                    name: Some("notes".to_owned()),
                    x: Some(PercentOrFixed::Percent(10)),
                    y: Some(PercentOrFixed::Percent(20)),
                    width: Some(PercentOrFixed::Percent(30)),
                    height: Some(PercentOrFixed::Percent(40)),
                    ..Default::default()
                }],
                tiled_panes: vec![
                    WarpedPane {
                        terminal_state: None,
                        metadata: Default::default(),
                        terminal_state_warning: None,
                        recovery_output: vec![],
                        launch_settings: Default::default(),
                        agent_tracking: None,
                        agent_theme: None,
                        bracketed_paste: true,
                        agent_input: Some(yinz_types::data::WarpedAgentInput {
                            kind: "codex".into(),
                            conversation: "conversation".into(),
                            consumed: true
                        }),
                        held: None,
                        group: None,
                        host_id: SupervisorId::new("a3f1c2d4e5b6".to_owned()),
                        control_socket: PathBuf::from("/run/user/1000/yinz/pty/a3f1c2d4e5b6.sock"),
                        title: Some("vim src/main.rs".to_owned()),
                        caption: None,
                        contents: Some("\u{1b}[38;5;9mred\u{1b}[m ".repeat(100_000)),
                        borderless: false,
                        remote: None,
                        agent: None,
                    },
                    // A pane whose process is on another machine, in a tab
                    // otherwise full of local ones. The mix is the point: a tab
                    // is warped whole, so both addressing shapes have to survive
                    // the same message.
                    WarpedPane {
                        terminal_state: None,
                        metadata: Default::default(),
                        terminal_state_warning: None,
                        recovery_output: vec![],
                        launch_settings: Default::default(),
                        agent_tracking: None,
                        agent_theme: None,
                        bracketed_paste: true,
                        agent_input: Some(yinz_types::data::WarpedAgentInput {
                            kind: "codex".into(),
                            conversation: "conversation".into(),
                            consumed: true
                        }),
                        held: None,
                        group: None,
                        host_id: SupervisorId::new(String::new()),
                        control_socket: PathBuf::new(),
                        title: Some("cargo watch".to_owned()),
                        caption: None,
                        contents: None,
                        borderless: true,
                        remote: Some(RemotePaneHandoff {
                            host: "build-box".to_owned(),
                            pane_token: "d6a7b8c9e0f1".to_owned(),
                            received: 4_294_967_296,
                            cmd: RunCommand {
                                command: PathBuf::from("/usr/bin/cargo"),
                                args: vec!["watch".to_owned()],
                                cwd: Some(PathBuf::from("/home/build/project")),
                                hold_on_close: true,
                                target: PaneTarget::Ssh {
                                    host: "build-box".to_owned()
                                },
                                ..Default::default()
                            },
                        }),
                        agent: None,
                    },
                ],
                floating_panes: vec![WarpedPane {
                    terminal_state: None,
                    metadata: Default::default(),
                    terminal_state_warning: None,
                    recovery_output: vec![],
                    launch_settings: Default::default(),
                    agent_tracking: None,
                    agent_theme: None,
                    bracketed_paste: true,
                    agent_input: Some(yinz_types::data::WarpedAgentInput {
                        kind: "codex".into(),
                        conversation: "conversation".into(),
                        consumed: true
                    }),
                    held: None,
                    group: None,
                    host_id: SupervisorId::new("c5f3e4d6a7b8".to_owned()),
                    control_socket: PathBuf::from("/run/user/1000/yinz/pty/c5f3e4d6a7b8.sock"),
                    title: Some("notes".to_owned()),
                    caption: None,
                    contents: None,
                    borderless: false,
                    remote: None,
                    agent: None,
                }],
                hide_floating_panes: true,
            }),
        },
        terminal_id: None,
        client_id: None,
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::Write {
            key_with_modifier: None,
            bytes: vec![],
            is_kitty_keyboard_protocol: false,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::Write {
            key_with_modifier: Some(KeyWithModifier::new(BareKey::Char('a'))),
            bytes: "a".as_bytes().to_vec(),
            is_kitty_keyboard_protocol: true,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::WriteChars {
            chars: "my chars".to_owned(),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::SwitchToMode {
            input_mode: InputMode::Locked,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::SwitchModeForAllClients {
            input_mode: InputMode::Locked,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::Resize {
            resize: Resize::Increase,
            direction: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::Resize {
            resize: Resize::Decrease,
            direction: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::Resize {
            resize: Resize::Decrease,
            direction: Some(Direction::Left),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::Resize {
            resize: Resize::Decrease,
            direction: Some(Direction::Right),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::Resize {
            resize: Resize::Decrease,
            direction: Some(Direction::Up),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::Resize {
            resize: Resize::Decrease,
            direction: Some(Direction::Down),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::FocusNextPane,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::FocusPreviousPane,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::SwitchFocus,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::MoveFocus {
            direction: Direction::Up,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::MoveFocusOrTab {
            direction: Direction::Up,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::MovePane { direction: None },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::MovePane {
            direction: Some(Direction::Up),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::MovePaneBackwards,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ClearScreen,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::DumpScreen {
            file_path: Some("/path/to/file".to_owned()),
            include_scrollback: false,
            pane_id: None,
            ansi: false,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::DumpScreen {
            file_path: Some("/path/to/file".to_owned()),
            include_scrollback: true,
            pane_id: None,
            ansi: false,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::DumpScreen {
            file_path: Some("/path/to/file".to_owned()),
            include_scrollback: true,
            pane_id: Some(PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(
                5
            ))),
            ansi: false,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::DumpScreen {
            file_path: None,
            include_scrollback: false,
            pane_id: None,
            ansi: false,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::DumpLayout,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::EditScrollback { ansi: false },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ScrollUp,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ScrollUpAt {
            position: Position::new(0, 0),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ScrollUpAt {
            position: Position::new(-10, 0),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ScrollDown,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ScrollDownAt {
            position: Position::new(0, 0),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ScrollToBottom,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ScrollToTop,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ScrollToPreviousPrompt,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ScrollToNextPrompt,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::SelectCommandAtScrollPosition,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::CopyLastCommandOutput,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::PageScrollUp,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::PageScrollDown,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::HalfPageScrollUp,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::HalfPageScrollDown,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ToggleFocusFullscreen,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ToggleFocusNoUiFullscreen,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ToggleCommandPalette,
        terminal_id: None,
        client_id: Some(ClientId::new(100)),
        is_cli_client: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::OpenAgents,
        terminal_id: None,
        client_id: Some(ClientId::new(100)),
        is_cli_client: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::OpenSessions,
        terminal_id: None,
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::RunMacro {
            name: "Review branch".into(),
            args: BTreeMap::from([("branch".into(), "main".into())]),
        },
        terminal_id: None,
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::TogglePaneFrames,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ToggleActiveSyncTab,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewPane {
            direction: None,
            pane_name: None,
            start_suppressed: false,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewPane {
            direction: Some(Direction::Right),
            pane_name: Some("pane_name".to_owned()),
            start_suppressed: true,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::EditFile {
            payload: OpenFilePayload {
                path: PathBuf::from("/file/path"),
                line_number: None,
                cwd: None,
                originating_plugin: None,
            },
            direction: None,
            floating: false,
            in_place: false,
            close_replaced_pane: false,
            start_suppressed: false,
            placement: NewPanePlacement::Floating(None),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::EditFile {
            payload: OpenFilePayload {
                path: PathBuf::from("/file/path"),
                line_number: Some(1),
                cwd: Some(PathBuf::from("/my/cwd")),
                originating_plugin: Some(OriginatingPlugin {
                    generation: Some(123),
                    plugin_id: yinz_types::internal_ids::PluginId::new(11),
                    client_id: ClientId::new(22),
                    context: empty_context.clone(),
                })
            },
            direction: None,
            floating: false,
            in_place: false,
            close_replaced_pane: false,
            start_suppressed: false,
            placement: NewPanePlacement::Floating(None),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::EditFile {
            payload: OpenFilePayload {
                path: PathBuf::from("/file/path"),
                line_number: Some(1),
                cwd: Some(PathBuf::from("/my/cwd")),
                originating_plugin: Some(OriginatingPlugin {
                    generation: Some(123),
                    plugin_id: yinz_types::internal_ids::PluginId::new(11),
                    client_id: ClientId::new(22),
                    context: demo_context.clone(),
                })
            },
            direction: None,
            floating: false,
            in_place: false,
            close_replaced_pane: false,
            start_suppressed: false,
            placement: NewPanePlacement::Floating(None),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::EditFile {
            payload: OpenFilePayload {
                path: PathBuf::from("/file/path"),
                line_number: Some(1),
                cwd: Some(PathBuf::from("/my/cwd")),
                originating_plugin: Some(OriginatingPlugin {
                    generation: Some(123),
                    plugin_id: yinz_types::internal_ids::PluginId::new(11),
                    client_id: ClientId::new(22),
                    context: demo_context.clone(),
                })
            },
            direction: Some(Direction::Right),
            floating: true,
            in_place: true,
            close_replaced_pane: false,
            start_suppressed: true,
            placement: NewPanePlacement::Floating(FloatingPaneCoordinates::new(
                None,
                None,
                None,
                None,
                None,
                Some(false)
            )),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::EditFile {
            payload: OpenFilePayload {
                path: PathBuf::from("/file/path"),
                line_number: Some(1),
                cwd: Some(PathBuf::from("/my/cwd")),
                originating_plugin: Some(OriginatingPlugin {
                    generation: Some(123),
                    plugin_id: yinz_types::internal_ids::PluginId::new(11),
                    client_id: ClientId::new(22),
                    context: demo_context.clone(),
                })
            },
            direction: Some(Direction::Right),
            floating: true,
            in_place: true,
            close_replaced_pane: false,
            start_suppressed: true,
            placement: NewPanePlacement::Floating(FloatingPaneCoordinates::new(
                Some("100%".to_owned()),
                None,
                None,
                None,
                None,
                Some(false),
            )),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::EditFile {
            payload: OpenFilePayload {
                path: PathBuf::from("/file/path"),
                line_number: Some(1),
                cwd: Some(PathBuf::from("/my/cwd")),
                originating_plugin: Some(OriginatingPlugin {
                    generation: Some(123),
                    plugin_id: yinz_types::internal_ids::PluginId::new(11),
                    client_id: ClientId::new(22),
                    context: demo_context.clone(),
                })
            },
            direction: Some(Direction::Right),
            floating: true,
            in_place: true,
            close_replaced_pane: false,
            start_suppressed: true,
            placement: NewPanePlacement::Floating(FloatingPaneCoordinates::new(
                Some("10".to_owned()),
                None,
                None,
                None,
                None,
                Some(false),
            )),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::EditFile {
            payload: OpenFilePayload {
                path: PathBuf::from("/file/path"),
                line_number: Some(1),
                cwd: Some(PathBuf::from("/my/cwd")),
                originating_plugin: Some(OriginatingPlugin {
                    generation: Some(123),
                    plugin_id: yinz_types::internal_ids::PluginId::new(11),
                    client_id: ClientId::new(22),
                    context: demo_context.clone(),
                })
            },
            direction: Some(Direction::Right),
            floating: true,
            in_place: true,
            close_replaced_pane: false,
            start_suppressed: true,
            placement: NewPanePlacement::Floating(FloatingPaneCoordinates::new(
                Some("10".to_owned()),
                Some("50%".to_owned()),
                Some("10".to_owned()),
                Some("20".to_owned()),
                Some(true),
                Some(false),
            )),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::EditFile {
            payload: OpenFilePayload {
                path: PathBuf::from("/file/path"),
                line_number: Some(1),
                cwd: Some(PathBuf::from("/my/cwd")),
                originating_plugin: Some(OriginatingPlugin {
                    generation: Some(123),
                    plugin_id: yinz_types::internal_ids::PluginId::new(11),
                    client_id: ClientId::new(22),
                    context: demo_context.clone(),
                })
            },
            direction: Some(Direction::Right),
            floating: true,
            in_place: true,
            close_replaced_pane: false,
            start_suppressed: true,
            placement: NewPanePlacement::Floating(FloatingPaneCoordinates::new(
                None,
                None,
                None,
                None,
                Some(false),
                Some(false),
            )),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewFloatingPane {
            command: None,
            pane_name: None,
            placement: NewPanePlacement::Floating(None),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewFloatingPane {
            command: Some(RunCommandAction {
                command: PathBuf::from("/path/to/command"),
                args: vec![],
                cwd: None,
                direction: None,
                hold_on_close: false,
                hold_on_start: false,
                originating_plugin: None,
                use_terminal_title: false,
                target: Default::default(),
                remote_default_shell: false,
                use_default_shell: false,
            }),
            pane_name: Some("my_pane_name".to_owned()),
            placement: NewPanePlacement::Floating(FloatingPaneCoordinates::new(
                Some("10".to_owned()),
                None,
                None,
                None,
                None,
                Some(false),
            )),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewFloatingPane {
            command: Some(RunCommandAction {
                command: PathBuf::from("/path/to/command"),
                args: vec!["arg1".to_owned(), "arg2".to_owned()],
                cwd: Some(PathBuf::from("/path/to/cwd")),
                direction: Some(Direction::Right),
                hold_on_close: true,
                hold_on_start: true,
                originating_plugin: Some(OriginatingPlugin {
                    generation: Some(123),
                    plugin_id: yinz_types::internal_ids::PluginId::new(1),
                    client_id: ClientId::new(2),
                    context: demo_context.clone(),
                }),
                use_terminal_title: false,
                target: Default::default(),
                remote_default_shell: false,
                use_default_shell: false,
            }),
            pane_name: Some("my_pane_name".to_owned()),
            placement: NewPanePlacement::Floating(FloatingPaneCoordinates::new(
                Some("10".to_owned()),
                None,
                None,
                None,
                None,
                Some(false),
            )),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTiledPane {
            command: None,
            direction: None,
            pane_name: None,
            near_current_pane: false,
            no_focus: false,
            borderless: None,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTiledPane {
            command: Some(RunCommandAction {
                command: PathBuf::from("/path/to/command"),
                args: vec!["arg1".to_owned(), "arg2".to_owned()],
                cwd: Some(PathBuf::from("/path/to/cwd")),
                direction: Some(Direction::Right),
                hold_on_close: true,
                hold_on_start: true,
                originating_plugin: Some(OriginatingPlugin {
                    generation: Some(123),
                    plugin_id: yinz_types::internal_ids::PluginId::new(1),
                    client_id: ClientId::new(2),
                    context: demo_context.clone(),
                }),
                use_terminal_title: false,
                target: Default::default(),
                remote_default_shell: false,
                use_default_shell: false,
            }),
            direction: Some(Direction::Right),
            pane_name: Some("my_pane_name".to_owned()),
            near_current_pane: false,
            no_focus: false,
            borderless: Some(true),
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewInPlacePane {
            command: Some(RunCommandAction {
                command: PathBuf::from("/path/to/command"),
                args: vec!["arg1".to_owned(), "arg2".to_owned()],
                cwd: Some(PathBuf::from("/path/to/cwd")),
                direction: Some(Direction::Right),
                hold_on_close: true,
                hold_on_start: true,
                originating_plugin: Some(OriginatingPlugin {
                    generation: Some(123),
                    plugin_id: yinz_types::internal_ids::PluginId::new(1),
                    client_id: ClientId::new(2),
                    context: demo_context.clone(),
                }),
                use_terminal_title: false,
                target: Default::default(),
                remote_default_shell: false,
                use_default_shell: false,
            }),
            pane_name: Some("my_pane_name".to_owned()),
            near_current_pane: false,
            no_focus: false,
            pane_id_to_replace: None,
            close_replaced_pane: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewInPlacePane {
            command: None,
            pane_name: None,
            near_current_pane: false,
            no_focus: false,
            pane_id_to_replace: None,
            close_replaced_pane: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewStackedPane {
            command: Some(RunCommandAction {
                command: PathBuf::from("/path/to/command"),
                args: vec!["arg1".to_owned(), "arg2".to_owned()],
                cwd: Some(PathBuf::from("/path/to/cwd")),
                direction: Some(Direction::Right),
                hold_on_close: true,
                hold_on_start: true,
                originating_plugin: Some(OriginatingPlugin {
                    generation: Some(123),
                    plugin_id: yinz_types::internal_ids::PluginId::new(1),
                    client_id: ClientId::new(2),
                    context: demo_context.clone(),
                }),
                use_terminal_title: false,
                target: Default::default(),
                remote_default_shell: false,
                use_default_shell: false,
            }),
            pane_name: Some("my_pane_name".to_owned()),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewStackedPane {
            command: None,
            pane_name: None,
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::TogglePaneEmbedOrFloating,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ToggleFloatingPanes,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::CloseFocus,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::PaneNameInput {
            input: "name input".as_bytes().to_vec(),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::UndoRenamePane,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::RenamePaneByPaneId {
            pane_id: None,
            name: "spark".as_bytes().to_vec(),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::RenamePaneByPaneId {
            pane_id: None,
            name: "x".as_bytes().to_vec(),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: Some(PathBuf::from("custom-layout")),
            unresolved_layout_dir: None,
            tiled_layout: None,
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout::default()),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                children_split_direction: SplitDirection::Vertical,
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                children_split_direction: SplitDirection::Horizontal,
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                children_split_direction: SplitDirection::Horizontal,
                name: Some("tiled_layout_name".to_owned()),
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                children: vec![
                    TiledPaneLayout {
                        name: Some("first_item_in_vec".to_owned()),
                        ..Default::default()
                    },
                    TiledPaneLayout {
                        name: Some("second_item_in_vec".to_owned()),
                        ..Default::default()
                    },
                    TiledPaneLayout {
                        name: Some("third_item_in_vec".to_owned()),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                split_size: Some(SplitSize::Fixed(1)),
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                split_size: Some(SplitSize::Percent(50)),
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                run: Some(Run::Plugin(RunPluginOrAlias::RunPlugin(
                    RunPlugin::default()
                ))),
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                run: Some(Run::Plugin(RunPluginOrAlias::RunPlugin(RunPlugin {
                    _allow_exec_host_cmd: true,
                    ..Default::default()
                }))),
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                run: Some(Run::Plugin(RunPluginOrAlias::RunPlugin(RunPlugin {
                    location: RunPluginLocation::File(PathBuf::from("/my/plugin/location")),
                    ..Default::default()
                }))),
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                run: Some(Run::Plugin(RunPluginOrAlias::RunPlugin(RunPlugin {
                    location: RunPluginLocation::Yinz(PluginTag::new("my_plugin_tag")),
                    ..Default::default()
                }))),
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                run: Some(Run::Plugin(RunPluginOrAlias::RunPlugin(RunPlugin {
                    configuration: PluginUserConfiguration::new(demo_context.clone()),
                    ..Default::default()
                }))),
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                run: Some(Run::Plugin(RunPluginOrAlias::RunPlugin(RunPlugin {
                    configuration: PluginUserConfiguration::new(demo_context.clone()),
                    ..Default::default()
                }))),
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                run: Some(Run::Plugin(RunPluginOrAlias::RunPlugin(RunPlugin {
                    configuration: PluginUserConfiguration::new(empty_context.clone()),
                    ..Default::default()
                }))),
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                run: Some(Run::Plugin(RunPluginOrAlias::RunPlugin(RunPlugin {
                    initial_cwd: Some(PathBuf::from("/initial/cwd")),
                    ..Default::default()
                }))),
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                run: Some(Run::Plugin(RunPluginOrAlias::Alias(PluginAlias::default()))),
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                run: Some(Run::Plugin(RunPluginOrAlias::Alias(PluginAlias {
                    name: "alias name".to_owned(),
                    configuration: Some(PluginUserConfiguration::new(demo_context.clone())),
                    initial_cwd: Some(PathBuf::from("initial_cwd")),
                    run_plugin: Some(RunPlugin::default()),
                }))),
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                run: Some(Run::Command(RunCommand {
                    resume_agent: None,
                    agent_theme: None,
                    command: PathBuf::from("/path/to/command"),
                    args: vec![],
                    cwd: None,
                    hold_on_close: false,
                    hold_on_start: false,
                    originating_plugin: None,
                    use_terminal_title: true,
                    target: Default::default(),
                    remote_default_shell: false,
                    require_cwd: false,
                    project_directory: None,
                })),
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                run: Some(Run::Command(RunCommand {
                    resume_agent: None,
                    agent_theme: None,
                    command: PathBuf::from("/path/to/command"),
                    args: vec!["arg1".to_owned(), "arg2".to_owned(), "arg3".to_owned()],
                    cwd: Some(PathBuf::from("/path/to/cwd")),
                    hold_on_close: true,
                    hold_on_start: true,
                    originating_plugin: Some(OriginatingPlugin {
                        generation: Some(123),
                        plugin_id: yinz_types::internal_ids::PluginId::new(11),
                        client_id: ClientId::new(22),
                        context: empty_context.clone(),
                    }),
                    use_terminal_title: true,
                    target: Default::default(),
                    remote_default_shell: false,
                    require_cwd: false,
                    project_directory: None,
                })),
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                run: Some(Run::EditFile(PathBuf::from("/path/to/file"), None, None)),
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                run: Some(Run::EditFile(
                    PathBuf::from("/path/to/file"),
                    Some(10),
                    Some(PathBuf::from("/path"))
                )),
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(TiledPaneLayout {
                run: Some(Run::Cwd(PathBuf::from("/path/to/cwd"))),
                ..Default::default()
            }),
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: None,
            floating_layouts: vec![
                FloatingPaneLayout {
                    pane_tabs: None,
                    name: Some("first floating layout".to_owned()),
                    ..Default::default()
                },
                FloatingPaneLayout {
                    pane_tabs: None,
                    name: Some("third floating layout".to_owned()),
                    height: Some(PercentOrFixed::Percent(10)),
                    width: Some(PercentOrFixed::Fixed(20)),
                    x: Some(PercentOrFixed::Percent(30)),
                    y: Some(PercentOrFixed::Percent(40)),
                    pinned: Some(true),
                    borderless: None,
                    exclude_from_sync: Some(true),
                    run: Some(Run::Cwd(PathBuf::from("/path/to/cwd"))),
                    focus: Some(true),
                    already_running: true,
                    pane_initial_contents: Some("pane_initial_contents".to_owned()),
                    logical_position: Some(15),
                    metadata: [("swamp.issue".into(), serde_json::json!({"id": 41}))].into(),
                    default_fg: None,
                    default_bg: None,
                },
                FloatingPaneLayout {
                    name: Some("third floating layout".to_owned()),
                    ..Default::default()
                },
                FloatingPaneLayout::default(),
            ],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: None,
            floating_layouts: vec![],
            swap_tiled_layouts: Some(vec![
                swap_tiled_layouts_1.clone(),
                swap_tiled_layouts_2.clone(),
                swap_tiled_layouts_3.clone()
            ]),
            swap_floating_layouts: Some(vec![
                swap_floating_layouts_1,
                swap_floating_layouts_2,
                swap_floating_layouts_3
            ]),
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: None,
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: Some("tab_name".to_owned()),
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: None,
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: true,
            cwd: Some(PathBuf::from("relative/path/to/cwd")),
            initial_panes: None,
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: None,
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: true,
            cwd: None,
            initial_panes: Some(vec![
                CommandOrPlugin::Command(RunCommandAction {
                    command: PathBuf::from("/path/to/command"),
                    args: vec![],
                    cwd: None,
                    direction: None,
                    hold_on_close: false,
                    hold_on_start: false,
                    originating_plugin: None,
                    use_terminal_title: false,
                    target: Default::default(),
                    remote_default_shell: false,
                    use_default_shell: false,
                }),
                CommandOrPlugin::Plugin(RunPluginOrAlias::RunPlugin(RunPlugin::default())),
            ]),
            first_pane_unblock_condition: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::OverrideLayout {
            tabs: vec![],
            retain_existing_terminal_panes: false,
            retain_existing_plugin_panes: false,
            apply_only_to_active_tab: false,
            unresolved_layout: None,
            layout_source: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NoOp,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::GoToNextTab,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::GoToPreviousTab,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::CloseTab,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::GoToTab {
            index: TabNumber::new(0)
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::GoToTabName {
            name: "tab_name".to_owned(),
            create: false,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::GoToTabName {
            name: "tab_name".to_owned(),
            create: true,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ToggleTab,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::TabNameInput {
            input: "my cool tab_name".as_bytes().to_vec(),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::UndoRenameTab,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::MoveTab {
            direction: Direction::Right,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::Run {
            command: RunCommandAction {
                command: PathBuf::from("/path/to/command"),
                args: vec![],
                cwd: None,
                direction: None,
                hold_on_close: false,
                hold_on_start: false,
                originating_plugin: None,
                use_terminal_title: false,
                target: Default::default(),
                remote_default_shell: false,
                use_default_shell: false,
            },
            near_current_pane: false,
            no_focus: false,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::Detach,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::SetDarkTheme,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::SetLightTheme,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ToggleTheme,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::LaunchOrFocusPlugin {
            plugin: RunPluginOrAlias::RunPlugin(RunPlugin::default()),
            should_float: true,
            move_to_focused_tab: true,
            should_open_in_place: true,
            close_replaced_pane: false,
            skip_cache: true,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::LaunchOrFocusPlugin {
            plugin: RunPluginOrAlias::Alias(PluginAlias::default()),
            should_float: false,
            move_to_focused_tab: false,
            should_open_in_place: false,
            close_replaced_pane: false,
            skip_cache: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::LaunchPlugin {
            plugin: RunPluginOrAlias::RunPlugin(RunPlugin::default()),
            should_float: true,
            should_open_in_place: true,
            close_replaced_pane: false,
            skip_cache: true,
            cwd: None,
            no_focus: true,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::LaunchPlugin {
            plugin: RunPluginOrAlias::Alias(PluginAlias::default()),
            should_float: false,
            should_open_in_place: false,
            close_replaced_pane: false,
            skip_cache: false,
            cwd: Some(PathBuf::from("/path/to/cwd")),
            no_focus: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::MouseEvent {
            event: MouseEvent {
                event_type: MouseEventType::Motion,
                left: true,
                right: true,
                middle: true,
                wheel_up: true,
                wheel_down: true,
                wheel_left: true,
                wheel_right: true,
                wheel_lines: 7,
                shift: true,
                alt: true,
                ctrl: true,
                position: Position::new(-10, 0),
            }
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::MouseEvent {
            event: MouseEvent {
                event_type: MouseEventType::Press,
                left: true,
                right: true,
                middle: true,
                wheel_up: true,
                wheel_down: true,
                wheel_left: true,
                wheel_right: true,
                wheel_lines: 7,
                shift: true,
                alt: true,
                ctrl: true,
                position: Position::new(-10, 0),
            }
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::MouseEvent {
            event: MouseEvent {
                event_type: MouseEventType::Release,
                left: true,
                right: true,
                middle: true,
                wheel_up: true,
                wheel_down: true,
                wheel_left: true,
                wheel_right: true,
                wheel_lines: 7,
                shift: true,
                alt: true,
                ctrl: true,
                position: Position::new(10, 0),
            }
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::Copy,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::Confirm,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::Deny,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::SkipConfirm {
            action: Box::new(Action::Quit)
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::SearchInput {
            input: "my_search_input".as_bytes().to_vec(),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::Search {
            direction: SearchDirection::Up,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::Search {
            direction: SearchDirection::Down,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::SearchToggleOption {
            option: SearchOption::CaseSensitivity,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::SearchToggleOption {
            option: SearchOption::WholeWord,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::SearchToggleOption {
            option: SearchOption::Wrap,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ToggleMouseMode,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::PreviousSwapLayout,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NextSwapLayout,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::QueryTabNames,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTiledPluginPane {
            plugin: RunPluginOrAlias::Alias(PluginAlias::default()),
            pane_name: Some("my_pane_name".to_owned()),
            skip_cache: false,
            cwd: Some(PathBuf::from("relative/path/to/cwd")),
            no_focus: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewFloatingPluginPane {
            plugin: RunPluginOrAlias::RunPlugin(RunPlugin::default()),
            pane_name: Some("my_pane_name".to_owned()),
            skip_cache: true,
            cwd: Some(PathBuf::from("relative/path/to/cwd")),
            placement: NewPanePlacement::Floating(None),
            no_focus: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewFloatingPluginPane {
            plugin: RunPluginOrAlias::Alias(PluginAlias::default()),
            pane_name: Some("my_pane_name".to_owned()),
            skip_cache: true,
            cwd: Some(PathBuf::from("relative/path/to/cwd")),
            placement: NewPanePlacement::Floating(FloatingPaneCoordinates::new(
                Some("10".to_owned()),
                Some("10%".to_owned()),
                None,
                None,
                Some(true),
                Some(false),
            )),
            no_focus: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewInPlacePluginPane {
            pane_id_to_replace: None,
            plugin: RunPluginOrAlias::Alias(PluginAlias::default()),
            pane_name: Some("my_pane_name".to_owned()),
            skip_cache: true,
            close_replaced_pane: false,
            no_focus: false,
            tab_id: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTiledPane {
            direction: Some(Direction::Right),
            command: None,
            pane_name: None,
            near_current_pane: false,
            no_focus: false,
            borderless: None,
            tab_id: Some(TabId::new(3)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewFloatingPane {
            command: None,
            pane_name: None,
            placement: NewPanePlacement::Floating(None),
            near_current_pane: false,
            no_focus: false,
            tab_id: Some(TabId::new(5)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewStackedPane {
            command: None,
            pane_name: None,
            near_current_pane: false,
            no_focus: false,
            tab_id: Some(TabId::new(2)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewBlockingPane {
            placement: NewPanePlacement::Tiled {
                direction: None,
                borderless: None
            },
            pane_name: None,
            command: None,
            unblock_condition: None,
            near_current_pane: false,
            no_focus: false,
            tab_id: Some(TabId::new(1)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewBlockingPane {
            placement: NewPanePlacement::Tiled {
                direction: None,
                borderless: None
            },
            pane_name: None,
            command: None,
            unblock_condition: Some(UnblockCondition::OnExitFailure),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        },
        terminal_id: None,
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::EditFile {
            payload: OpenFilePayload {
                path: PathBuf::from("/file/path"),
                line_number: None,
                cwd: None,
                originating_plugin: None,
            },
            direction: None,
            floating: false,
            in_place: false,
            close_replaced_pane: false,
            start_suppressed: false,
            placement: NewPanePlacement::Floating(None),
            near_current_pane: false,
            no_focus: false,
            tab_id: Some(TabId::new(4)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewInPlacePane {
            command: None,
            pane_name: None,
            near_current_pane: false,
            no_focus: false,
            pane_id_to_replace: None,
            close_replaced_pane: false,
            tab_id: Some(TabId::new(7)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::LaunchOrFocusPlugin {
            plugin: RunPluginOrAlias::RunPlugin(RunPlugin::default()),
            should_float: true,
            move_to_focused_tab: false,
            should_open_in_place: false,
            close_replaced_pane: false,
            skip_cache: false,
            tab_id: Some(TabId::new(2)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::LaunchPlugin {
            plugin: RunPluginOrAlias::RunPlugin(RunPlugin::default()),
            should_float: false,
            should_open_in_place: false,
            close_replaced_pane: false,
            skip_cache: false,
            cwd: None,
            no_focus: false,
            tab_id: Some(TabId::new(6)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewTiledPluginPane {
            plugin: RunPluginOrAlias::RunPlugin(RunPlugin::default()),
            pane_name: None,
            skip_cache: false,
            cwd: None,
            no_focus: false,
            tab_id: Some(TabId::new(1)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewFloatingPluginPane {
            plugin: RunPluginOrAlias::RunPlugin(RunPlugin::default()),
            pane_name: None,
            skip_cache: false,
            cwd: None,
            placement: NewPanePlacement::Floating(None),
            no_focus: false,
            tab_id: Some(TabId::new(3)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NewInPlacePluginPane {
            pane_id_to_replace: Some(PaneId::Plugin(yinz_types::internal_ids::PluginId::new(7))),
            plugin: RunPluginOrAlias::RunPlugin(RunPlugin::default()),
            pane_name: None,
            skip_cache: false,
            close_replaced_pane: false,
            no_focus: false,
            tab_id: Some(TabId::new(2)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::StartOrReloadPlugin {
            plugin: RunPluginOrAlias::Alias(PluginAlias::default()),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::CloseTerminalPane {
            pane_id: yinz_types::internal_ids::TerminalId::new(11)
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ClosePluginPane {
            pane_id: yinz_types::internal_ids::PluginId::new(12)
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::FocusTerminalPaneWithId {
            pane_id: yinz_types::internal_ids::TerminalId::new(12),
            should_float_if_hidden: false,
            should_be_in_place_if_hidden: false,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::FocusTerminalPaneWithId {
            pane_id: yinz_types::internal_ids::TerminalId::new(12),
            should_float_if_hidden: true,
            should_be_in_place_if_hidden: false,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::FocusPluginPaneWithId {
            pane_id: yinz_types::internal_ids::PluginId::new(12),
            should_float_if_hidden: false,
            should_be_in_place_if_hidden: true,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::FocusPluginPaneWithId {
            pane_id: yinz_types::internal_ids::PluginId::new(12),
            should_float_if_hidden: true,
            should_be_in_place_if_hidden: false,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::RenameTerminalPane {
            pane_id: yinz_types::internal_ids::TerminalId::new(12),
            name: "terminal_pane_new_name".as_bytes().to_vec(),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::RenamePluginPane {
            pane_id: yinz_types::internal_ids::PluginId::new(12),
            name: "plugin_pane_new_name".as_bytes().to_vec(),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::RenameTab {
            tab_index: TabNumber::new(11),
            name: "tab_new_name".as_bytes().to_vec(),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::BreakPane,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::MovePaneToPreviousTabGroup,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::MovePaneToNextTabGroup,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::BreakPaneRight,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::BreakPaneLeft,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::RenameSession {
            name: "new_session_name".to_owned().into(),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::CliPipe {
            focus_plugin: false,
            pipe_id: "pipe_id_name".to_owned(),
            name: None,
            payload: None,
            args: None,
            plugin: None,
            configuration: None,
            launch_new: false,
            skip_cache: false,
            floating: None,
            in_place: None,
            cwd: None,
            pane_title: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::CliPipe {
            focus_plugin: true,
            pipe_id: "pipe_id_name".to_owned(),
            name: Some("pipe_name".to_owned()),
            payload: Some("pipe_payload".to_owned()),
            args: Some(demo_context.clone()),
            plugin: Some("yinz:status-bare".to_owned()),
            configuration: Some(demo_context.to_owned()),
            launch_new: true,
            skip_cache: true,
            floating: Some(true),
            in_place: Some(false),
            cwd: Some(PathBuf::from("/path/to/cwd")),
            pane_title: Some("pane_title".to_owned()),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::KeybindPipe {
            plugin_id: None,
            name: None,
            payload: None,
            args: None,
            plugin: None,
            configuration: None,
            launch_new: false,
            skip_cache: false,
            floating: None,
            in_place: None,
            cwd: None,
            pane_title: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::KeybindPipe {
            plugin_id: Some(yinz_types::internal_ids::PluginId::new(112)),
            name: Some("pipe_name".to_owned()),
            payload: Some("pipe_payload".to_owned()),
            args: Some(demo_context.clone()),
            plugin: Some("yinz:status-bare".to_owned()),
            configuration: Some(demo_context.to_owned()),
            launch_new: true,
            skip_cache: true,
            floating: Some(true),
            in_place: Some(false),
            cwd: Some(PathBuf::from("/path/to/cwd")),
            pane_title: Some("pane_title".to_owned()),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ListClients,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::TogglePanePinned,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::StackPanes { pane_ids: vec![] },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::StackPanes {
            pane_ids: vec![
                PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(0)),
                PaneId::Plugin(yinz_types::internal_ids::PluginId::new(1)),
                PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(2)),
                PaneId::Plugin(yinz_types::internal_ids::PluginId::new(3))
            ],
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ChangeFloatingPaneCoordinates {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(0)),
            coordinates: FloatingPaneCoordinates::new(
                None,
                None,
                None,
                Some("10%".to_owned()),
                Some(false),
                Some(false),
            )
            .unwrap(),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ChangeFloatingPaneCoordinates {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(0)),
            coordinates: FloatingPaneCoordinates::new(
                None,
                None,
                None,
                Some("10%".to_owned()),
                Some(false),
                Some(true),
            )
            .unwrap(),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::TogglePaneInGroup,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ToggleGroupMarking,
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::SetPaneAgent {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(3)),
            agent: Some(AgentInfo {
                kind: "pi".to_owned(),
                state: AgentState::Waiting,
                source: AgentSource::Reported,
                detail: None,
                waiting_on: Some("Continue?".to_owned()),
                wait_reason: Some(yinz_types::agent::AgentWaitReason::Question),
                wait_needs_a_person: true,
                cwd: Some("/work".to_owned()),
                session_id: Some("s1".to_owned()),
                run_id: Some("pi:s1".to_owned()),
            }),
        },
        terminal_id: None,
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::Reconfigure {
            config: "hooks {\n    agent_exit \"\"\n}\n".to_owned(),
            write_to_disk: true,
        },
        terminal_id: None,
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::SetPaneAgent {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(3)),
            agent: None,
        },
        terminal_id: None,
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::SetPaneColor {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(0)),
            fg: Some("#00e000".to_owned()),
            bg: Some("#001a3a".to_owned()),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::SetPaneColor {
            pane_id: PaneId::Plugin(yinz_types::internal_ids::PluginId::new(2)),
            fg: None,
            bg: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Paste("café\n東京\t🦀".into()));
    test_client_roundtrip!(ClientToServerMsg::Paste(String::new()));
    test_client_roundtrip!(ClientToServerMsg::Text("café東京🦀".into()));
    test_client_roundtrip!(ClientToServerMsg::Text(String::new()));
    test_client_roundtrip!(ClientToServerMsg::StructuredRenderSupport { supported: true });
    test_client_roundtrip!(ClientToServerMsg::NativeRenderRequest(
        yinz_types::render_negotiation::Request::Withdraw
    ));
    test_client_roundtrip!(ClientToServerMsg::RenderFrameAck { seq: u64::MAX });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::PageDown,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::PageDown,
            key_modifiers: demo_modifiers_1,
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::PageDown,
            key_modifiers: demo_modifiers_2,
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::PageDown,
            key_modifiers: demo_modifiers_3,
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::PageDown,
            key_modifiers: demo_modifiers_4,
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::PageUp,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::Down,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::Up,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::Right,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::Home,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::End,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::Backspace,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::Delete,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::Insert,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::Tab,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::Esc,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::Enter,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::CapsLock,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::ScrollLock,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::NumLock,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::PrintScreen,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::Pause,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::Menu,
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::F(1),
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::F(2),
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::F(3),
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::F(4),
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::F(5),
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::F(6),
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::F(7),
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::F(8),
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::F(9),
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::F(10),
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::F(11),
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::F(12),
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::Key {
        key: KeyWithModifier {
            bare_key: BareKey::Char('a'),
            key_modifiers: BTreeSet::new(),
        },
        raw_bytes: "raw_bytes".as_bytes().to_vec(),
        is_kitty_keyboard_protocol: false,
    });
    test_client_roundtrip!(ClientToServerMsg::SubscribeToEvents {
        event_types: vec!["agent_lifecycle".into(), "PaneUpdate".into()],
        options: crate::ipc::EventSubscription {
            panes: vec!["terminal_7".into()],
            projects: vec!["yinz".into()],
            kinds: vec!["codex".into(), "claude".into()],
            lifecycle_types: vec!["turn_completed".into()],
            cursor: Some("saved".into()),
        },
    });
    test_client_roundtrip!(ClientToServerMsg::SubscribeToEvents {
        options: Default::default(),
        event_types: vec![],
    });
    test_client_roundtrip!(ClientToServerMsg::SubscribeToEvents {
        options: Default::default(),
        event_types: vec!["PaneUpdate".to_owned(), "cwd_changed".to_owned()],
    });
    test_client_roundtrip!(ClientToServerMsg::PluginRequest {
        request_id: "lifecycle".into(),
        request: yinz_types::cli::PluginRequest {
            operation: yinz_types::cli::PluginOperation::Reload,
            target: Some("plugin_10".into()),
            configuration: Some(BTreeMap::from([("shared".into(), "true".into())])),
            fallback: None,
            candidates: vec![],
            caller: Some(yinz_types::internal_ids::TerminalId::new(7)),
        }
    });
    for target in [None, Some("Ctrl y".to_owned())] {
        test_client_roundtrip!(ClientToServerMsg::PluginRequest {
            request_id: "keys".into(),
            request: yinz_types::cli::PluginRequest {
                operation: yinz_types::cli::PluginOperation::Keys,
                target: target.clone(),
                configuration: None,
                fallback: None,
                candidates: vec![],
                caller: None,
            }
        });
    }
    for (client, plugin) in [(None, None), (Some(3), Some(7))] {
        test_server_roundtrip!(ServerToClientMsg::PluginResponse {
            request_id: "keys".into(),
            result: Ok(yinz_types::cli::PluginResponse {
                key_bindings: Some(yinz_types::cli::KeyBindings {
                    client: client.map(yinz_types::internal_ids::ClientId::new),
                    keys: vec![yinz_types::cli::KeyBinding {
                        mode: "normal".into(),
                        key: "Ctrl y".into(),
                        actions: vec![
                            serde_json::json!("Quit"),
                            serde_json::json!({"AddedLater": {"value": 1}}),
                        ],
                        plugin: plugin.map(yinz_types::internal_ids::PluginId::new),
                    }],
                }),
                ..Default::default()
            })
        });
    }
    test_server_roundtrip!(ServerToClientMsg::PluginResponse {
        request_id: "lifecycle".into(),
        result: Ok(yinz_types::cli::PluginResponse::default())
    });
    test_server_roundtrip!(ServerToClientMsg::PluginResponse {
        request_id: "list".into(),
        result: Ok(yinz_types::cli::PluginResponse {
            plugins: vec![yinz_types::cli::PluginStatus {
                runner_name: None,
                runner_version: None,
                protocol_version: None,
                id: yinz_types::internal_ids::PluginId::new(7),
                location: "file:///plugins/keys/plugin.kdl".into(),
                configuration: Default::default(),
                background: true,
                shared: false,
                clients: vec![yinz_types::internal_ids::ClientId::new(3)],
                state: yinz_types::cli::PluginState::Running,
                pending_permissions: vec![],
                latest_error: None,
                pane: Some(false),
                commands: vec![],
                subscriptions: vec!["InterceptedKeyPress".into()],
                permissions: Some(vec!["InterceptInput".into()]),
            }],
            hooks: Some(BTreeMap::from([(
                "agent_exit".into(),
                "yinz:agent-exit".into()
            )])),
            key_interceptors: Some(BTreeMap::from([(
                yinz_types::internal_ids::ClientId::new(3),
                yinz_types::internal_ids::PluginId::new(7)
            )])),
            ..Default::default()
        })
    });
    test_server_roundtrip!(ServerToClientMsg::PluginResponse {
        request_id: "lifecycle".into(),
        result: Err("not loaded; use plugins start".into())
    });
    test_client_roundtrip!(ClientToServerMsg::DataRequest {
        request_id: "catalog".into(),
        request: yinz_types::cli::DataRequest::Catalog { namespace: None }
    });
    test_client_roundtrip!(ClientToServerMsg::DataRequest {
        request_id: "fetch".into(),
        request: yinz_types::cli::DataRequest::Fetch(
            yinz_types::plugin_data::FetchRequest::entity("item")
                .in_namespace("plugin:file:/test.scm")
        )
    });
    test_client_roundtrip!(ClientToServerMsg::DataRequest {
        request_id: "count".into(),
        request: yinz_types::cli::DataRequest::Count(
            yinz_types::plugin_data::FetchRequest::entity("item").in_namespace("shared:fixture")
        )
    });
    test_client_roundtrip!(ClientToServerMsg::DataRequest {
        request_id: "apply".into(),
        request: yinz_types::cli::DataRequest::Apply {
            namespace: "shared:fixture".into(),
            mutations: vec![yinz_types::plugin_data::Mutation::put("item")
                .set("text", "hello\nworld")
                .build()]
        }
    });
    test_server_roundtrip!(ServerToClientMsg::DataResponse {
        request_id: "reply".into(),
        result: Ok("{\"rows\":[]}".into())
    });
    test_server_roundtrip!(ServerToClientMsg::DataResponse {
        request_id: "reply".into(),
        result: Err("conflict".into())
    });
    test_client_roundtrip!(ClientToServerMsg::ClientExited);
    test_client_roundtrip!(ClientToServerMsg::SignalQuit);
    test_client_roundtrip!(ClientToServerMsg::KillSession);
    test_client_roundtrip!(ClientToServerMsg::KillSessionWithCompletion {
        report_progress: false
    });
    test_client_roundtrip!(ClientToServerMsg::KillSessionWithCompletion {
        report_progress: true
    });
    test_client_roundtrip!(ClientToServerMsg::QuerySessionRun);
    test_client_roundtrip!(ClientToServerMsg::ConnStatus);
    test_client_roundtrip!(ClientToServerMsg::RequestSessionList);
    test_client_roundtrip!(ClientToServerMsg::HostTerminalFocusChanged { focused: true });
    test_client_roundtrip!(ClientToServerMsg::HostTerminalFocusChanged { focused: false });
    test_client_roundtrip!(ClientToServerMsg::HostTerminalParked);
    test_client_roundtrip!(ClientToServerMsg::HostTerminalShown { focused: true });
    test_client_roundtrip!(ClientToServerMsg::HostTerminalShown { focused: false });
    test_client_roundtrip!(ClientToServerMsg::ModifiersHeld {
        modifiers: BTreeSet::new(),
    });
    test_client_roundtrip!(ClientToServerMsg::ModifiersHeld {
        modifiers: [KeyModifier::Alt, KeyModifier::Ctrl].into_iter().collect(),
    });
    test_client_roundtrip!(ClientToServerMsg::SubscribeToPaneRenders {
        pane_ids: vec![
            PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
            PaneId::Plugin(yinz_types::internal_ids::PluginId::new(2))
        ],
        scrollback: Some(100),
        ansi: false,
    });
    test_client_roundtrip!(ClientToServerMsg::SubscribeToPaneRenders {
        pane_ids: vec![PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(
            0
        ))],
        scrollback: None,
        ansi: false,
    });
    test_client_roundtrip!(ClientToServerMsg::SubscribeToPaneRenders {
        pane_ids: vec![PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(
            1
        ))],
        scrollback: Some(0),
        ansi: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ScrollUpByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ScrollUpByPaneId {
            pane_id: PaneId::Plugin(yinz_types::internal_ids::PluginId::new(5)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ScrollDownByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(2)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ScrollToTopByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ScrollToBottomByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::PageScrollUpByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::PageScrollDownByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::HalfPageScrollUpByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::HalfPageScrollDownByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ResizeByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
            resize: Resize::Increase,
            direction: Some(Direction::Left),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ResizeByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
            resize: Resize::Decrease,
            direction: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::MovePaneByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(3)),
            direction: Some(Direction::Up),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::MovePaneByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(3)),
            direction: None,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::MovePaneBackwardsByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ClearScreenByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::EditScrollbackByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
            ansi: false,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::DumpScreen {
            file_path: Some("/path".to_owned()),
            include_scrollback: true,
            pane_id: None,
            ansi: true,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::EditScrollback { ansi: true },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::EditScrollbackByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
            ansi: true,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ToggleFocusFullscreenByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ToggleFocusNoUiFullscreenByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::TogglePaneEmbedOrFloatingByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::CloseFocusByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::RenamePaneByPaneId {
            pane_id: Some(PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(
                1
            ))),
            name: "test-name".as_bytes().to_vec(),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::UndoRenamePaneByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::TogglePanePinnedByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::FocusPaneByPaneId {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::UndoRenameTabByTabId { id: TabId::new(5) },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ToggleActiveSyncTabByTabId { id: TabId::new(2) },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::ToggleFloatingPanesByTabId { id: TabId::new(0) },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::PreviousSwapLayoutByTabId { id: TabId::new(1) },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::NextSwapLayoutByTabId { id: TabId::new(3) },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::MoveTabByTabId {
            id: TabId::new(1),
            direction: Direction::Left,
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::SetPaneFrameStyle(PaneFrameStyle::Full),
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::SetPaneFrameStyle(PaneFrameStyle::Titles),
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: Action::SetPaneFrameStyle(PaneFrameStyle::None),
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::AttachWatcherClient {
        terminal_size: Size { rows: 24, cols: 80 },
    });
    test_client_roundtrip!(ClientToServerMsg::AttachWatcherClient {
        terminal_size: Size { rows: 0, cols: 0 },
    });
    test_client_roundtrip!(ClientToServerMsg::DesktopNotificationResponse { raw_bytes: vec![] });
    // as with ForwardedReplyFromHost below, the payload is raw terminal bytes and must survive
    // protobuf's string-vs-bytes distinction unchanged
    test_client_roundtrip!(ClientToServerMsg::DesktopNotificationResponse {
        raw_bytes: (0u8..=255u8).collect(),
    });
    test_client_roundtrip!(ClientToServerMsg::ForwardedReplyFromHost {
        token: 0,
        reply_bytes: vec![],
    });
    test_client_roundtrip!(ClientToServerMsg::ForwardedReplyFromHost {
        token: 42,
        reply_bytes: b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\".to_vec(),
    });
    test_client_roundtrip!(ClientToServerMsg::ForwardedReplyFromHost {
        token: u32::MAX,
        reply_bytes: (0u8..=255u8).collect(),
    });
    // Guard against protobuf string-vs-bytes encoding regressions: a
    // payload mixing NULs, ESC, and CSI framing must round-trip
    // byte-for-byte or the pane will receive corrupt terminal data.
    test_client_roundtrip!(ClientToServerMsg::ForwardedReplyFromHost {
        token: 17,
        reply_bytes: vec![
            0x00, 0x1b, b'[', b'?', b'6', b'2', b';', b'1', b';', b'6', b'c', 0x00, 0x1b, b']',
            b'1', b'1', b';', b'r', b'g', b'b', b':', b'f', b'f', b'f', b'f', b'/', b'f', b'f',
            b'f', b'f', b'/', b'f', b'f', b'f', b'f', 0x07, 0xff, 0x00,
        ],
    });
    test_client_roundtrip!(ClientToServerMsg::HostTerminalThemeChanged {
        mode: HostTerminalThemeMode::Dark,
    });
    test_client_roundtrip!(ClientToServerMsg::HostTerminalThemeChanged {
        mode: HostTerminalThemeMode::Light,
    });
    test_client_roundtrip!(ClientToServerMsg::NestedSessionFrameFromHost {
        payload_bytes: vec![],
    });
    test_client_roundtrip!(ClientToServerMsg::NestedSessionFrameFromHost {
        payload_bytes: (0u8..=255u8).collect(),
    });
}

/// The part of `test_server_messages` that covers an update's reply. It is also a test of its own,
/// so that a filter on that name selects it.
#[test]
fn test_server_messages_name_loading_plugins() {
    use yinz_types::session_update;
    for result in [
        Ok(serde_json::json!({"state": "preparing", "clients": [7, 42]})),
        Err("operation cancelled".into()),
    ] {
        for loading_plugins in [vec![], vec!["plugin_7 (yinz:link)".into()]] {
            test_server_roundtrip!(ServerToClientMsg::SessionUpdateReply(
                session_update::Reply {
                    token: "reply-token".into(),
                    operation: "operation".into(),
                    result: result.clone(),
                    loading_plugins,
                }
            ));
        }
    }
    // A server from before it named the plugins an update waits for.
    let older = serde_json::json!({"token": "t", "operation": "o", "result": {"Ok": null}});
    let reply: session_update::Reply = serde_json::from_value(older.clone()).unwrap();
    assert!(reply.loading_plugins.is_empty());
    assert_eq!(serde_json::to_value(reply).unwrap(), older);
}

fn test_server_messages() {
    use yinz_types::update_client;
    test_server_roundtrip!(ServerToClientMsg::WarpAdoptionFailed(
        yinz_types::data::WarpAdoptionFailure {
            message: "adoption failed".into(),
            replay: vec![yinz_types::data::WarpReplay {
                control_socket: "/tmp/pane.sock".into(),
                buffered: vec![0, 255, 27]
            }],
        }
    ));
    for request in [
        update_client::ClientRequest::Participant(update_client::ParticipantRequest::Prepare {
            operation: "operation".into(),
            release: serde_json::json!({"version": "v2", "assets": ["yinz.tar.gz"]}),
        }),
        update_client::ClientRequest::Poll {
            token: "pending-token".into(),
        },
        update_client::ClientRequest::Ready {
            operation: "operation".into(),
            source_client: ClientId::new(42),
        },
        update_client::ClientRequest::Restart {
            native: None,
            operation: "operation".into(),
            source_client: ClientId::new(42),
            executable: "/opt/yinz".into(),
            target: SessionConnection {
                name: Some("session".into()),
                ..Default::default()
            },
        },
    ] {
        test_server_roundtrip!(ServerToClientMsg::UpdateRequest(update_client::Request {
            token: "request-token".into(),
            request,
        }));
    }
    test_server_messages_name_loading_plugins();

    use yinz_types::session_destination::*;
    test_server_roundtrip!(ServerToClientMsg::NativeRenderResult(
        yinz_types::render_negotiation::Decision::Withdrawn(1)
    ));
    test_server_roundtrip!(ServerToClientMsg::RenderFrame {
        frame: vec![0, 1, 255]
    });
    test_server_roundtrip!(ServerToClientMsg::RepaintComplete);
    test_server_roundtrip!(ServerToClientMsg::DesktopNotification {
        content: "\x1b]99;i=notification:p=body;done\x07".into(),
    });
    test_server_roundtrip!(ServerToClientMsg::OpenUrl {
        url: "https://example.com/?a=1".into(),
    });
    test_server_roundtrip!(ServerToClientMsg::ClipboardUpdate {
        content: "\x1b]52;c;Y29weQ==\x07".into(),
    });
    for request in [
        ClientRequest::Inventory("opening".into()),
        ClientRequest::CancelAll,
        ClientRequest::Switch(SwitchRequest::Prepare {
            id: "switch".into(),
            target: SwitchTarget {
                destination: Destination::Remote("host-b".into()),
                name: "same".into(),
                saved: false,
            },
        }),
        ClientRequest::Switch(SwitchRequest::ListRemote {
            id: "listing".into(),
            host: "host-b".into(),
        }),
        ClientRequest::Switch(SwitchRequest::NewRemote {
            id: "new".into(),
            host: "host-b".into(),
            name: None,
        }),
        ClientRequest::Switch(SwitchRequest::ListBookmarks),
        ClientRequest::Switch(SwitchRequest::ManageBookmarks { refresh: true }),
        ClientRequest::Switch(SwitchRequest::AssignBookmark {
            bookmark: Bookmark {
                destination: Destination::Local,
                name: "current".into(),
                slot: 2,
            },
            expected: None,
        }),
        ClientRequest::Switch(SwitchRequest::MoveBookmark {
            bookmark: Bookmark {
                destination: Destination::Local,
                name: "current".into(),
                slot: 2,
            },
            slot: 9,
            expected: Some(Bookmark {
                destination: Destination::Remote("box".into()),
                name: "work".into(),
                slot: 9,
            }),
        }),
        ClientRequest::Switch(SwitchRequest::RemoveBookmark(Bookmark {
            destination: Destination::Local,
            name: "work".into(),
            slot: 4,
        })),
        ClientRequest::Switch(SwitchRequest::Status("switch".into())),
        ClientRequest::Switch(SwitchRequest::Cancel("switch".into())),
        ClientRequest::Switch(SwitchRequest::Commit("switch".into())),
    ] {
        test_server_roundtrip!(ServerToClientMsg::SessionRequest(Request {
            token: "client-token".into(),
            request
        }));
    }
    use yinz_types::agent::control::{AgentOutcome, AgentResponse, AgentStatus};
    let pane_id = PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7));
    let status = AgentStatus {
        program_status: Default::default(),
        pane_id,
        host_id: "host".into(),
        tab_id: None,
        target: Default::default(),
        session: "development".into(),
        agent: AgentInfo {
            kind: "codex".into(),
            state: AgentState::Waiting,
            source: AgentSource::Reported,
            detail: Some("approval".into()),
            waiting_on: Some("run command".into()),
            wait_reason: Some(yinz_types::agent::AgentWaitReason::Permission),
            wait_needs_a_person: true,
            cwd: Some("/repo/review-auth".into()),
            session_id: Some("conversation-7".into()),
            run_id: Some("run-7".into()),
        },
        cwd: Some("/repo/review-auth".into()),
        branch: Some("review-auth".into()),
        ready: false,
        not_ready_reason: Some(yinz_types::agent::control::NotReadyReason::NotIdle),
        status_available: true,
        prompt_supported: true,
        readiness: None,
        input_revision: None,
        is_suppressed: true,
        clear_draft_supported: false,
        background: true,
        background_tasks: vec!["bsi01ktyo".into()],
    };
    for outcome in [
        AgentOutcome::Ok,
        AgentOutcome::Steered,
        AgentOutcome::Submitted,
        AgentOutcome::Completed,
        AgentOutcome::NeedsInput,
        AgentOutcome::Failed,
        AgentOutcome::Interrupted,
        AgentOutcome::TimedOut,
        AgentOutcome::TargetChanged,
        AgentOutcome::TargetClosed,
        AgentOutcome::StatusUnavailable,
        AgentOutcome::Rejected,
        AgentOutcome::TargetNotFound,
        AgentOutcome::NotAgent,
        AgentOutcome::TargetExited,
    ] {
        test_server_roundtrip!(ServerToClientMsg::AgentControl(AgentResponse::new(outcome)));
        test_server_roundtrip!(ServerToClientMsg::AgentControl(AgentResponse {
            launch: None,
            server_instance: None,
            launch_features: vec!["pane-metadata".into()],
            prompt_kinds: Some(vec!["echo".into()]),
            retained_submission: None,
            closeout_target: None,
            controller_location: None,
            ownership_verified: None,
            watch_cursor: None,
            outcome,
            agents: vec![status.clone()],
            spawned: Some(yinz_types::agent::SpawnedAgent {
                pane_id,
                branch: Some("review-auth-2".into()),
                cwd: Some("/repo/review-auth-2".into()),
                requested_branch: Some("review-auth".into()),
                reused: true,
                occupied_by: vec![pane_id],
                tab_id: Some(TabId::new(7)),
                created_tab_id: Some(TabId::new(7)),
            }),
            restarted: Some(yinz_types::agent::control::RestartedAgent {
                pane_id,
                session_id: Some("conversation-7".into()),
                command: vec!["claude".into(), "--resume".into(), "conversation-7".into()],
            }),
            terminal: None,
            output: Some("Ready\n>".into()),
            launch_resources: None,
            usage: None,
            project: None,
            message: Some("approval required".into()),
            acknowledged: true,
            turn_id: Some("turn-7".into()),
            submission_id: Some("submission-7".into()),
            prompt_delivery: Some(yinz_types::agent::control::PromptDelivery::Started),
            unconfirmed_submission: Some("submission-6".into()),
            background: true,
            background_tasks: vec!["bsi01ktyo".into()],
        }));
    }
    for reason in [
        None,
        Some(yinz_types::agent::control::NotReadyReason::PromptUnsupported),
        Some(yinz_types::agent::control::NotReadyReason::NotIdle),
        Some(yinz_types::agent::control::NotReadyReason::PendingSubmission),
        Some(yinz_types::agent::control::NotReadyReason::UnconsumedInput),
    ] {
        test_server_roundtrip!(ServerToClientMsg::AgentControl(AgentResponse {
            agents: vec![AgentStatus {
                not_ready_reason: reason,
                ..status.clone()
            }],
            ..AgentResponse::default()
        }));
    }
    test_server_roundtrip!(ServerToClientMsg::SessionRun("run-1".into()));
    test_server_roundtrip!(ServerToClientMsg::KillSessionProgress);
    test_server_roundtrip!(ServerToClientMsg::KillSessionComplete { error: None });
    test_server_roundtrip!(ServerToClientMsg::KillSessionComplete {
        error: Some("cleanup failed".into())
    });
    test_server_roundtrip!(ServerToClientMsg::AgentReportAccepted {
        report_id: "00000000-0000-4000-8000-000000000001".into(),
    });
    test_server_roundtrip!(ServerToClientMsg::AgentReportRetry {
        report_id: "00000000-0000-4000-8000-000000000002".into(),
    });
    test_server_roundtrip!(ServerToClientMsg::Render {
        content: "Hello, World!".to_string(),
    });
    test_server_roundtrip!(ServerToClientMsg::Render {
        content: "".to_string(),
    });
    test_server_roundtrip!(ServerToClientMsg::Render {
        content: "x".repeat(10000),
    });
    test_server_roundtrip!(ServerToClientMsg::UnblockInputThread);
    test_server_roundtrip!(ServerToClientMsg::Connected {
        native_render_revision: None,
        warp_companions: true,
        warp_held_terminals: false,
        warp_agent_tracking: false,
        warp_pane_metadata: false,
        warp_terminal_state: 0,
        signal_quit: false,
        window_visibility: false,
        update_protocol: 0,
        server_version: String::new(),
        server_host: String::new(),
    });
    test_server_roundtrip!(ServerToClientMsg::Connected {
        native_render_revision: None,
        warp_companions: true,
        warp_held_terminals: true,
        warp_agent_tracking: true,
        warp_pane_metadata: true,
        warp_terminal_state: 2,
        signal_quit: true,
        window_visibility: true,
        update_protocol: 0,
        server_version: "0.1.2-alpha.7".into(),
        server_host: "server-box".into(),
    });
    test_server_roundtrip!(ServerToClientMsg::QueryTerminalSize);
    test_server_roundtrip!(ServerToClientMsg::ConfigFileUpdated);
    test_server_roundtrip!(ServerToClientMsg::SetMouseMode { enabled: false });
    test_server_roundtrip!(ServerToClientMsg::RenamedSession {
        name: "my-session".to_string().into(),
    });
    test_server_roundtrip!(ServerToClientMsg::UnblockCliPipeInput {
        pipe_name: "stdout".to_string(),
    });
    test_server_roundtrip!(ServerToClientMsg::CliPipeOutput {
        pipe_name: "stderr".to_string(),
        output: "Error occurred\n".to_string(),
    });
    test_server_roundtrip!(ServerToClientMsg::Exit {
        exit_reason: ExitReason::SessionEnded,
    });
    test_server_roundtrip!(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    test_server_roundtrip!(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Error("Something went wrong".to_string()),
    });
    test_server_roundtrip!(ServerToClientMsg::Exit {
        exit_reason: ExitReason::NormalDetached,
    });
    // A blocking pane's status rides in the message payload: both signs, and zero, have to
    // survive the trip so `yinz run --block-until-exit` exits with what its command did.
    test_server_roundtrip!(ServerToClientMsg::Exit {
        exit_reason: ExitReason::CustomExitStatus(42),
    });
    test_server_roundtrip!(ServerToClientMsg::Exit {
        exit_reason: ExitReason::CustomExitStatus(0),
    });
    test_server_roundtrip!(ServerToClientMsg::Exit {
        exit_reason: ExitReason::CustomExitStatus(-1),
    });
    test_server_roundtrip!(ServerToClientMsg::Exit {
        exit_reason: ExitReason::ForceDetached,
    });
    test_server_roundtrip!(ServerToClientMsg::Exit {
        exit_reason: ExitReason::CannotAttach,
    });
    test_server_roundtrip!(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Disconnect,
    });
    test_server_roundtrip!(ServerToClientMsg::Log { lines: vec![] });
    test_server_roundtrip!(ServerToClientMsg::Log {
        lines: vec![
            "Starting server...".to_string(),
            "Server ready on port 8080".to_string(),
            "Accepting connections".to_string(),
        ],
    });
    test_server_roundtrip!(ServerToClientMsg::LogError { lines: vec![] });
    test_server_roundtrip!(ServerToClientMsg::LogError {
        lines: vec![
            "ERROR: Failed to bind socket".to_string(),
            "ERROR: Retrying in 5 seconds".to_string(),
        ],
    });
    test_server_roundtrip!(ServerToClientMsg::SwitchSession {
        connect_to_session: SessionConnection::default(),
    });
    test_server_roundtrip!(ServerToClientMsg::SwitchSession {
        connect_to_session: SessionConnection {
            name: Some("new_session_name".to_owned().into()),
            tab_position: Some(TabNumber::new(5)),
            pane_id: Some(PaneId::from_legacy(5, true)),
            layout: Some(LayoutInfo::BuiltIn("compact".to_owned())),
            cwd: Some(PathBuf::from("/path/to/cwd")),
        }
    });
    test_server_roundtrip!(ServerToClientMsg::SwitchSession {
        connect_to_session: SessionConnection {
            name: Some("new_session_name".to_owned().into()),
            tab_position: Some(TabNumber::new(5)),
            pane_id: Some(PaneId::from_legacy(5, true)),
            layout: Some(LayoutInfo::File(
                "/path/to/my/file.kdl".to_owned(),
                LayoutMetadata {
                    tabs: vec![],
                    creation_time: "0".to_owned(),
                    update_time: "0".to_owned()
                }
            )),
            cwd: Some(PathBuf::from("/path/to/cwd")),
        }
    });
    test_server_roundtrip!(ServerToClientMsg::SwitchSession {
        connect_to_session: SessionConnection {
            name: Some("new_session_name".to_owned().into()),
            tab_position: Some(TabNumber::new(5)),
            pane_id: Some(PaneId::from_legacy(5, true)),
            layout: Some(LayoutInfo::Stringified(
                "layout { pane; pane; pane; }".to_owned()
            )),
            cwd: Some(PathBuf::from("/path/to/cwd")),
        }
    });
    test_server_roundtrip!(ServerToClientMsg::EventUpdate {
        event_type: "CwdChanged".to_owned(),
        event_json: r#"{"CwdChanged":[{"Terminal":3},"/tmp",[1]]}"#.to_owned(),
    });
    test_server_roundtrip!(ServerToClientMsg::EventUpdate {
        event_type: String::new(),
        event_json: String::new(),
    });
    test_server_roundtrip!(ServerToClientMsg::PaneRenderUpdate {
        pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        viewport: vec!["hello".to_string(), "world".to_string()],
        scrollback: Some(vec!["line1".to_string()]),
        is_initial: true,
    });
    test_server_roundtrip!(ServerToClientMsg::PaneRenderUpdate {
        pane_id: PaneId::Plugin(yinz_types::internal_ids::PluginId::new(2)),
        viewport: vec!["viewport line".to_string()],
        scrollback: None,
        is_initial: false,
    });
    test_server_roundtrip!(ServerToClientMsg::PaneRenderUpdate {
        pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(0)),
        viewport: vec![],
        scrollback: Some(vec![]),
        is_initial: true,
    });
    test_server_roundtrip!(ServerToClientMsg::SubscribedPaneClosed {
        pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
    });
    test_server_roundtrip!(ServerToClientMsg::SubscribedPaneClosed {
        pane_id: PaneId::Plugin(yinz_types::internal_ids::PluginId::new(3)),
    });
    test_server_roundtrip!(ServerToClientMsg::ForwardQueryToHost {
        token: 0,
        query_bytes: vec![],
        resolve_async: false,
    });
    test_server_roundtrip!(ServerToClientMsg::ForwardQueryToHost {
        token: 7,
        query_bytes: b"\x1b[14t".to_vec(),
        resolve_async: false,
    });
    test_server_roundtrip!(ServerToClientMsg::ForwardQueryToHost {
        token: u32::MAX,
        query_bytes: (0u8..=255u8).collect(),
        resolve_async: false,
    });
    test_server_roundtrip!(ServerToClientMsg::ForwardQueryToHost {
        token: 12,
        query_bytes: b"\x1b]52;c;?\x1b\\".to_vec(),
        resolve_async: true,
    });
    test_server_roundtrip!(ServerToClientMsg::EmitNestedSessionFrame {
        payload_bytes: vec![],
    });
    test_server_roundtrip!(ServerToClientMsg::EmitNestedSessionFrame {
        payload_bytes: (0u8..=255u8).collect(),
    });
}

#[test]
fn set_pane_color_wire_roundtrip() {
    use prost::Message;

    let original = ClientToServerMsg::Action {
        action: Action::SetPaneColor {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(0)),
            fg: Some("#00e000".to_owned()),
            bg: Some("#001a3a".to_owned()),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    };

    let proto: crate::client_server_contract::client_server_contract::ClientToServerMsg = original
        .clone()
        .try_into()
        .expect("Failed to convert to protobuf");

    let bytes = proto.encode_to_vec();

    let decoded_proto =
        crate::client_server_contract::client_server_contract::ClientToServerMsg::decode(
            &bytes[..],
        )
        .expect("Failed to decode protobuf bytes");

    let roundtrip: ClientToServerMsg = decoded_proto
        .try_into()
        .expect("Failed to convert decoded protobuf back to Rust");

    assert_eq!(original, roundtrip);
}

/// Tests that RenamePaneByPaneId with `pane_id: None` (the active-pane CLI
/// rename case) survives a full wire-level round-trip
/// (Rust → proto struct → bytes → proto struct → Rust).
///
/// Missing prost oneof tags only fail during byte decoding. Keep this focused
/// regression alongside the wire round-trips in `test_client_roundtrip!`.
#[test]
fn rename_active_pane_wire_roundtrip() {
    use prost::Message;

    let original = ClientToServerMsg::Action {
        action: Action::RenamePaneByPaneId {
            pane_id: None,
            name: "x".as_bytes().to_vec(),
        },
        terminal_id: Some(yinz_types::internal_ids::TerminalId::new(1)),
        client_id: Some(ClientId::new(100)),
        is_cli_client: true,
    };

    // Rust → proto struct
    let proto: crate::client_server_contract::client_server_contract::ClientToServerMsg = original
        .clone()
        .try_into()
        .expect("Failed to convert to protobuf");

    let mut buf = Vec::new();
    proto.encode(&mut buf).expect("Failed to encode protobuf");
    let decoded =
        crate::client_server_contract::client_server_contract::ClientToServerMsg::decode(&buf[..])
            .expect("Failed to decode protobuf bytes");

    let roundtrip: ClientToServerMsg = decoded
        .try_into()
        .expect("Failed to convert decoded protobuf back to Rust");

    assert_eq!(original, roundtrip);
}

/// The length prefix is read straight off the wire and used as an allocation
/// size, so without a bound a peer claiming four gigabytes gets four gigabytes.
/// Nothing legitimate comes close: the largest real message is a warped pane's
/// scrollback, which the sender caps far below this.
#[test]
fn ipc_cannot_supply_an_invalid_session_save_interval() {
    use crate::client_server_contract::client_server_contract::Options as WireOptions;
    let decode = |seconds| {
        Options::try_from(WireOptions {
            serialization_interval: Some(seconds),
            ..Default::default()
        })
    };
    for seconds in [1, 60, i64::MAX.unsigned_abs()] {
        assert_eq!(
            decode(seconds)
                .unwrap()
                .serialization_interval
                .unwrap()
                .get(),
            seconds
        );
    }
    for invalid in [0, i64::MAX.unsigned_abs() + 1, u64::MAX] {
        assert!(decode(invalid).is_err(), "accepted {invalid} seconds");
    }
}

#[test]
fn a_large_paste_survives_short_reads_without_consuming_the_next_frame() {
    use crate::client_server_contract::client_server_contract::ClientToServerMsg as ProtoMsg;
    use crate::ipc::read_protobuf_message_for_test;
    use std::io::{self, Read};

    // Split the length, UTF-8 and payload independently of socket buffering.
    struct ShortReads<'a>(&'a [u8]);
    impl Read for ShortReads<'_> {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            let limit = if bytes.len() <= 4 { 1 } else { 257 };
            let n = limit.min(bytes.len());
            self.0.read(&mut bytes[..n])
        }
    }

    let messages = [
        ProtoMsg::try_from(ClientToServerMsg::Paste("界".repeat(100_000))).unwrap(),
        ProtoMsg::try_from(ClientToServerMsg::ConnStatus).unwrap(),
    ];
    let mut wire = Vec::new();
    for message in &messages {
        wire.extend(u32::try_from(message.encoded_len()).unwrap().to_le_bytes());
        message.encode(&mut wire).unwrap();
    }
    let mut reader = ShortReads(&wire);
    for expected in messages {
        let actual = read_protobuf_message_for_test(&mut reader).unwrap();
        assert!(actual == expected, "IPC frame changed at a read boundary");
    }
    assert!(reader.0.is_empty());
}

#[test]
fn an_oversized_frame_is_refused_without_allocating() {
    use crate::ipc::MAX_IPC_FRAME_LEN;
    use std::io::Read;

    /// Yields the length prefix and then refuses to produce a single byte more,
    /// so a reader that honours the limit returns before reading the body and one
    /// that does not fails here rather than by exhausting memory.
    struct LyingLength {
        prefix: std::io::Cursor<Vec<u8>>,
    }

    impl Read for LyingLength {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.prefix.read(buf)?;
            if n == 0 {
                panic!("the reader tried to read a body it had been told was oversized");
            }
            Ok(n)
        }
    }

    let claimed = (MAX_IPC_FRAME_LEN + 1) as u32;
    let mut reader = LyingLength {
        prefix: std::io::Cursor::new(claimed.to_le_bytes().to_vec()),
    };
    let result = crate::ipc::read_protobuf_message_for_test(&mut reader);
    assert!(
        result.is_err(),
        "a frame claiming {claimed} bytes should have been refused"
    );
}

/// The server answers a CLI pipe with an error instead of a frame that the thread writing to
/// the client would refuse and only log. Both must draw the line at the same byte, so the frame
/// is measured by the encoder the writer uses, not by a copy of the wire layout.
#[test]
fn a_cli_pipe_reply_is_refused_exactly_where_its_frame_would_be() {
    use crate::client_server_contract::client_server_contract::ServerToClientMsg as ProtoMsg;
    use crate::ipc::MAX_IPC_FRAME_LEN;

    let pipe_name = "pipe".to_owned();
    // What the frame adds around the output. 2 MiB takes the same 4-byte length prefixes as
    // 64 MiB; the frame length asserted below would catch it if it did not.
    let sample = "x".repeat(1 << 21);
    let envelope = ProtoMsg::from(ServerToClientMsg::CliPipeOutput {
        pipe_name: pipe_name.clone(),
        output: sample.clone(),
    })
    .encoded_len()
        - sample.len();

    // Never `{:?}` a reply here: it would print 64 MiB.
    let output = "x".repeat(MAX_IPC_FRAME_LEN - envelope);
    let reply = ServerToClientMsg::cli_pipe_output(pipe_name.clone(), output)
        .unwrap_or_else(|error| panic!("a frame of exactly the limit should be sent: {error}"));
    let frame = ProtoMsg::from(reply);
    assert_eq!(frame.encoded_len(), MAX_IPC_FRAME_LEN);
    let Ok(ServerToClientMsg::CliPipeOutput {
        pipe_name: sent_to,
        mut output,
    }) = ServerToClientMsg::try_from(frame)
    else {
        panic!("the reply should be the pipe's output");
    };
    assert_eq!(sent_to, pipe_name);
    assert_eq!(output.len(), MAX_IPC_FRAME_LEN - envelope);

    output.push('x');
    let Err(error) = ServerToClientMsg::cli_pipe_output(pipe_name, output) else {
        panic!("a frame one byte over the limit should be refused");
    };
    assert!(
        error.to_string().contains(&MAX_IPC_FRAME_LEN.to_string()),
        "{error}"
    );
}

/// Every variant, every case: the kinds are walked rather than sampled, so a variant the wire
/// mishandles cannot hide behind an unlucky draw. The generator has no wildcard arm, so a new
/// variant does not compile until it is covered here.
#[hegel::test]
fn every_action_survives_the_client_server_round_trip(tc: hegel::TestCase) {
    use crate::client_server_contract::client_server_contract::Action as ProtoAction;
    use prost::Message;
    use strum::IntoEnumIterator;
    use yinz_types::input::actions::ActionKind;
    use yinz_types::test_generators::action_of_kind;

    for kind in ActionKind::iter() {
        let action = action_of_kind(&tc, kind);
        let protobuf: ProtoAction = action
            .clone()
            .try_into()
            .unwrap_or_else(|e| panic!("{action:?} failed to encode: {e:?}"));
        let bytes = protobuf.encode_to_vec();
        let decoded: ProtoAction = Message::decode(bytes.as_slice())
            .unwrap_or_else(|e| panic!("{action:?} failed to decode: {e}"));
        let round_tripped: Action = decoded
            .try_into()
            .unwrap_or_else(|e| panic!("{action:?} failed to convert back: {e:?}"));
        assert_eq!(
            round_tripped, action,
            "the client-server wire changed the action"
        );
    }
}

/// Callers that predate the flag, and their peers, keep the pane command lookup.
#[test]
fn list_panes_command_lookup_flag_defaults_to_off() {
    use crate::client_server_contract::client_server_contract::Action as ProtoAction;
    use prost::Message;

    let list_panes = |omit_commands| Action::ListPanes {
        show_tab: false,
        show_command: false,
        show_state: false,
        show_geometry: false,
        show_all: true,
        output_json: true,
        omit_commands,
    };
    let encode = |action: Action| ProtoAction::try_from(action).unwrap().encode_to_vec();
    // Action field 98 holding `show_all` and `output_json`, without field 7.
    let earlier = [0x92, 0x06, 4, 0x28, 1, 0x30, 1];
    let payload = encode(list_panes(false));
    assert!(payload.ends_with(&earlier), "{payload:02x?}");
    let decoded: Action = ProtoAction::decode(payload.as_slice())
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(decoded, list_panes(false));

    let omitting = encode(list_panes(true));
    assert!(omitting.ends_with(&[0x92, 0x06, 6, 0x28, 1, 0x30, 1, 0x38, 1]));

    let json = serde_json::to_value(list_panes(false)).unwrap();
    assert!(json["ListPanes"].get("omit_commands").is_none());
    assert_eq!(
        serde_json::from_value::<Action>(json).unwrap(),
        list_panes(false)
    );
}

#[test]
fn extracted_size_preserves_fixed_protobuf_bytes() {
    use crate::client_server_contract::client_server_contract::Size as ProtoSize;
    use prost::Message;

    for (size, bytes) in [
        (Size { rows: 0, cols: 0 }, vec![]),
        (Size { rows: 24, cols: 80 }, vec![0x08, 80, 0x10, 24]),
        (
            Size {
                rows: u32::MAX as usize,
                cols: u32::MAX as usize,
            },
            vec![
                0x08, 0xff, 0xff, 0xff, 0xff, 0x0f, 0x10, 0xff, 0xff, 0xff, 0xff, 0x0f,
            ],
        ),
    ] {
        assert_eq!(ProtoSize::from(size).encode_to_vec(), bytes);
        let decoded = ProtoSize::decode(bytes.as_slice()).unwrap();
        assert_eq!(Size::try_from(decoded).unwrap(), size);
    }
}

#[test]
fn pane_ids_preserve_ipc_bytes() {
    use crate::client_server_contract::client_server_contract::PaneId as IpcPaneId;
    use yinz_types::{
        internal_ids::{PluginId, TerminalId},
        pane_id::PaneId,
    };
    for (pane, bytes) in [
        (PaneId::Terminal(TerminalId::new(0)), vec![8, 0]),
        (
            PaneId::Terminal(TerminalId::new(u32::MAX)),
            vec![8, 255, 255, 255, 255, 15],
        ),
        (PaneId::Plugin(PluginId::new(0)), vec![16, 0]),
        (
            PaneId::Plugin(PluginId::new(u32::MAX)),
            vec![16, 255, 255, 255, 255, 15],
        ),
    ] {
        let wire: IpcPaneId = pane.into();
        assert_eq!(wire.encode_to_vec(), bytes);
        assert_eq!(
            PaneId::try_from(IpcPaneId::decode(bytes.as_slice()).unwrap()).unwrap(),
            pane
        );
    }
}

#[test]
fn attach_pane_reference_keeps_its_json_object() {
    for (is_plugin, id) in [(false, 0), (true, u32::MAX)] {
        let pane = PaneId::from_legacy(id, is_plugin);
        let message = ClientToServerMsg::AttachClient {
            cli_assets: CliAssets::default(),
            tab_number_to_focus: None,
            pane_to_focus: Some(pane),
        };
        let json = serde_json::to_value(&message).unwrap();
        assert_eq!(
            json["AttachClient"]["pane_to_focus"],
            serde_json::json!({
                "pane_id": id, "is_plugin": is_plugin,
            })
        );
        match serde_json::from_value::<ClientToServerMsg>(json).unwrap() {
            ClientToServerMsg::AttachClient { pane_to_focus, .. } => {
                assert_eq!(pane_to_focus, Some(pane))
            },
            _ => unreachable!(),
        }
    }
}

#[test]
fn new_tab_accepts_swap_layouts_from_clients_without_presence_flags() {
    use crate::client_server_contract::client_server_contract as wire;

    // Legacy NewTabAction with one tiled layout named "one" and no floating list.
    let legacy = wire::NewTabAction::decode(&b"\x1a\x05\x12\x03one"[..]).unwrap();
    let action = wire::Action {
        action_type: Some(wire::action::ActionType::NewTab(legacy)),
    };
    let Action::NewTab {
        swap_tiled_layouts,
        swap_floating_layouts,
        ..
    } = Action::try_from(action).unwrap()
    else {
        panic!("expected a NewTab action");
    };
    assert_eq!(
        swap_tiled_layouts,
        Some(vec![(BTreeMap::new(), Some("one".into()))])
    );
    assert_eq!(swap_floating_layouts, None);
}

#[test]
fn override_layout_positions_survive_ipc_round_trip() {
    use crate::client_server_contract::client_server_contract::Action as IpcAction;
    use yinz_types::input::layout::TabLayoutInfo;
    use yinz_types::internal_ids::TabPosition;

    let tabs: Vec<_> = [0, 7, u32::MAX as usize]
        .into_iter()
        .map(|position| TabLayoutInfo {
            tab_index: TabPosition::new(position),
            tab_name: Some(format!("tab-{position}")),
            tiled_layout: TiledPaneLayout {
                borderless: Some(false),
                ..Default::default()
            },
            floating_layouts: vec![FloatingPaneLayout {
                exclude_from_sync: Some(true),
                ..Default::default()
            }],
            swap_tiled_layouts: (position == 0).then(Vec::new),
            swap_floating_layouts: (position == 7).then(Vec::new),
        })
        .collect();
    let action = Action::OverrideLayout {
        tabs: tabs.clone(),
        retain_existing_terminal_panes: true,
        retain_existing_plugin_panes: true,
        apply_only_to_active_tab: false,
        unresolved_layout: None,
        layout_source: None,
    };
    let ipc: IpcAction = action.try_into().unwrap();
    let ipc: Action = IpcAction::decode(ipc.encode_to_vec().as_slice())
        .unwrap()
        .try_into()
        .unwrap();
    match ipc {
        Action::OverrideLayout {
            tabs: decoded_tabs,
            retain_existing_terminal_panes: true,
            retain_existing_plugin_panes: true,
            apply_only_to_active_tab: false,
            unresolved_layout: None,
            layout_source: None,
        } => assert_eq!(decoded_tabs, tabs),
        other => panic!("unexpected override action: {other:?}"),
    }
    let json = serde_json::to_value(&tabs).unwrap();
    assert_eq!(json[1]["tab_index"], 7);
    assert_eq!(
        serde_json::from_value::<Vec<TabLayoutInfo>>(json).unwrap(),
        tabs
    );
}

#[test]
fn an_unresolved_override_layout_survives_ipc_and_reads_as_bare_without_the_field() {
    use crate::client_server_contract::client_server_contract::{
        action::ActionType, Action as IpcAction,
    };
    use yinz_types::input::actions::UnresolvedLayout;
    let override_layout = |unresolved_layout| Action::OverrideLayout {
        tabs: vec![],
        retain_existing_terminal_panes: true,
        retain_existing_plugin_panes: false,
        apply_only_to_active_tab: true,
        unresolved_layout,
        layout_source: None,
    };
    let action = override_layout(Some(UnresolvedLayout {
        layout_dir: None,
        layout: "dev".into(),
        name: Some("n".into()),
        cwd: Some("/tmp".into()),
    }));
    let mut ipc: IpcAction = action.clone().try_into().unwrap();
    let bytes = ipc.encode_to_vec();
    let decoded: Action = IpcAction::decode(bytes.as_slice())
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(decoded, action);

    // What a peer without the field sends, and what it makes of ours.
    let Some(ActionType::OverrideLayout(message)) = &mut ipc.action_type else {
        panic!("unexpected message: {ipc:?}");
    };
    message.unresolved_layout = None;
    let decoded: Action = ipc.try_into().unwrap();
    assert_eq!(decoded, override_layout(None));
    assert_eq!(action.without_unresolved_layout(), Some(decoded));
}

#[test]
fn position_wire_preserves_scrollback_and_rejects_line_overflow() {
    use crate::client_server_contract::client_server_contract::Position as ProtoPosition;
    use yinz_types::position::{Column, Line};
    let position = Position {
        line: Line::new(-1),
        column: Column::new(7),
    };
    let proto = ProtoPosition::try_from(position).unwrap();
    assert_eq!(
        proto.encode_to_vec(),
        [8, 255, 255, 255, 255, 255, 255, 255, 255, 255, 1, 16, 7]
    );
    assert_eq!(Position::try_from(proto).unwrap(), position);
    let maximum_column = Position {
        line: Line::new(0),
        column: Column::new(usize::MAX),
    };
    assert_eq!(
        Position::try_from(ProtoPosition::try_from(maximum_column).unwrap()).unwrap(),
        maximum_column
    );
    if isize::BITS > 32 {
        assert!(ProtoPosition::try_from(Position {
            line: Line::new(isize::MAX),
            column: Column::new(0)
        })
        .is_err());
        assert!(ProtoPosition::try_from(Position {
            line: Line::new(isize::MIN),
            column: Column::new(0)
        })
        .is_err());
    }
}

#[test]
fn agent_double_escape_ipc_round_trip() {
    use crate::client_server_contract::client_server_contract::Options as ProtoOptions;
    for value in [None, Some(false), Some(true)] {
        let options = Options {
            agent_double_escape: value,
            ..Options::default()
        };
        let wire = ProtoOptions::from(options.clone()).encode_to_vec();
        let decoded = ProtoOptions::decode(wire.as_slice()).unwrap();
        assert_eq!(Options::try_from(decoded).unwrap(), options);
    }
}

#[test]
fn disable_splash_screen_ipc_round_trip() {
    use crate::client_server_contract::client_server_contract::Options as ProtoOptions;
    for value in [None, Some(false), Some(true)] {
        let options = Options {
            disable_splash_screen: value,
            ..Options::default()
        };
        let wire = ProtoOptions::from(options.clone()).encode_to_vec();
        let decoded = ProtoOptions::decode(wire.as_slice()).unwrap();
        assert_eq!(Options::try_from(decoded).unwrap(), options);
    }
}

#[test]
fn warped_tab_source_identity_roundtrips_and_is_optional() {
    for source_instance_id in [None, Some("c77b3964-7a21-4981-9da9-c18614d7eb89".into())] {
        let payload = WarpedTab {
            source_instance_id,
            tiled_layout: TiledPaneLayout {
                tab_group: Some(yinz_types::tab_bar::TabGroupInfo {
                    id: 7,
                    name: "alpha + beta".into(),
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        test_client_roundtrip!(ClientToServerMsg::Action {
            action: Action::AdoptTab {
                payload: Box::new(payload)
            },
            terminal_id: None,
            client_id: None,
            is_cli_client: true,
        });
    }
    let mut legacy_json = serde_json::to_value(WarpedTab::default()).unwrap();
    legacy_json
        .as_object_mut()
        .unwrap()
        .remove("source_instance_id");
    assert!(serde_json::from_value::<WarpedTab>(legacy_json)
        .unwrap()
        .source_instance_id
        .is_none());
}

#[test]
fn warp_companion_relationships_roundtrip_and_reject_malformed_groups() {
    use yinz_types::data::{WarpHiddenPane, WarpRelationships, WarpStackList};
    let relationships = WarpRelationships {
        hidden: vec![
            WarpHiddenPane {
                pane: 1,
                restored_by: None,
                is_scrollback_editor: false,
            },
            WarpHiddenPane {
                pane: 2,
                restored_by: Some(1),
                is_scrollback_editor: true,
            },
        ],
        stacks: vec![WarpStackList {
            members: vec![1, 0],
            selected: 0,
        }],
    };
    let payload = WarpedTab {
        relationships: Some(relationships.clone()),
        floating_layout: vec![FloatingPaneLayout::default(); 2],
        tiled_panes: vec![WarpedPane::default()],
        floating_panes: vec![WarpedPane::default(); 2],
        ..Default::default()
    };
    let message = |payload| ClientToServerMsg::Action {
        action: Action::AdoptPane {
            payload: Box::new(WarpedPane {
                terminal_state: None,
                metadata: Default::default(),
                terminal_state_warning: None,
                recovery_output: vec![],
                agent_tracking: None,
                agent_theme: None,
                held: None,
                group: Some(Box::new(payload)),
                ..Default::default()
            }),
            placement: WarpPlacement::FocusedTab,
        },
        terminal_id: None,
        client_id: None,
        is_cli_client: true,
    };
    test_client_roundtrip!(message(payload.clone()));
    for case in [
        "cycle",
        "out of range",
        "duplicate hidden",
        "duplicate cover",
        "duplicate member",
        "invalid selection",
        "missing terminal",
        "invalid shape",
    ] {
        let mut malformed = payload.clone();
        let relationships = malformed.relationships.as_mut().unwrap();
        match case {
            "cycle" => relationships.hidden[0].restored_by = Some(2),
            "out of range" => relationships.hidden[0].restored_by = Some(3),
            "duplicate hidden" => relationships.hidden.push(relationships.hidden[0].clone()),
            "duplicate cover" => relationships.hidden[0].restored_by = Some(1),
            "duplicate member" => relationships.stacks[0].members.push(1),
            "invalid selection" => relationships.stacks[0].selected = 2,
            "missing terminal" => {
                malformed.floating_panes.pop();
            },
            "invalid shape" => {
                relationships.hidden.pop();
            },
            _ => unreachable!(),
        }
        use crate::client_server_contract::client_server_contract::ClientToServerMsg as ProtoMessage;
        let wire: ProtoMessage = message(malformed)
            .try_into()
            .expect("encode malformed fixture");
        let decoded =
            ProtoMessage::decode(wire.encode_to_vec().as_slice()).expect("protobuf decode");
        assert!(
            ClientToServerMsg::try_from(decoded).is_err(),
            "accepted {case}"
        );
    }
}

#[test]
fn originating_plugin_generation_roundtrips_and_defaults_for_legacy_records() {
    use crate::client_server_contract::client_server_contract::OriginatingPlugin as WireOrigin;
    use prost::Message;
    let legacy = OriginatingPlugin::new(
        yinz_types::internal_ids::PluginId::new(11),
        ClientId::new(22),
        Default::default(),
    );
    let bytes = [8, 11, 16, 22];
    assert_eq!(
        OriginatingPlugin::try_from(WireOrigin::decode(bytes.as_slice()).unwrap()).unwrap(),
        legacy
    );
    assert_eq!(WireOrigin::from(legacy.clone()).encode_to_vec(), bytes);
    assert_eq!(
        serde_json::from_str::<OriginatingPlugin>(
            r#"{"plugin_id":11,"client_id":22,"context":{}}"#
        )
        .unwrap(),
        legacy
    );
    let mut generated = legacy;
    generated.generation = Some(u64::MAX);
    let bytes = WireOrigin::from(generated.clone()).encode_to_vec();
    assert_eq!(
        OriginatingPlugin::try_from(WireOrigin::decode(bytes.as_slice()).unwrap()).unwrap(),
        generated
    );
    assert_eq!(
        serde_json::from_str::<OriginatingPlugin>(&serde_json::to_string(&generated).unwrap())
            .unwrap(),
        generated
    );
}

#[test]
fn pane_tabs_layout_decoding_validates_nested_and_floating_children() {
    use crate::client_server_contract::client_server_contract as wire;
    for json in [
        r#"{"tabs":[],"active":0}"#,
        r#"{"tabs":[{"label":"First","location":"yinz:strider"}],"active":1}"#,
        r#"{"tabs":[{"label":" ","location":"yinz:strider"}],"active":0}"#,
        r#"{"tabs":[{"label":"First","location":" "}],"active":0}"#,
    ] {
        let mut tiled =
            wire::TiledPaneLayout::from(yinz_types::input::layout::TiledPaneLayout::default());
        tiled.pane_tabs_json = Some(json.into());
        assert!(yinz_types::input::layout::TiledPaneLayout::try_from(tiled.clone()).is_err());
        let mut parent =
            wire::TiledPaneLayout::from(yinz_types::input::layout::TiledPaneLayout::default());
        parent.children = vec![tiled];
        assert!(yinz_types::input::layout::TiledPaneLayout::try_from(parent).is_err());
        let mut floating = wire::FloatingPaneLayout::from(
            yinz_types::input::layout::FloatingPaneLayout::default(),
        );
        floating.pane_tabs_json = Some(json.into());
        assert!(yinz_types::input::layout::FloatingPaneLayout::try_from(floating).is_err());
    }
    let json = r#"{"tabs":[{"label":"First","location":"yinz:strider"}],"active":0}"#;
    let mut tiled =
        wire::TiledPaneLayout::from(yinz_types::input::layout::TiledPaneLayout::default());
    tiled.pane_tabs_json = Some(json.into());
    assert!(yinz_types::input::layout::TiledPaneLayout::try_from(tiled).is_ok());
    let mut floating =
        wire::FloatingPaneLayout::from(yinz_types::input::layout::FloatingPaneLayout::default());
    floating.pane_tabs_json = Some(json.into());
    assert!(yinz_types::input::layout::FloatingPaneLayout::try_from(floating).is_ok());
}

#[test]
fn warp_held_capability_defaults_to_false_for_older_destinations() {
    use crate::client_server_contract::client_server_contract::ConnectedMsg;
    use prost::Message;
    // An older server sends only field 1 (companion support).
    let connected = ConnectedMsg::decode(&b"\x08\x01"[..]).unwrap();
    assert!(connected.warp_companions);
    assert!(!connected.warp_held_terminals);
    assert!(!connected.signal_quit);
}

#[test]
fn overlay_opacity_is_optional_and_validated_at_the_ipc_boundary() {
    use crate::client_server_contract::client_server_contract::{
        new_pane_placement::PlacementType, NewPanePlacement as WirePlacement,
        OverlayPlacement as WireOverlay,
    };
    for opacity in [
        None,
        Some(0),
        Some(75),
        Some(100),
        Some(101),
        Some(256),
        Some(u32::MAX),
    ] {
        let wire = WirePlacement {
            placement_type: Some(PlacementType::Overlay(WireOverlay {
                background_opacity: opacity,
                ..Default::default()
            })),
        };
        let result = NewPanePlacement::try_from(wire);
        if opacity.is_some_and(|opacity| opacity > 100) {
            assert!(result.is_err());
        } else {
            let NewPanePlacement::Overlay(placement) = result.unwrap() else {
                panic!("overlay")
            };
            assert_eq!(placement.background_opacity.map(u32::from), opacity);
            let wire: WirePlacement = NewPanePlacement::Overlay(placement).into();
            let Some(PlacementType::Overlay(overlay)) = wire.placement_type else {
                panic!("overlay")
            };
            assert_eq!(overlay.background_opacity, opacity);
        }
    }
}

#[test]
fn global_background_opacity_wire_range_and_roundtrip() {
    use crate::client_server_contract::client_server_contract::Options as WireOptions;
    for opacity in [None, Some(0), Some(85), Some(100)] {
        let options = Options {
            background_opacity: opacity,
            ..Default::default()
        };
        let wire = WireOptions::from(options.clone());
        assert_eq!(wire.background_opacity, opacity.map(u32::from));
        assert_eq!(Options::try_from(wire).unwrap(), options);
    }
    for opacity in [101, 256, u32::MAX] {
        assert!(Options::try_from(WireOptions {
            background_opacity: Some(opacity),
            ..Default::default()
        })
        .is_err());
    }
}

#[test]
fn agent_create_project_roundtrip() {
    use yinz_types::agent::control::{
        AgentRequest, AgentResponse, CreatedProject, DirectoryIdentity,
    };
    test_client_roundtrip!(ClientToServerMsg::AgentControl(
        AgentRequest::CreateProject {
            name: "项目 with spaces".into(),
            destination: "/parent/项目 with spaces".into(),
            parent: Some(DirectoryIdentity {
                device: 66306,
                inode: u64::MAX,
            }),
        }
    ));
    test_server_roundtrip!(ServerToClientMsg::AgentControl(AgentResponse {
        project: Some(CreatedProject {
            name: "项目 with spaces".into(),
            root: "/canonical/parent/项目 with spaces".into(),
        }),
        ..Default::default()
    }));
}

#[test]
fn terminal_frame_agent_control_json_is_compatible_with_older_peers() {
    use crate::client_server_contract::client_server_contract::{
        server_to_client_msg::Message::AgentControlJson, ServerToClientMsg as Wire,
    };
    use serde_json::json;
    use yinz_types::agent::control::{AgentResponse, TerminalFrame};

    // Older peers omit the continuation and keyboard flags.
    let mut legacy = json!({
        "outcome":"ok", "agents":[], "spawned":null, "output":null,
        "message":null, "acknowledged":false, "turn_id":null,
        "terminal":{"cols":80,"rows":24,"cursor":"g:4","snapshot":true,"data":"+/8AgA=="}
    });
    let wire = |response: &serde_json::Value| Wire {
        message: Some(AgentControlJson(response.to_string())),
        ..Default::default()
    };
    let mut frame = TerminalFrame {
        cols: 80,
        rows: 24,
        cursor: "g:4".into(),
        snapshot: true,
        snapshot_continues: false,
        supports_kitty_keyboard_protocol: false,
        data: b"\xfb\xff\0\x80".to_vec(),
    };
    let response = |frame| {
        ServerToClientMsg::AgentControl(AgentResponse {
            terminal: Some(frame),
            ..Default::default()
        })
    };
    let decoded = ServerToClientMsg::try_from(wire(&legacy)).unwrap();
    assert_eq!(decoded, response(frame.clone()));
    test_server_roundtrip!(decoded);

    frame.snapshot_continues = true;
    frame.supports_kitty_keyboard_protocol = true;
    let current = response(frame);
    let Some(AgentControlJson(encoded)) = Wire::from(current.clone()).message else {
        panic!("expected AgentControlJson");
    };
    let encoded: serde_json::Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(encoded["terminal"]["data"], legacy["terminal"]["data"]);
    test_server_roundtrip!(current);

    legacy["terminal"]["data"] = json!("not base64");
    assert!(ServerToClientMsg::try_from(wire(&legacy)).is_err());
}

#[test]
fn web_peer_guarded_agent_control_roundtrip() {
    use yinz_types::agent::control::{AgentRequest, WebAgentAction};
    use yinz_types::internal_ids::TerminalId;
    use yinz_types::pane_id::PaneId;
    for action in [
        WebAgentAction::Prompt {
            text: "continue".into(),
            submission_id: "peer-retry".into(),
        },
        WebAgentAction::VerifyFocus,
        WebAgentAction::VerifyIdentity,
    ] {
        test_client_roundtrip!(ClientToServerMsg::AgentControl(
            AgentRequest::WebPeerGuarded {
                expected_instance: "c0a3c5f4-91b9-46be-8047-357cefe5e030".into(),
                pane_id: PaneId::Terminal(TerminalId::new(7)),
                expected_kind: "codex".into(),
                expected_session_id: "conversation".into(),
                action,
            }
        ));
    }
}

#[test]
fn session_usage_report_roundtrip() {
    use yinz_types::agent::report::{AgentReport, AgentReportState};
    use yinz_types::agent::{AgentEvent, AgentHook};
    use yinz_types::internal_ids::TerminalId;
    let raw =
        r#"{"hook_event_name":"Stop","session_id":"root","session_usage":{"total_tokens":42}}"#;
    let hook = AgentHook::from_json(raw).unwrap();
    let pane = TerminalId::new(7);
    let event = AgentEvent::from_hook("demo-agent", pane, &hook, raw.into());
    assert_eq!(event.session_usage().unwrap().total_tokens, 42);
    test_client_roundtrip!(ClientToServerMsg::AgentReport(AgentReport {
        report_id: "00000000-0000-4000-8000-000000000001".into(),
        pane_id: PaneId::Terminal(pane),
        state: AgentReportState::Unchanged,
        event: Some(event),
        trace: false,
        process_id: ProcessId::new(42),
        kind: "demo-agent".into(),
    }));
}

#[test]
fn agent_provider_usage_roundtrip() {
    use yinz_types::agent::control::{
        AgentRequest, AgentResponse, ProviderUsage, ProviderUsageStatus, ProviderUsageWindow,
    };
    test_client_roundtrip!(ClientToServerMsg::AgentControl(AgentRequest::Usage {
        provider: "codex".into(),
    }));
    test_server_roundtrip!(ServerToClientMsg::AgentControl(AgentResponse {
        usage: Some(ProviderUsage {
            provider: "codex".into(),
            status: ProviderUsageStatus::Ok,
            observed_at_ms: Some(1_800_000_000_000),
            plan: Some("plus".into()),
            windows: vec![ProviderUsageWindow {
                label: "5-hour".into(),
                used_percent: 37.5,
                resets_at_ms: Some(1_800_000_100_000),
            }],
            message: None,
        }),
        ..Default::default()
    }));
}

#[test]
fn agent_spawn_placement_and_failure_resources_roundtrip() {
    test_client_roundtrip!(ClientToServerMsg::AgentControl(
        yinz_types::agent::control::AgentRequest::CloseCompleted {
            pane_id: yinz_types::pane_id::PaneId::Terminal(
                yinz_types::internal_ids::TerminalId::new(1)
            ),
            expected_session_id: Some("conversation".into()),
            submission_id: "submission".into(),
        }
    ));

    use yinz_types::agent::control::{AgentOutcome, AgentPlacement, AgentRequest, AgentResponse};
    use yinz_types::internal_ids::{TabId, TerminalId};
    use yinz_types::pane_id::PaneId;
    test_client_roundtrip!(ClientToServerMsg::AgentControl(
        AgentRequest::SpawnNewProject {
            name: "new-app".into(),
            destination: "/projects/new-app".into(),
            spec: Default::default(),
            placement: AgentPlacement::Automatic,
        }
    ));
    for placement in [
        AgentPlacement::Automatic,
        AgentPlacement::Tab(TabId::new(0)),
        AgentPlacement::Tab(TabId::new(7)),
        AgentPlacement::NewTab(None),
        AgentPlacement::NewTab(Some("review".into())),
        AgentPlacement::NewTabGroup,
        AgentPlacement::ControllerStack(PaneId::Terminal(TerminalId::new(1))),
        AgentPlacement::Suppressed(None),
        AgentPlacement::Suppressed(Some(TabId::new(0))),
    ] {
        test_client_roundtrip!(ClientToServerMsg::AgentControl(AgentRequest::Spawn {
            placement,
            spec: Default::default(),
            cwd: None,
            project: None,
            remote_host: None,
        }));
    }
    test_client_roundtrip!(ClientToServerMsg::AgentControl(
        AgentRequest::SpawnPlacementSupport
    ));
    test_client_roundtrip!(ClientToServerMsg::AgentControl(
        AgentRequest::SpawnSuppressedSupport
    ));
    for expected_session_id in [None, Some("conversation".into())] {
        test_client_roundtrip!(ClientToServerMsg::AgentControl(AgentRequest::Show {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7)),
            expected_session_id: expected_session_id.clone(),
        }));
        test_client_roundtrip!(ClientToServerMsg::AgentControl(AgentRequest::Hide {
            pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7)),
            expected_session_id,
        }));
    }
    test_client_roundtrip!(ClientToServerMsg::AgentControl(
        AgentRequest::SpawnBubblewrapSupport
    ));
    test_server_roundtrip!(ServerToClientMsg::AgentControl(AgentResponse {
        outcome: AgentOutcome::Failed,
        launch_resources: Some(yinz_types::agent::AgentLaunchResources {
            tab_id: Some(TabId::new(7)),
            created_tab_id: Some(TabId::new(7)),
            branch: Some("review".into()),
            cwd: Some("/repo/review".into()),
            ..Default::default()
        }),
        ..Default::default()
    }));
}

#[test]
fn legacy_warp_messages_default_to_no_paste_or_input_authority() {
    use crate::client_server_contract::client_server_contract::{
        AdoptPaneAction, WarpedPane as ProtoWarpedPane,
    };
    use prost::Message;
    let pane = ProtoWarpedPane::decode(&b""[..]).unwrap();
    assert!(!pane.bracketed_paste);
    assert!(pane.agent_input.is_none());
    let pane = AdoptPaneAction::decode(&b""[..]).unwrap();
    assert!(!pane.bracketed_paste);
    assert!(pane.agent_input.is_none());
}

#[test]
fn cli_pipe_proto_without_focus_field_defaults_to_false() {
    use crate::client_server_contract::client_server_contract::{
        action::ActionType, Action as ProtoAction, CliPipeAction,
    };
    // Old sender: only tag 1 (pipe_id), no tag 13.
    let old = CliPipeAction::decode(&b"\x0a\x04pipe"[..]).unwrap();
    assert!(!old.focus_plugin);
    let action: Action = ProtoAction {
        action_type: Some(ActionType::CliPipe(old)),
    }
    .try_into()
    .unwrap();
    assert!(matches!(
        action,
        Action::CliPipe {
            focus_plugin: false,
            ..
        }
    ));
}

#[test]
fn agent_mouse_override_options_round_trip() {
    use crate::client_server_contract::client_server_contract::Options as WireOptions;
    use yinz_types::input::options::Options;
    for value in [None, Some(false), Some(true)] {
        let options = Options {
            context_menu_override_agent_mouse: value,
            ..Default::default()
        };
        let wire = WireOptions::from(options.clone()).encode_to_vec();
        assert_eq!(
            Options::try_from(WireOptions::decode(wire.as_slice()).unwrap()).unwrap(),
            options
        );
    }
}

#[test]
fn tab_groups_options_round_trip() {
    use crate::client_server_contract::client_server_contract::Options as WireOptions;
    use yinz_types::input::options::Options;
    for value in [None, Some(false), Some(true)] {
        let options = Options {
            tab_groups: value,
            ..Default::default()
        };
        let wire = WireOptions::from(options.clone()).encode_to_vec();
        assert_eq!(
            Options::try_from(WireOptions::decode(wire.as_slice()).unwrap()).unwrap(),
            options
        );
    }
}

#[test]
fn legacy_completion_request_does_not_opt_into_progress() {
    use crate::ipc::ProtoClientToServerMsg;
    // Field 32 with the original empty message body.
    let legacy = [0x82, 0x02, 0x00];
    let decoded = ProtoClientToServerMsg::decode(legacy.as_slice()).unwrap();
    let request = ClientToServerMsg::KillSessionWithCompletion {
        report_progress: false,
    };
    assert_eq!(ClientToServerMsg::try_from(decoded).unwrap(), request);
    let encoded: ProtoClientToServerMsg = request.try_into().unwrap();
    assert_eq!(encoded.encode_to_vec(), legacy);
    let json: ClientToServerMsg =
        serde_json::from_str(r#"{"KillSessionWithCompletion":{}}"#).unwrap();
    assert_eq!(
        json,
        ClientToServerMsg::KillSessionWithCompletion {
            report_progress: false
        }
    );
}

#[test]
fn command_line_options_roundtrip_and_default_to_none() {
    use crate::client_server_contract::client_server_contract::CliAssets as WireCliAssets;
    // A client advertising session management (field 36) may send no command-line options.
    let management = WireCliAssets::decode([0xa0, 0x02, 0x01].as_slice()).unwrap();
    assert!(management.supports_session_management);
    assert!(!management.supports_bookmark_manager);
    assert_eq!(management.command_line_options, None);
    // Field 37 is a length-delimited Options message, independent of the capability.
    let options_only = WireCliAssets::decode([0xaa, 0x02, 0x00].as_slice()).unwrap();
    assert!(!options_only.supports_session_management);
    assert!(!options_only.supports_bookmark_manager);
    assert_eq!(options_only.command_line_options, Some(Default::default()));
    // Field 38 advertises the bookmark manager independently of fields 36 and 37.
    let bookmarks_only = WireCliAssets::decode([0xb0, 0x02, 0x01].as_slice()).unwrap();
    assert!(bookmarks_only.supports_bookmark_manager);
    assert!(!bookmarks_only.supports_session_management);
    assert_eq!(bookmarks_only.command_line_options, None);
    let options = |theme: &str| Options {
        theme: Some(theme.into()),
        ..Default::default()
    };
    for command_line_options in [None, Some(Box::new(options("command-line")))] {
        let assets = CliAssets {
            configuration_options: Some(options("merged")),
            command_line_options,
            supports_session_management: true,
            supports_bookmark_manager: true,
            ..Default::default()
        };
        let wire = WireCliAssets::from(assets.clone()).encode_to_vec();
        let decoded = WireCliAssets::decode(wire.as_slice()).unwrap();
        assert_eq!(CliAssets::try_from(decoded).unwrap(), assets);
        // An older source's journal has no such field.
        let json = serde_json::to_value(&assets).unwrap();
        assert_eq!(
            json.get("command_line_options").is_some(),
            assets.command_line_options.is_some()
        );
        assert_eq!(serde_json::from_value::<CliAssets>(json).unwrap(), assets);
    }
}

#[test]
fn client_timezones_survive_initial_and_attached_client_messages() {
    use crate::ipc::ProtoClientToServerMsg;
    for timezone in [
        None,
        Some("America/Chicago"),
        Some("CST6CDT,M3.2.0,M11.1.0"),
    ] {
        let assets = CliAssets {
            timezone: timezone.map(str::to_owned),
            ..Default::default()
        };
        for message in [
            ClientToServerMsg::FirstClientConnected {
                cli_assets: assets.clone(),
            },
            ClientToServerMsg::AttachClient {
                cli_assets: assets.clone(),
                tab_number_to_focus: None,
                pane_to_focus: None,
            },
        ] {
            let proto = ProtoClientToServerMsg::try_from(message.clone()).unwrap();
            let decoded = ProtoClientToServerMsg::decode(proto.encode_to_vec().as_slice()).unwrap();
            assert_eq!(ClientToServerMsg::try_from(decoded).unwrap(), message);
        }
    }
}

#[test]
fn client_capabilities_keep_their_independent_wire_tags() {
    use crate::client_server_contract::client_server_contract::CliAssets as WireCliAssets;

    // A round trip between two new peers cannot detect a renumbered field.
    // Read each capability alone, as a peer without the others would send it.
    let check = |bytes: &[u8], enable: fn(&mut CliAssets)| {
        let mut expected = CliAssets::default();
        enable(&mut expected);
        let mut wire = WireCliAssets::decode(bytes).unwrap();
        wire.terminal_window_size = Some(expected.terminal_window_size.into());
        assert_eq!(WireCliAssets::from(expected.clone()), wire);
        assert_eq!(CliAssets::try_from(wire).unwrap(), expected);
    };
    check(&[0x68, 1], |a| a.supports_session_requests = true); // 13
    check(&[0x78, 1], |a| a.supports_in_place_update = true); // 15
    check(&[0xa8, 1, 1], |a| a.supports_source_update = true); // 21
    check(&[0xf8, 1, 1], |a| a.supports_open_url = true); // 31
    check(&[0xa0, 2, 1], |a| a.supports_session_management = true); // 36
    check(&[0xb8, 2, 1], |a| a.supports_remote_session_listing = true); // 39
    check(&[0xc0, 2, 1], |a| a.supports_reserved_local_bookmark = true); // 40
    check(&[0xc8, 2, 1], |a| a.supports_pixel_motion = true); // 41
}

#[test]
fn attach_without_session_request_capability_decodes_as_unsupported() {
    use crate::client_server_contract::client_server_contract::CliAssets as WireCliAssets;
    use crate::ipc::ProtoClientToServerMsg;
    let attach = |supports_session_requests, supports_remote_session_listing| {
        ClientToServerMsg::AttachClient {
            cli_assets: CliAssets {
                terminal_window_size: Size { rows: 24, cols: 80 },
                supports_session_requests,
                supports_session_management: supports_session_requests,
                supports_bookmark_manager: supports_session_requests,
                supports_remote_session_listing,
                supports_open_url: supports_session_requests,
                ..Default::default()
            },
            tab_number_to_focus: None,
            pane_to_focus: None,
        }
    };
    // An older attach includes session and bookmark support but omits proto3 tag 39.
    for (supports, listing) in [(false, false), (true, false), (true, true)] {
        let proto: ProtoClientToServerMsg = attach(supports, listing).try_into().unwrap();
        let bytes = proto.encode_to_vec();
        let decoded = ProtoClientToServerMsg::decode(bytes.as_slice()).unwrap();
        assert_eq!(
            ClientToServerMsg::try_from(decoded).unwrap(),
            attach(supports, listing)
        );
    }
    // Clients built before tag 13 never write it; proto3 encodes `false` the same way.
    let older = WireCliAssets {
        terminal_window_size: Some(Size { rows: 24, cols: 80 }.into()),
        ..Default::default()
    };
    let decoded = WireCliAssets::decode(older.encode_to_vec().as_slice()).unwrap();
    let older = CliAssets::try_from(decoded).unwrap();
    assert!(!older.supports_session_requests);
    assert!(!older.supports_session_management);
    assert!(!older.supports_bookmark_manager);
    assert!(!older.supports_reserved_local_bookmark);
    assert!(!older.supports_open_url);
    assert!(!older.supports_pixel_motion);
    assert!(!older.supports_source_update);
    assert!(older.native_update.is_none() && older.native_resume.is_none());
    let first = ProtoClientToServerMsg::try_from(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            supports_session_requests: true,
            supports_session_management: true,
            supports_bookmark_manager: true,
            supports_in_place_update: true,
            supports_source_update: true,
            update_target: None,
            update_source_session: None,
            update_configuration: None,
            update_layout: None,
            update_resume: None,
            ..Default::default()
        },
    })
    .unwrap();
    let ClientToServerMsg::FirstClientConnected { cli_assets } =
        ProtoClientToServerMsg::decode(first.encode_to_vec().as_slice())
            .unwrap()
            .try_into()
            .unwrap()
    else {
        panic!("expected first client message");
    };
    assert!(cli_assets.supports_session_requests);
    assert!(cli_assets.supports_bookmark_manager);
    assert!(cli_assets.supports_source_update);
    let json: CliAssets = serde_json::from_str(
        r#"{"config_file_path":null,"config_dir":null,"should_ignore_config":false,
        "configuration_options":null,"layout":null,"terminal_window_size":{"rows":24,"cols":80},
        "data_dir":null,"is_debug":false,"max_panes":null,"force_run_layout_commands":false,
        "cwd":null,"host_terminal_env":{}}"#,
    )
    .unwrap();
    assert!(!json.supports_session_requests);
    assert!(!json.supports_session_management);
    assert!(!json.supports_bookmark_manager);
    assert!(!json.supports_remote_session_listing);
    assert!(!json.supports_reserved_local_bookmark);
    assert!(!json.supports_open_url);
    assert!(!json.supports_pixel_motion);
    assert!(!json.supports_in_place_update);
    assert!(!json.supports_source_update);
    assert!(json.native_update.is_none() && json.native_resume.is_none());
    assert!(json.update_target.is_none() && json.update_source_session.is_none());
    assert!(json.update_resume.is_none() && json.update_configuration.is_none());
    assert!(json.update_themes.is_none());
    assert!(older.update_incarnation.is_none() && json.update_incarnation.is_none());
    assert!(json.timezone.is_none());
}

#[test]
fn update_wire_messages_preserve_operation_correlation_and_restart_source() {
    use yinz_types::update_client::{ClientReply, ClientRequest, Reply, Request};
    let request = ServerToClientMsg::UpdateRequest(Request {
        token: "request-token".into(),
        request: ClientRequest::Restart {
            native: None,
            operation: "operation".into(),
            source_client: ClientId::new(42),
            executable: "/opt/yinz".into(),
            target: SessionConnection {
                name: Some("logical-session".into()),
                ..Default::default()
            },
        },
    });
    let wire: crate::ipc::ProtoServerToClientMsg = request.clone().into();
    assert_eq!(
        ServerToClientMsg::try_from(
            crate::ipc::ProtoServerToClientMsg::decode(wire.encode_to_vec().as_slice()).unwrap()
        )
        .unwrap(),
        request
    );
    let reply = ClientToServerMsg::UpdateReply(Reply {
        token: "operation".into(),
        result: Ok(ClientReply::Resumed {
            operation: "operation".into(),
            source_client: ClientId::new(42),
        }),
    });
    let wire = crate::ipc::ProtoClientToServerMsg::try_from(reply.clone()).unwrap();
    assert_eq!(
        ClientToServerMsg::try_from(
            crate::ipc::ProtoClientToServerMsg::decode(wire.encode_to_vec().as_slice()).unwrap()
        )
        .unwrap(),
        reply
    );
    let attached = ClientToServerMsg::AttachClient {
        cli_assets: CliAssets {
            config_file_path: Some("/user/config.kdl".into()),
            update_target: Some("operation".into()),
            update_source_session: Some("logical-session".into()),
            update_resume: Some(("operation".into(), ClientId::new(42))),
            update_layout: Some(
                serde_json::to_string(&yinz_types::input::layout::Layout::default()).unwrap(),
            ),
            update_configuration: Some("default_mode \"locked\"\n".into()),
            update_themes: Some("themes {\n}\n".into()),
            update_incarnation: Some(yinz_types::data::SessionIncarnation {
                id: "incarnation".into(),
                legacy_session: Some("older-session".into()),
            }),
            ..Default::default()
        },
        tab_number_to_focus: None,
        pane_to_focus: None,
    };
    let wire = crate::ipc::ProtoClientToServerMsg::try_from(attached.clone()).unwrap();
    assert_eq!(
        ClientToServerMsg::try_from(
            crate::ipc::ProtoClientToServerMsg::decode(wire.encode_to_vec().as_slice()).unwrap()
        )
        .unwrap(),
        attached
    );
}

#[test]
fn saved_agent_layout_command_roundtrips() {
    let run = yinz_types::input::layout::Run::Command(yinz_types::input::command::RunCommand {
        command: "claude".into(),
        resume_agent: Some(
            serde_json::from_value(serde_json::json!({
                "kind": "claude", "state": "Exited", "session_id": "saved",
                "launch_settings": {"model": "opus", "effort": "high"}
            }))
            .unwrap(),
        ),
        ..Default::default()
    });
    let wire: crate::client_server_contract::client_server_contract::Run = run.clone().into();
    let restored = yinz_types::input::layout::Run::try_from(wire).unwrap();
    assert_eq!(run, restored);
}

#[test]
fn signal_quit_capability_defaults_to_false_for_older_servers() {
    use crate::client_server_contract::client_server_contract::{
        server_to_client_msg, ConnectedMsg, ServerToClientMsg as WireMessage,
    };
    use prost::Message;
    for bytes in [&b""[..], &b"\x08\x01\x10\x01"[..]] {
        let message = WireMessage {
            attachment_generation: None,
            pixel_motion_past_grid_only: false,
            message: Some(server_to_client_msg::Message::Connected(
                ConnectedMsg::decode(bytes).unwrap(),
            )),
        };
        assert!(matches!(
            ServerToClientMsg::try_from(message).unwrap(),
            ServerToClientMsg::Connected {
                signal_quit: false,
                window_visibility: false,
                warp_agent_tracking: false,
                warp_pane_metadata: false,
                warp_terminal_state: 0,
                update_protocol: 0,
                server_version,
                server_host,
                ..
            } if server_version.is_empty() && server_host.is_empty()
        ));
    }
    let message: ServerToClientMsg = serde_json::from_str(
        r#"{"Connected":{"warp_companions":true,"warp_held_terminals":true}}"#,
    )
    .unwrap();
    assert!(matches!(
        message,
        ServerToClientMsg::Connected {
            signal_quit: false,
            window_visibility: false,
            warp_agent_tracking: false,
            warp_pane_metadata: false,
            warp_terminal_state: 0,
            update_protocol: 0,
            server_version,
            server_host,
            ..
        } if server_version.is_empty() && server_host.is_empty()
    ));
}

#[test]
fn warp_agent_tracking_roundtrip_preserves_provider_evidence() {
    use yinz_types::agent::{control::AgentOutcome, tracking::*};
    for kind in ["claude", "codex", "agy", "muse", "pi"] {
        let agent = yinz_types::agent::hook_outcome(kind, &{
            let mut hook = yinz_types::agent::AgentHook::new("UserPromptSubmit");
            hook.envelope.session_id = Some("conversation".into());
            hook
        });
        let yinz_types::agent::HookOutcome::Reported(agent) = agent else {
            panic!("reported agent");
        };
        let tracking = AgentTrackingHandoff {
            events: EventTrackingHandoff::default(),
            agent: agent.clone(),
            agent_start_cwd: Some("/work".into()),
            launch_settings: yinz_types::agent::AgentSettings::new(Some("opus"), Some("high")),
            agent_settings: yinz_types::agent::AgentSettings::new(Some("opus"), Some("low")),
            session_usage: Some(serde_json::from_str(r#"{"total_tokens":42}"#).unwrap()),
            input_revision: 91,
            input_consumed: None,
            lifecycle: Some(LifecycleState {
                kind: kind.into(),
                conversation: "conversation".into(),
                input_revision: Some(90),
                closeout_turn: Some("turn".into()),
                claude: ClaudeActivity {
                    worker_wait_tools: [("worker".into(), ["question-2".into()].into())].into(),
                    uncorrelated_worker_waits: ["legacy-worker".into()].into(),
                    released_worker_tools: [("worker".into(), ["question-1".into()].into())].into(),
                    turns: [(
                        "prompt".into(),
                        ClaudeTurn {
                            awaiting_native_submit: true,
                            confirmation: Some(false),
                            sequence: 8,
                        },
                    )]
                    .into(),
                    sequence: 9,
                    message_sequence: 8,
                    ..Default::default()
                },
                ended_turn: Some("cancelled".into()),
                claude_prompt_id: Some("prompt".into()),
                claude_confirmation: Some(false),
                claude_previous_prompt_id: Some("previous".into()),
                agy_confirmation: Some(true),
                claude_background: Some("prompt".into()),
                background_work: Some(yinz_types::agent::background::BackgroundWork {
                    task_ids: vec!["task".into()],
                }),
                composer: Some(yinz_types::agent::composer::ComposerReport {
                    state: yinz_types::agent::composer::ComposerState::Empty,
                    marker: Some("yz0123abcd".into()),
                }),
                claude_notifications: [(
                    "notification".into(),
                    ClaudeNotification {
                        observation_unavailable: true,
                        waiting: Some(agent.clone()),
                        permission_revision: Some(91),
                    },
                )]
                .into(),
                last_message: Some("completed".into()),
            }),
            dialog_input: Some(DialogInput {
                kind: kind.into(),
                conversation: Some("conversation".into()),
                input_revision: 91,
                startup: false,
                fresh_waiting: true,
            }),
            worker_waits: Some(WorkerWaits {
                parent: agent.clone(),
                wait_reasons: [(
                    "worker".into(),
                    yinz_types::agent::AgentWaitReason::Permission,
                )]
                .into(),
                waits: [("worker".into(), Some("permission".into()))].into(),
            }),
            permission_wait: Some(PermissionWait {
                conversation: "conversation".into(),
                input_revision: 90,
            }),
            launch: None,
            submissions: [Submission {
                prompt_delivery: Some(yinz_types::agent::control::PromptDelivery::Started),
                id: "request".into(),
                kind: kind.into(),
                conversation: Some("conversation".into()),
                acknowledged: true,
                turn_id: Some("prompt".into()),
                result: Some(SubmissionResult {
                    outcome: AgentOutcome::TargetChanged,
                    message: None,
                    background: true,
                }),
                steered: false,
            }]
            .into(),
        };
        let pane = WarpedPane {
            agent: Some(agent),
            agent_tracking: Some(tracking),
            ..Default::default()
        };
        test_client_roundtrip!(ClientToServerMsg::Action {
            action: Action::AdoptPane {
                payload: Box::new(pane.clone()),
                placement: WarpPlacement::NewTab
            },
            terminal_id: None,
            client_id: None,
            is_cli_client: true
        });
        test_client_roundtrip!(ClientToServerMsg::Action {
            action: Action::AdoptTab {
                payload: Box::new(WarpedTab {
                    tiled_panes: vec![pane],
                    ..Default::default()
                })
            },
            terminal_id: None,
            client_id: None,
            is_cli_client: true
        });
    }
}

#[test]
fn warp_terminal_state_and_recovery_roundtrip() {
    let pane = yinz_types::data::WarpedPane {
        launch_settings: yinz_types::agent::AgentSettings::new(Some("opus"), Some("high")),
        terminal_state: Some(r#"{"format":2,"state":"alternate"}"#.into()),
        ..Default::default()
    };
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: yinz_types::input::actions::Action::AdoptPane {
            payload: Box::new(pane.clone()),
            placement: yinz_types::data::WarpPlacement::FocusedTab,
        },
        terminal_id: None,
        client_id: None,
        is_cli_client: true,
    });
    test_client_roundtrip!(ClientToServerMsg::Action {
        action: yinz_types::input::actions::Action::AdoptTab {
            payload: Box::new(yinz_types::data::WarpedTab {
                tiled_panes: vec![pane],
                ..Default::default()
            }),
        },
        terminal_id: None,
        client_id: None,
        is_cli_client: true,
    });
}

#[test]
fn agent_launch_transaction_v2_contract_roundtrip() {
    use yinz_types::agent::{
        control::{AgentRequest, AgentResponse},
        launch::*,
    };
    test_client_roundtrip!(ClientToServerMsg::AgentControl(AgentRequest::LaunchSupport));
    test_client_roundtrip!(ClientToServerMsg::AgentControl(
        AgentRequest::LaunchStatus {
            launch_id: "instance.request".into()
        }
    ));
    test_client_roundtrip!(ClientToServerMsg::AgentControl(AgentRequest::Launch {
        launch_id: "instance.request".into(),
        request: LaunchRequest {
            placement: Default::default(),
            spec: Default::default(),
            cwd: Some("/work".into()),
            project: None,
            remote_host: None,
            new_project: None,
            metadata: [(
                "yinz.lifecycle.worker".to_owned(),
                serde_json::json!({"role": "implement", "taskId": "task"}),
            )]
            .into(),
        }
    }));
    for outcome in [
        LaunchOutcome::Pending,
        LaunchOutcome::Rejected,
        LaunchOutcome::Started,
        LaunchOutcome::Failed,
        LaunchOutcome::Cancelled,
        LaunchOutcome::Unknown,
        LaunchOutcome::Conflict,
    ] {
        test_server_roundtrip!(ServerToClientMsg::AgentControl(AgentResponse {
            launch: Some(LaunchReceipt {
                version: 2,
                launch_id: "instance.request".into(),
                request_digest: "a".repeat(64),
                server_instance: "instance".into(),
                outcome,
                phase: LaunchPhase::Aborts,
                reason: Some(LaunchReason::ControllerMoved),
                process: ProcessState::Unknown,
                resources: LaunchManifest {
                    cleanup_pending: true,
                    ..Default::default()
                },
                spawned: None,
                disposition: WorkerDisposition::Unknown,
            }),
            server_instance: Some("instance".into()),
            ..Default::default()
        }));
    }
    // An older server's missing report is distinct from an empty one.
    for prompt_kinds in [
        None,
        Some(vec![]),
        Some(vec!["claude".into(), "echo".into()]),
    ] {
        test_server_roundtrip!(ServerToClientMsg::AgentControl(AgentResponse {
            prompt_kinds,
            ..Default::default()
        }));
    }
}

#[test]
fn closeout_agent_control_json_roundtrip_is_additive() {
    use yinz_types::agent::control::{AgentRequest, AgentResponse, CloseoutFence};
    let fence = CloseoutFence {
        server_instance: "incarnation".into(),
        pane_id: yinz_types::pane_id::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(
            7,
        )),
        provider: "codex".into(),
        conversation: "conversation".into(),
        input_revision: 19,
        turn: "turn".into(),
    };
    test_client_roundtrip!(ClientToServerMsg::AgentControl(
        AgentRequest::CloseoutSupport
    ));
    test_client_roundtrip!(ClientToServerMsg::AgentControl(
        AgentRequest::CloseoutSnapshot {
            pane_id: fence.pane_id
        }
    ));
    test_client_roundtrip!(ClientToServerMsg::AgentControl(
        AgentRequest::CloseoutClose {
            fence: fence.clone()
        }
    ));
    test_client_roundtrip!(ClientToServerMsg::AgentControl(
        AgentRequest::CaptureController {
            pane_id: fence.pane_id,
            pane_ref: "123456abcdef".into()
        }
    ));
    test_server_roundtrip!(ServerToClientMsg::AgentControl(AgentResponse {
        closeout_target: Some(fence),
        controller_location: Some(("work".into(), "terminal_7".into())),
        ownership_verified: Some(true),
        watch_cursor: Some("replay-boundary".into()),
        ..Default::default()
    }));
    let legacy: AgentResponse = serde_json::from_value(serde_json::json!({"outcome":"ok", "agents":[], "spawned":null, "output":null,"message":null,"acknowledged":false,"turn_id":null})).unwrap();
    assert!(legacy.closeout_target.is_none() && legacy.watch_cursor.is_none());
}

#[test]
fn issue85_retained_submission_survives_the_server_wire() {
    use yinz_types::agent::control::{
        AgentOutcome, AgentResponse, PromptDelivery, RetainedSubmission,
    };
    let proof = RetainedSubmission {
        server_instance: "incarnation".into(),
        session: "development".into(),
        pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7)),
        kind: "claude".into(),
        cwd: "/repo".into(),
        conversation_id: "conversation-7".into(),
        submission_id: "submission-7".into(),
        turn_id: Some("turn-7".into()),
        prompt_id: "prompt-7".into(),
        acknowledged: true,
        prompt_delivery: PromptDelivery::Started,
        outcome: AgentOutcome::Completed,
        message: Some("The submitted turn completed.".into()),
        answered: true,
        quiescent: true,
    };
    test_server_roundtrip!(ServerToClientMsg::AgentControl(AgentResponse {
        outcome: proof.outcome,
        server_instance: Some(proof.server_instance.clone()),
        acknowledged: proof.acknowledged,
        submission_id: Some(proof.submission_id.clone()),
        turn_id: proof.turn_id.clone(),
        prompt_delivery: Some(proof.prompt_delivery),
        message: proof.message.clone(),
        retained_submission: Some(proof),
        ..Default::default()
    }));
    let legacy: AgentResponse = serde_json::from_value(serde_json::json!({
        "outcome":"target_closed", "agents":[], "spawned":null, "output":null,
        "message":"target pane does not exist", "acknowledged":false, "turn_id":null
    }))
    .unwrap();
    assert!(legacy.retained_submission.is_none());
}

#[test]
fn structured_render_messages_roundtrip() {
    test_client_roundtrip!(ClientToServerMsg::StructuredRenderSupport { supported: true });
    test_client_roundtrip!(ClientToServerMsg::RenderFrameAck { seq: 123 });
    test_server_roundtrip!(ServerToClientMsg::RenderFrame {
        frame: vec![0, 1, 2, 255]
    });
}

#[test]
fn render_negotiation_presence_and_legacy_wire_tags() {
    use crate::ipc::{ProtoClientToServerMsg as Client, ProtoServerToClientMsg as Server};
    use yinz_types::render_negotiation::{Agreement, Decision, Offer, Request};
    for revision in [None, Some(0), Some(1), Some(2)] {
        let wire = revision.map_or_else(|| vec![0x22, 0], |r| vec![0x22, 2, 0x48, r]);
        let typed = ServerToClientMsg::try_from(Server::decode(wire.as_slice()).unwrap()).unwrap();
        assert!(
            matches!(&typed, ServerToClientMsg::Connected { native_render_revision, .. } if *native_render_revision == revision.map(u32::from))
        );
        assert_eq!(Server::from(typed).encode_to_vec(), wire);
    }
    for (typed, wire) in [
        (
            ClientToServerMsg::StructuredRenderSupport { supported: true },
            vec![0xd2, 2, 2, 8, 1],
        ),
        (
            ClientToServerMsg::RenderFrameAck { seq: 1 },
            vec![0xda, 2, 2, 8, 1],
        ),
        (
            ClientToServerMsg::NativeRenderRequest(Request::Offer(Offer {
                versions: vec![],
                features: 0,
                media: 0,
                proof: None,
            })),
            vec![0xea, 2, 2, 0x0a, 0],
        ),
        (
            ClientToServerMsg::NativeRenderRequest(Request::Withdraw),
            vec![0xea, 2, 2, 0x12, 0],
        ),
    ] {
        assert_eq!(
            Client::try_from(typed.clone()).unwrap().encode_to_vec(),
            wire
        );
        assert_eq!(
            ClientToServerMsg::try_from(Client::decode(wire.as_slice()).unwrap()).unwrap(),
            typed
        );
    }
    for (typed, wire) in [
        (
            ServerToClientMsg::Render {
                content: "A".into(),
            },
            vec![10, 3, 10, 1, 65],
        ),
        (
            ServerToClientMsg::RenderFrame { frame: vec![1] },
            vec![0x9a, 2, 3, 10, 1, 1],
        ),
    ] {
        assert_eq!(Server::from(typed).encode_to_vec(), wire);
    }
    for decision in [
        Decision::Selected(Agreement::default()),
        Decision::Withdrawn(17),
        Decision::Rejected("no common version".into()),
    ] {
        let typed = ServerToClientMsg::NativeRenderResult(decision);
        let bytes = Server::from(typed.clone()).encode_to_vec();
        assert_eq!(
            ServerToClientMsg::try_from(Server::decode(bytes.as_slice()).unwrap()).unwrap(),
            typed
        );
    }
}

#[test]
fn native_resume_incoming_attach_claim_roundtrip() {
    use yinz_types::{session_update::ServerIdentity, update_client::*};

    let operation = "8a2328e7-6ecc-4ecb-9534-31228ac5a5ad".to_owned();
    let claim = NativeClaim {
        attempt: "80b18ee3-2902-4134-98a2-80989dba2280".parse().unwrap(),
        generation: 2,
        destination: ServerIdentity {
            server_pid: 101,
            server_instance: "destination".into(),
        },
    };
    let source_client = ClientId::new(7);
    test_client_roundtrip!(ClientToServerMsg::AttachClient {
        cli_assets: CliAssets {
            native_update: Some(NATIVE_RESUME_REVISION),
            native_resume: Some(claim),
            update_resume: Some((operation.clone(), source_client)),
            ..Default::default()
        },
        tab_number_to_focus: None,
        pane_to_focus: None,
    });
    assert!(CliAssets::default().native_update.is_none());
    assert!(CliAssets::default().native_resume.is_none());
    assert!(!CliAssets::default().supports_in_place_update);
}

#[test]
fn native_promotion_ticket_roundtrip() {
    use yinz_types::{session_update::ServerIdentity, update_client::*};

    let ticket = NativePromotion {
        grant: NativeGrant {
            revision: NATIVE_RESUME_REVISION,
            operation: "8a2328e7-6ecc-4ecb-9534-31228ac5a5ad".to_owned(),
            source_client: ClientId::new(7),
            claim: NativeClaim {
                attempt: "80b18ee3-2902-4134-98a2-80989dba2280".parse().unwrap(),
                generation: 2,
                destination: ServerIdentity {
                    server_pid: 101,
                    server_instance: "destination".into(),
                },
            },
        },
        measurement: 3,
        sequence: 1,
        receipt: "7fd3af5d-e624-4b43-98ae-0f39c2f0d92c".parse().unwrap(),
    };
    test_client_roundtrip!(ClientToServerMsg::AttachClient {
        cli_assets: CliAssets {
            update_resume: Some((ticket.grant.operation.clone(), ticket.grant.source_client)),
            native_promotion: Some(ticket),
            ..Default::default()
        },
        tab_number_to_focus: None,
        pane_to_focus: None,
    });
    assert!(CliAssets::default().native_promotion.is_none());
}

#[test]
fn native_remote_participant_roundtrip() {
    use yinz_types::update_client::NATIVE_PARTICIPANT_REVISION;

    // A remote window's participant opening (#260), and its promoted successor's.
    for native_remote in [true, false] {
        test_client_roundtrip!(ClientToServerMsg::AttachClient {
            cli_assets: CliAssets {
                native_participant: Some(NATIVE_PARTICIPANT_REVISION),
                native_remote,
                supports_source_update: true,
                ..Default::default()
            },
            tab_number_to_focus: None,
            pane_to_focus: None,
        });
    }
    assert!(!CliAssets::default().native_remote);
}

#[test]
fn connection_survives_both_openings_and_is_unknown_from_older_clients() {
    use crate::client_server_contract::client_server_contract::CliAssets as WireCliAssets;
    use crate::ipc::ProtoClientToServerMsg;
    for (over_ssh, over_quic) in [
        (None, None),
        (Some(false), None),
        (Some(true), Some(false)),
        (Some(true), Some(true)),
    ] {
        let assets = CliAssets {
            over_ssh,
            over_quic,
            ..Default::default()
        };
        for message in [
            ClientToServerMsg::FirstClientConnected {
                cli_assets: assets.clone(),
            },
            ClientToServerMsg::AttachClient {
                cli_assets: assets.clone(),
                tab_number_to_focus: None,
                pane_to_focus: None,
            },
        ] {
            let proto = ProtoClientToServerMsg::try_from(message.clone()).unwrap();
            let decoded = ProtoClientToServerMsg::decode(proto.encode_to_vec().as_slice()).unwrap();
            let decoded = ClientToServerMsg::try_from(decoded).unwrap();
            let (ClientToServerMsg::FirstClientConnected { cli_assets }
            | ClientToServerMsg::AttachClient { cli_assets, .. }) = &decoded
            else {
                panic!("expected an opening message");
            };
            assert_eq!(
                (cli_assets.over_ssh, cli_assets.over_quic),
                (over_ssh, over_quic)
            );
            assert_eq!(decoded, message);
        }
        // The live-update journal stores the assets as JSON.
        let json = serde_json::to_value(&assets).unwrap();
        let stored = |key| json.get(key).and_then(|value| value.as_bool());
        assert_eq!(
            (stored("over_ssh"), stored("over_quic")),
            (over_ssh, over_quic)
        );
        assert_eq!(serde_json::from_value::<CliAssets>(json).unwrap(), assets);
    }

    // Clients built before tags 32 and 34 never write them.
    let older = WireCliAssets {
        terminal_window_size: Some(Size { rows: 24, cols: 80 }.into()),
        ..Default::default()
    };
    let decoded = WireCliAssets::decode(older.encode_to_vec().as_slice()).unwrap();
    let decoded = CliAssets::try_from(decoded).unwrap();
    assert_eq!((decoded.over_ssh, decoded.over_quic), (None, None));
    let mut json = serde_json::to_value(CliAssets {
        over_ssh: Some(true),
        ..Default::default()
    })
    .unwrap();
    assert!(json.as_object_mut().unwrap().remove("over_ssh").is_some());
    assert_eq!(
        serde_json::from_value::<CliAssets>(json).unwrap().over_ssh,
        None
    );
}

#[test]
fn detached_creation_roundtrip() {
    for creates_detached in [true, false] {
        test_client_roundtrip!(ClientToServerMsg::FirstClientConnected {
            cli_assets: CliAssets {
                creates_detached,
                ..Default::default()
            },
        });
    }
    assert!(!CliAssets::default().creates_detached);
}

#[test]
fn notify_if_yielded_agent_control_roundtrip() {
    use yinz_types::agent::control::{
        AgentOutcome, AgentRequest, AgentResponse, ControllerTarget, ControllerYield,
    };
    for expected in [
        ControllerYield::Question { token: "q".into() },
        ControllerYield::Completion { input_revision: 4 },
    ] {
        let request = AgentRequest::NotifyIfYielded {
            pane_ref: "123456abcdef".into(),
            target: ControllerTarget {
                pane_id: "terminal_7".parse().unwrap(),
                server_instance: "s".into(),
                provider: "pi".into(),
                conversation: "c".into(),
                turn: "t".into(),
            },
            expected,
            expires_at_unix_ms: yinz_types::units::UnixMillis::new(123456789),
            message: "Review".into(),
        };
        let wire = serde_json::to_value(&request).unwrap();
        assert!(
            wire.get("NotifyIfYielded").is_none(),
            "old servers must refuse this request"
        );
        test_client_roundtrip!(ClientToServerMsg::AgentControl(request));
    }
    for outcome in [AgentOutcome::Expired, AgentOutcome::InputRevisionMismatch] {
        test_server_roundtrip!(ServerToClientMsg::AgentControl(AgentResponse::new(outcome)));
    }
}

#[test]
fn a_top_row_cutout_covers_a_row_by_default_and_is_empty_only_at_the_start() {
    use crate::client_server_contract::client_server_contract::{
        client_to_server_msg, ClientToServerMsg as ProtoClientToServerMsg, CutoutColumnsMsg,
        TopRowCutoutMsg,
    };
    let decode = |start, end| {
        ClientToServerMsg::try_from(ProtoClientToServerMsg {
            message: Some(client_to_server_msg::Message::TopRowCutout(
                TopRowCutoutMsg {
                    // Windows from before `rows` leave it out, which decodes as 0.
                    columns: Some(CutoutColumnsMsg {
                        start,
                        end,
                        rows: 0,
                    }),
                },
            )),
            ..Default::default()
        })
    };
    assert!(decode(9, 9).is_err());
    assert!(decode(9, 0).is_err());
    assert!(decode(0, 0).is_ok());
    assert_eq!(
        decode(9, 12).unwrap(),
        ClientToServerMsg::TopRowCutout {
            columns: Some(yinz_types::data::CutoutColumns {
                start: 9,
                end: 12,
                rows: 1,
            }),
        }
    );
}

#[test]
fn legacy_scheme_git_alias_preserves_absence_and_rejects_present_invalid_runs() {
    use crate::client_server_contract::client_server_contract::ClientToServerMsg as Proto;
    use yinz_types::input::git_plugin::{GitPlugin, GitRevision};
    let git = |entry: &str| {
        RunPluginLocation::Git(GitPlugin {
            repo: "https://example.com/plugin.git".into(),
            entrypoint: entry.into(),
            revision: Some(GitRevision::Branch("main".into())),
        })
    };
    let wire = |name: &str, run_plugin| {
        let msg = ClientToServerMsg::Action {
            action: Action::NewTiledPluginPane {
                plugin: RunPluginOrAlias::Alias(PluginAlias {
                    name: name.into(),
                    run_plugin,
                    ..Default::default()
                }),
                pane_name: None,
                skip_cache: false,
                cwd: None,
                no_focus: false,
                tab_id: None,
            },
            terminal_id: None,
            client_id: None,
            is_cli_client: true,
        };
        let bytes = Proto::try_from(msg).unwrap().encode_to_vec();
        crate::ipc::convert_client_message(Proto::decode(bytes.as_slice()).unwrap(), &bytes)
    };
    for name in ["file:/tmp/old%2Escm", "git://plugin?repo=%2Ftmp%2Ftools"] {
        let ClientToServerMsg::RetiredPlugin(reason) = wire(name, None).unwrap() else {
            panic!("retired selector reached dispatch: {name}")
        };
        assert!(reason.contains("plugin.kdl"), "{reason}");
    }
    for name in [
        "git:tools",
        "git://plugin?repo=https%3A%2F%2Fexample.com%2Fp.git&entrypoint=plugin.kdl&branch=release.scm",
    ] {
        assert!(matches!(
            wire(name, None).unwrap(),
            ClientToServerMsg::Action { .. }
        ));
    }
    for entry in ["src/main.scm", ""] {
        let result = wire(
            "peer",
            Some(RunPlugin {
                location: git(entry),
                ..Default::default()
            }),
        );
        if entry.is_empty() {
            let error = result.unwrap_err();
            assert!(format!("{error:#}").contains("plugin.kdl"), "{error:#}");
        } else {
            let ClientToServerMsg::RetiredPlugin(reason) = result.unwrap() else {
                panic!("retired alias must never reach action dispatch")
            };
            assert!(
                reason.contains(entry) && reason.contains("plugin.kdl"),
                "{reason}"
            );
        }
    }
    for run in [
        None,
        Some(RunPlugin {
            location: git("src/plugin.kdl"),
            initial_cwd: Some("/project".into()),
            configuration: PluginUserConfiguration::new(BTreeMap::from([(
                "key".into(),
                "value".into(),
            )])),
            ..Default::default()
        }),
    ] {
        let ClientToServerMsg::Action {
            action:
                Action::NewTiledPluginPane {
                    plugin: RunPluginOrAlias::Alias(alias),
                    ..
                },
            ..
        } = wire("peer", run.clone()).unwrap()
        else {
            panic!("lost alias")
        };
        assert_eq!(
            alias.run_plugin.as_ref().map(|r| &r.location),
            run.as_ref().map(|r| &r.location)
        );
        assert_eq!(
            alias.run_plugin.as_ref().map(|r| &r.initial_cwd),
            run.as_ref().map(|r| &r.initial_cwd)
        );
        assert_eq!(
            alias.run_plugin.as_ref().map(|r| &r.configuration),
            run.as_ref().map(|r| &r.configuration)
        );
    }
}

#[test]
fn compact_pane_text_size_round_trips_and_rejects_unknown_choices() {
    use crate::client_server_contract::client_server_contract as proto;
    use proto::client_to_server_msg::Message;
    use yinz_types::structured_render::PaneTextSize;
    for choice in [
        PaneTextSize::Normal,
        PaneTextSize::Compact,
        PaneTextSize::Reset,
        PaneTextSize::Smaller,
        PaneTextSize::Larger,
    ] {
        test_client_roundtrip!(ClientToServerMsg::PaneTextSize(choice));
    }
    for choice in [0, 6, -1] {
        let message = proto::ClientToServerMsg {
            message: Some(Message::PaneTextSize(proto::PaneTextSizeMsg { choice })),
            ..Default::default()
        };
        assert!(ClientToServerMsg::try_from(message).is_err(), "{choice}");
    }
}

#[test]
fn pane_grid_reports_and_mouse_roundtrip() {
    use yinz_types::structured_render::{PaneMetrics, PaneMouse, ScaledCells};
    test_client_roundtrip!(ClientToServerMsg::PaneMetrics(PaneMetrics {
        epoch: 4,
        revision: 2,
        normal: (8, 20),
        scaled: ScaledCells::compact((6, 16))
    }));
    test_client_roundtrip!(ClientToServerMsg::PaneMetrics(PaneMetrics {
        epoch: 4,
        revision: 2,
        normal: (10, 20),
        scaled: ScaledCells::measure(|scale| (scale.percent() / 10, scale.percent() / 5))
    }));
    // A count this version does not know, a length no cell has, and a compact cell that is not
    // the one the older fields give.
    for (cells, compact) in [
        (vec![8; 24], 8),
        (vec![70_000; 26], 8),
        (vec![5000; 26], 5000),
        (vec![9; 26], 8),
    ] {
        use crate::client_server_contract::client_server_contract as proto;
        let message = proto::ClientToServerMsg {
            message: Some(proto::client_to_server_msg::Message::PaneMetrics(
                proto::PaneMetricsMsg {
                    epoch: 1,
                    revision: 1,
                    width: 10,
                    height: 10,
                    compact_width: compact,
                    compact_height: compact,
                    scaled_cells: cells,
                },
            )),
            ..Default::default()
        };
        assert!(ClientToServerMsg::try_from(message).is_err());
    }
    test_client_roundtrip!(ClientToServerMsg::PaneMouse(PaneMouse {
        epoch: 4,
        revision: 2,
        token: 9,
        dx: 6,
        dy: 2,
        event: yinz_types::mouse::MouseEvent::new_left_press_event(
            yinz_types::position::Position::new(1, 2)
        )
    }));
}

#[test]
fn an_explicit_plugin_target_cannot_be_downgraded_to_the_callers_pane() {
    use crate::client_server_contract::client_server_contract::{
        action::ActionType, Action as IpcAction,
    };
    let action = Action::NewInPlacePluginPane {
        pane_id_to_replace: Some(PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(
            17,
        ))),
        plugin: RunPluginOrAlias::Alias(PluginAlias::default()),
        pane_name: None,
        skip_cache: false,
        close_replaced_pane: true,
        no_focus: false,
        tab_id: None,
    };
    let mut wire = IpcAction::try_from(action).unwrap();
    let Some(ActionType::TargetedInPlacePluginPane(launch)) = &mut wire.action_type else {
        panic!("legacy servers would replace the caller");
    };
    launch.pane_id_to_replace = None;
    assert!(Action::try_from(wire).is_err());
}

#[test]
fn a_malformed_in_place_target_cannot_fall_back_to_the_caller() {
    use crate::client_server_contract::client_server_contract as wire;
    let request = wire::Action {
        action_type: Some(wire::action::ActionType::NewInPlacePane(
            wire::NewInPlacePaneAction {
                pane_id_to_replace: Some(wire::PaneId::default()),
                close_replaced_pane: true,
                ..Default::default()
            },
        )),
    };
    assert!(Action::try_from(request).is_err());
}

#[test]
fn explicit_default_shell_rejects_ambiguous_programs_and_targets() {
    use crate::client_server_contract::client_server_contract as wire;
    let valid = wire::RunCommandAction {
        cwd: Some("/project".into()),
        target: Some(wire::PaneTarget {
            kind: Some(wire::pane_target::Kind::Local(true)),
            ..Default::default()
        }),
        use_default_shell: true,
        ..Default::default()
    };
    let decoded = RunCommandAction::try_from(valid.clone()).unwrap();
    assert!(decoded.use_default_shell);
    assert_eq!(wire::RunCommandAction::from(decoded), valid);
    for request in [
        wire::RunCommandAction {
            command: "job".into(),
            ..valid.clone()
        },
        wire::RunCommandAction {
            args: vec!["arg".into()],
            ..valid.clone()
        },
        wire::RunCommandAction {
            cwd: None,
            ..valid.clone()
        },
        wire::RunCommandAction {
            remote_default_shell: true,
            ..valid.clone()
        },
        wire::RunCommandAction {
            target: Some(wire::PaneTarget {
                kind: Some(wire::pane_target::Kind::SshHost("remote".into())),
                ..Default::default()
            }),
            ..valid.clone()
        },
    ] {
        assert!(RunCommandAction::try_from(request).is_err());
    }
    let layout_run = wire::Run {
        run_type: Some(wire::run::RunType::Command(valid.clone())),
    };
    assert!(Run::try_from(layout_run).is_err());
    let slot = wire::CommandOrPlugin {
        command_or_plugin_type: Some(wire::command_or_plugin::CommandOrPluginType::Command(valid)),
    };
    assert!(CommandOrPlugin::try_from(slot).is_err());
}

#[test]
fn a_mouse_offset_is_one_more_field_of_the_action_an_older_server_reads() {
    use crate::client_server_contract::client_server_contract::{
        client_to_server_msg::Message, ClientToServerMsg as ProtoClientToServerMsg,
        PointerOffsetMsg,
    };
    use yinz_types::pointer::PointerOffset;

    let event = MouseEvent::new_left_press_event(Position::new(3, 9));
    let action = ClientToServerMsg::Action {
        action: Action::MouseEvent { event },
        terminal_id: None,
        client_id: None,
        is_cli_client: false,
    };
    let mouse = ClientToServerMsg::Mouse {
        event,
        offset: PointerOffset::new((6, 15), (7, 16)).unwrap(),
    };
    test_client_roundtrip!(mouse.clone());
    test_client_roundtrip!(action.clone());

    let sent = |offset: Option<PointerOffsetMsg>| {
        let mut proto = ProtoClientToServerMsg::try_from(mouse.clone()).unwrap();
        let Some(Message::Action(msg)) = &mut proto.message else {
            panic!("a mouse event must stay an action on the wire");
        };
        assert!(msg.pointer_offset.is_some());
        msg.pointer_offset = offset;
        proto
    };
    // Without the field it is byte for byte what older clients send.
    let older = ProtoClientToServerMsg::try_from(action.clone()).unwrap();
    assert_eq!(sent(None).encode_to_vec(), older.encode_to_vec());
    // An offset that fits no cell costs the offset, never the click.
    for (dx, dy, cell_width, cell_height) in [
        (7, 0, 7, 16),
        (0, 16, 7, 16),
        (0, 0, 0, 0),
        (0, 0, 65_543, 16),
        (0, 0, 4097, 16),
    ] {
        let proto = sent(Some(PointerOffsetMsg {
            dx,
            dy,
            cell_width,
            cell_height,
        }));
        assert_eq!(ClientToServerMsg::try_from(proto).unwrap(), action);
    }
}

#[test]
fn pixel_motion_and_its_mouse_request_round_trip() {
    use crate::client_server_contract::client_server_contract::server_to_client_msg;
    use crate::ipc::ProtoServerToClientMsg;
    use yinz_types::pointer::{PixelMotion, PointerOffset, WantedMotion};
    use yinz_types::structured_render::PaneMouse;

    let event = MouseEvent::new_buttonless_motion(Position::new(3, 9));
    test_client_roundtrip!(ClientToServerMsg::PixelMotion(PixelMotion::Cell {
        event,
        offset: PointerOffset::new((0, 0), (1, 1)).unwrap(),
    }));
    test_client_roundtrip!(ClientToServerMsg::PixelMotion(PixelMotion::Pane(
        PaneMouse {
            epoch: 2,
            revision: 3,
            token: 4,
            dx: 5,
            dy: 6,
            event,
        }
    )));
    // Older peers know only the flag, for both kinds of motion.
    for (wanted, flag) in [
        (WantedMotion::PerCell, false),
        (WantedMotion::PastGrid, true),
        (WantedMotion::Pixels, true),
    ] {
        test_server_roundtrip!(ServerToClientMsg::SetPixelMotion(wanted));
        let proto = ProtoServerToClientMsg::from(ServerToClientMsg::SetPixelMotion(wanted));
        assert_eq!(
            proto.message,
            Some(server_to_client_msg::Message::SetPixelMotion(flag))
        );
    }
}

/// A peer from before the count leaves it out, and one that sends too many lines gets the most
/// that one event scrolls.
#[test]
fn wheel_lines_are_zero_without_a_count_and_limited() {
    use crate::client_server_contract::client_server_contract::MouseEvent as ProtoMouseEvent;

    let notch = MouseEvent::new_scroll_up_event(Position::new(3, 4));
    let encoded = ProtoMouseEvent::try_from(notch).unwrap();
    assert_eq!(encoded.wheel_lines, 0);
    for (sent, received) in [
        (0, 0),
        (1, 1),
        (20, 20),
        (21, 20),
        (256, 20),
        (u32::MAX, 20),
    ] {
        let event = ProtoMouseEvent {
            wheel_lines: sent,
            ..encoded.clone()
        };
        assert_eq!(
            MouseEvent::try_from(event).unwrap(),
            MouseEvent {
                wheel_lines: received,
                ..notch
            }
        );
    }
}

fn app_pane_requests() -> Vec<yinz_types::app_pane::AppPaneRequest> {
    use yinz_types::app_pane::{AppPane, AppPaneId, AppPaneRequest, MAX_APPS};
    let apps = |count: usize| (0..count as u64).map(AppPaneId::new).collect();
    vec![
        AppPaneRequest::Open(AppPane::new(AppPaneId::new(u64::MAX), "editor")),
        AppPaneRequest::Close(AppPaneId::new(0)),
        AppPaneRequest::Find {
            question: u64::MAX,
            apps: apps(MAX_APPS),
        },
        AppPaneRequest::Find {
            question: 1,
            apps: apps(0),
        },
    ]
}

/// What a window says is untrusted text. A newer window can also ask for something else.
#[test]
fn app_pane_requests_that_are_malformed_are_rejected() {
    use crate::client_server_contract::client_server_contract::{
        app_pane_msg::Request, client_to_server_msg::Message, AppPaneFindMsg, AppPaneMsg,
        AppPaneOpenMsg, ClientToServerMsg as ProtoClientToServerMsg,
    };
    let read = |request| {
        ClientToServerMsg::try_from(ProtoClientToServerMsg {
            message: Some(Message::AppPane(AppPaneMsg { request })),
            ..Default::default()
        })
    };
    let app = || "app-0000000000000001".to_owned();
    let find = |apps: Vec<String>| Some(Request::Find(AppPaneFindMsg { question: 1, apps }));
    assert!(read(Some(Request::Close(app()))).is_ok());
    assert!(read(None).is_err());
    assert!(read(find(vec![app(); yinz_types::app_pane::MAX_APPS + 1])).is_err());
    for wrong in ["", "app-1", "app-000000000000000G", "../0000000000000001"] {
        let open = AppPaneOpenMsg {
            app: wrong.into(),
            program: "editor".into(),
        };
        assert!(read(Some(Request::Open(open))).is_err(), "{wrong:?}");
        assert!(
            read(Some(Request::Close(wrong.into()))).is_err(),
            "{wrong:?}"
        );
        assert!(read(find(vec![app(), wrong.into()])).is_err(), "{wrong:?}");
    }
    // The name of the program is only shown.
    let open = AppPaneOpenMsg {
        app: app(),
        program: "ed\u{1b}[31m\nitor".into(),
    };
    let Ok(ClientToServerMsg::AppPane(yinz_types::app_pane::AppPaneRequest::Open(app))) =
        read(Some(Request::Open(open)))
    else {
        panic!("expected a request");
    };
    assert_eq!(app.program(), "ed[31mitor");
}

/// A newer window can ask for something else.
#[test]
fn an_unknown_request_about_the_keys_of_an_app_is_rejected() {
    use crate::client_server_contract::client_server_contract::{
        client_to_server_msg::Message, AppKeysMsg, ClientToServerMsg as ProtoClientToServerMsg,
    };
    let unknown = ProtoClientToServerMsg {
        message: Some(Message::AppKeys(AppKeysMsg { request: None })),
        ..Default::default()
    };
    assert!(ClientToServerMsg::try_from(unknown).is_err());
}

/// A client that does not know that a session can end reads an ordinary exit.
#[test]
fn app_pane_session_end_is_a_normal_exit_for_older_clients() {
    use crate::client_server_contract::client_server_contract::{
        server_to_client_msg::Message, ExitReason as ProtoExitReason,
        ServerToClientMsg as ProtoServerToClientMsg,
    };
    let message = ProtoServerToClientMsg::from(ServerToClientMsg::Exit {
        exit_reason: ExitReason::SessionEnded,
    });
    let Some(Message::Exit(exit)) = message.message else {
        panic!("expected an exit");
    };
    assert_eq!(exit.exit_reason, ProtoExitReason::Normal as i32);
    assert_eq!(exit.payload, None);
}
