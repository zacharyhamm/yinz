//! The parts of an instruction's profile that its payload decides, not its variant alone.

use crate::route::NotificationEnd;
use crate::screen::{
    AtCommit, Migrating, MigrationAdmission, PaneRefs, PaneTarget, ScreenInstruction, TabTarget,
};
use crate::{ClientId, PaneId, PluginId, TerminalId};
use tokio::sync::oneshot;
use yinz_config::config::Config;
use yinz_config::screen_config::ScreenConfig;
use yinz_types::input::keybinds::Keybinds;
use yinz_types::internal_ids::{TabId, TabNumber, TabPosition};

const CLIENT: ClientId = ClientId::new(7);
const PANE: PaneId = PaneId::Terminal(TerminalId::new(3));
const PLUGIN_PANE: PaneId = PaneId::Plugin(PluginId::new(4));

fn completion() -> Option<NotificationEnd> {
    let (tx, _) = oneshot::channel();
    Some(NotificationEnd::new(tx))
}

fn attachment(mut instruction: ScreenInstruction) -> Option<ClientId> {
    instruction.profile().attachment
}

/// The pane a single-pane profile names, and whether it carries the instruction's completion.
fn one(instruction: &mut ScreenInstruction) -> Option<(PaneId, bool)> {
    match instruction.profile().panes {
        PaneRefs::One { pane, completion } => Some((pane, completion.is_some())),
        _ => None,
    }
}

#[test]
fn a_pane_exit_closes_while_a_migration_prepares_but_a_requested_close_waits() {
    for (mut instruction, preparing) in [
        (
            ScreenInstruction::ClosePane(PANE, None, None, Some(0)),
            true,
        ),
        (
            ScreenInstruction::ClosePane(PANE, Some(CLIENT), None, None),
            false,
        ),
        (
            ScreenInstruction::ClosePane(PANE, None, completion(), None),
            false,
        ),
    ] {
        let profile = instruction.profile();
        assert_eq!(
            profile.migration,
            MigrationAdmission {
                preparing,
                migrating: Migrating::Never,
                at_commit: AtCommit::Discard,
            },
            "{instruction:?}"
        );
        assert!(matches!(profile.panes, PaneRefs::SelfSettled));
    }
}

#[test]
fn only_reports_that_name_an_attachment_are_dropped_with_it() {
    let reconfigure = |client_id| ScreenInstruction::Reconfigure {
        client_id,
        keybinds: Keybinds::default(),
        config: ScreenConfig::from_config(&Config::default()),
    };
    assert_eq!(attachment(reconfigure(CLIENT)), Some(CLIENT));
    assert_eq!(attachment(reconfigure(ClientId::NONE)), None);

    let go_to = |tab, client| ScreenInstruction::GoToTab {
        tab,
        client,
        completion: None,
    };
    assert_eq!(
        attachment(go_to(TabTarget::Number(TabNumber::new(1)), Some(CLIENT))),
        Some(CLIENT)
    );
    assert_eq!(
        attachment(go_to(TabTarget::Id(TabId::new(1)), Some(CLIENT))),
        Some(CLIENT)
    );
    assert_eq!(attachment(go_to(TabTarget::Id(TabId::new(1)), None)), None);
    assert_eq!(
        attachment(go_to(
            TabTarget::Position(TabPosition::new(0)),
            Some(CLIENT)
        )),
        None
    );
    assert_eq!(
        attachment(go_to(TabTarget::Focused(CLIENT), Some(CLIENT))),
        None
    );

    let by_name = |client| ScreenInstruction::GoToTabName("t".into(), None, false, client, None);
    assert_eq!(attachment(by_name(Some(CLIENT))), Some(CLIENT));
    assert_eq!(attachment(by_name(None)), None);

    for client in [Some(CLIENT), None] {
        assert_eq!(
            attachment(ScreenInstruction::AddRedPaneFrameColorOverride(
                client,
                vec![PANE],
                None
            )),
            client
        );
        assert_eq!(
            attachment(ScreenInstruction::ClearPaneFrameColorOverride(
                client,
                vec![PANE]
            )),
            client
        );
    }

    // A focused-pane close or clear reports for the client whose focus it follows; by id it
    // reports for nobody.
    for target in [
        PaneTarget::Focused(CLIENT),
        PaneTarget::Pane(PANE),
        PaneTarget::PaneUnreported(PANE),
    ] {
        let expected = matches!(target, PaneTarget::Focused(_)).then_some(CLIENT);
        assert_eq!(
            attachment(ScreenInstruction::CloseFocus {
                target,
                completion: None,
            }),
            expected
        );
        assert_eq!(
            attachment(ScreenInstruction::ClearScreen {
                target,
                completion: None,
            }),
            expected
        );
    }
}

#[test]
fn a_target_names_a_pane_to_settle_only_as_dispatch_reaches_it_by_id() {
    // A close by id unloads a headless plugin; a close of the focused pane or one a plugin
    // command names leaves it to dispatch.
    let close = |target| ScreenInstruction::CloseFocus {
        target,
        completion: completion(),
    };
    assert!(matches!(
        close(PaneTarget::Pane(PLUGIN_PANE)).profile().panes,
        PaneRefs::UnloadOnClose(PLUGIN_PANE)
    ));
    for target in [
        PaneTarget::Focused(CLIENT),
        PaneTarget::PaneUnreported(PLUGIN_PANE),
    ] {
        assert!(matches!(close(target).profile().panes, PaneRefs::None));
    }

    for target in [PaneTarget::Pane(PANE), PaneTarget::PaneUnreported(PANE)] {
        let mut clear = ScreenInstruction::ClearScreen {
            target,
            completion: completion(),
        };
        assert_eq!(one(&mut clear), Some((PANE, true)));
    }
    let mut clear = ScreenInstruction::ClearScreen {
        target: PaneTarget::Focused(CLIENT),
        completion: completion(),
    };
    assert_eq!(one(&mut clear), None);

    // No producer sends these two as `PaneUnreported`; only `Pane` is settled.
    let undo = |target| ScreenInstruction::UndoRenamePane {
        target,
        completion: completion(),
    };
    let pin = |target| ScreenInstruction::TogglePanePinned {
        target,
        completion: completion(),
    };
    for make in [undo, pin] {
        assert_eq!(one(&mut make(PaneTarget::Pane(PANE))), Some((PANE, true)));
        assert_eq!(one(&mut make(PaneTarget::PaneUnreported(PANE))), None);
        assert_eq!(one(&mut make(PaneTarget::Focused(CLIENT))), None);
    }

    let mut paste = ScreenInstruction::Paste(vec![], Some(PANE), CLIENT, None);
    assert_eq!(one(&mut paste), Some((PANE, false)));
    let mut paste = ScreenInstruction::Paste(vec![], None, CLIENT, completion());
    assert_eq!(one(&mut paste), None);

    // A break to a tab by id or position is refused as a whole; one to a tab by number or to
    // the focused tab is not settled here.
    let break_to = |tab| ScreenInstruction::BreakPanesToTab {
        pane_ids: vec![PANE, PLUGIN_PANE],
        tab,
        should_change_focus_to_target_tab: false,
        client_id: CLIENT,
        completion_tx: completion(),
    };
    for tab in [
        TabTarget::Id(TabId::new(1)),
        TabTarget::Position(TabPosition::new(1)),
    ] {
        let mut instruction = break_to(tab);
        let PaneRefs::Any { panes, completion } = instruction.profile().panes else {
            panic!("{tab:?} is settled as a whole");
        };
        assert_eq!(panes, vec![PANE, PLUGIN_PANE]);
        assert!(completion.is_some());
    }
    for tab in [
        TabTarget::Number(TabNumber::new(1)),
        TabTarget::Focused(CLIENT),
    ] {
        assert!(matches!(break_to(tab).profile().panes, PaneRefs::None));
    }
}

#[test]
fn the_profile_borrows_the_instruction_so_its_answer_goes_out_when_the_instruction_drops() {
    let (tx, rx) = oneshot::channel();
    let mut instruction = ScreenInstruction::WriteToPaneId(
        b"x".to_vec(),
        PLUGIN_PANE,
        Some(NotificationEnd::new(tx)),
    );
    let PaneRefs::One {
        completion: Some(completion),
        ..
    } = instruction.profile().panes
    else {
        panic!("a write by id names its pane with its completion");
    };
    completion.set_exit_status(1);
    completion.set_error_message("refused".into());
    drop(instruction);
    let result = rx.blocking_recv().unwrap();
    assert_eq!(result.exit_status, Some(1));
    assert_eq!(result.error_message.as_deref(), Some("refused"));

    // Several panes without a completion are narrowed in place.
    let mut float = ScreenInstruction::FloatMultiplePanes(vec![PANE, PLUGIN_PANE], CLIENT);
    let PaneRefs::Retain(pane_ids) = float.profile().panes else {
        panic!("floating several panes keeps the ones it can act on");
    };
    pane_ids.retain(|pane| *pane != PLUGIN_PANE);
    assert!(matches!(
        float,
        ScreenInstruction::FloatMultiplePanes(ref pane_ids, _) if *pane_ids == vec![PANE]
    ));
}
