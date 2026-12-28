use crate::delivery::Delivery;
use crate::migration::{PtyRequest, ScreenRequest};
use crate::pty::{PendingSpawn, PendingTerminalSpawn, PtyInstruction};
use crate::route::NotificationEnd;
use crate::screen::{
    ApplyLayoutRequest, OverrideLayoutCompleteRequest, OverrideTabCleanup, ScreenInstruction,
};
use crate::thread_bus::ThreadSenders;
use crate::ClientId;
use std::time::Instant;
use yinz_runtime::channels::{unbounded, Shutdown};
use yinz_runtime::errors::prelude::*;
use yinz_types::agent::report::{AgentReport, AgentReportState};
use yinz_types::data::PaneId;
use yinz_types::input::command::TerminalAction;
use yinz_types::input::layout::TiledPaneLayout;
use yinz_types::internal_ids::{ProcessId, TabId, TerminalId};

fn report() -> AgentReport {
    AgentReport {
        report_id: "00000000-0000-4000-8000-000000000001".into(),
        pane_id: PaneId::Terminal(TerminalId::new(1)),
        state: AgentReportState::Clear,
        event: None,
        trace: false,
        process_id: ProcessId::new(42),
        kind: "claude".into(),
    }
}

/// One of each screen instruction whose producer acts on a failed delivery.
fn required_screen_instructions() -> Vec<ScreenInstruction> {
    let client = ClientId::new(1);
    vec![
        ScreenInstruction::SessionMigration(ScreenRequest::ReadersPaused {
            operation: "update".into(),
            result: Ok(vec![]),
        }),
        ScreenInstruction::ConfirmTerminalPlacement(TerminalId::new(1), 0),
        ScreenInstruction::ApplyLayout(Box::new(ApplyLayoutRequest {
            layout: TiledPaneLayout::default(),
            floating_panes_layout: vec![],
            new_pane_pids: vec![],
            new_floating_pane_pids: vec![],
            adopted_terminals: vec![],
            new_plugin_ids: Default::default(),
            tab_id: TabId::new(0),
            should_change_focus_to_new_tab: false,
            client_id: client,
            completion_tx: None,
            blocking_terminal: None,
        })),
        ScreenInstruction::OverrideLayoutComplete(Box::new(OverrideLayoutCompleteRequest {
            tab_results: vec![],
            failed_tabs: vec![],
            tab_cleanup: OverrideTabCleanup::default(),
            retain_existing_terminal_panes: false,
            retain_existing_plugin_panes: false,
            client_id: client,
            completion_tx: None,
        })),
        ScreenInstruction::SaveSession(client, None),
        ScreenInstruction::SaveEndingSession(NotificationEnd::detached()),
        ScreenInstruction::AgentReport(report(), Instant::now()),
    ]
}

fn required_pty_instructions() -> [PtyInstruction; 2] {
    [
        PtyInstruction::SessionMigration(PtyRequest::Resume),
        // A spawn worker owns cleanup until the PTY thread has accepted the handoff.
        PtyInstruction::SpawnResolved(PendingSpawn::Terminal(
            PendingTerminalSpawn {
                terminal_id: TerminalId::new(1),
                generation: 1,
                terminal_action: TerminalAction::RunCommand(Default::default()),
            },
            Err(anyhow!("spawn failed")),
        )),
    ]
}

#[test]
fn delivery_follows_the_instruction_type_for_every_producer() {
    for instruction in required_screen_instructions() {
        let label: &'static str = (&instruction).into();
        assert_eq!(instruction.delivery(), Delivery::Required, "{label}");
    }
    for instruction in [
        ScreenInstruction::Render,
        ScreenInstruction::Exit,
        ScreenInstruction::RemoveClient(ClientId::new(1)),
    ] {
        let label: &'static str = (&instruction).into();
        assert_eq!(instruction.delivery(), Delivery::BestEffort, "{label}");
    }
    for instruction in required_pty_instructions() {
        let label: &'static str = (&instruction).into();
        assert_eq!(instruction.delivery(), Delivery::Required, "{label}");
    }
    assert_eq!(PtyInstruction::Exit.delivery(), Delivery::BestEffort);
}

#[test]
fn required_instructions_report_a_lost_delivery_during_shutdown() {
    let shutdown = Shutdown::default();
    let (screen, screen_receiver) = unbounded();
    let (pty, pty_receiver) = unbounded();
    let senders = ThreadSenders {
        to_screen: Some(shutdown.sender(screen)),
        to_pty: Some(shutdown.sender(pty)),
        ..Default::default()
    };
    shutdown.begin();
    drop(screen_receiver);
    drop(pty_receiver);

    for instruction in required_screen_instructions() {
        let label: &'static str = (&instruction).into();
        assert!(senders.send_to_screen(instruction).is_err(), "{label}");
    }
    for instruction in required_pty_instructions() {
        let label: &'static str = (&instruction).into();
        assert!(senders.send_to_pty(instruction).is_err(), "{label}");
    }
    // Best-effort instructions are lost quietly once the session is shutting down.
    senders.send_to_screen(ScreenInstruction::Render).unwrap();
    senders.send_to_pty(PtyInstruction::Exit).unwrap();
}
