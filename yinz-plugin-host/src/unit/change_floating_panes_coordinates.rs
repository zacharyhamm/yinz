use super::*;
use yinz_bus::screen::ScreenInstruction;
use yinz_runtime::channels::{self, SenderWithContext};
use yinz_types::data::{PaneId, PermissionType};
use yinz_types::geometry::FloatingPaneCoordinates;
use yinz_types::internal_ids::TerminalId;

#[test]
fn a_plugin_moving_panes_does_not_ask_to_float_tiled_ones() {
    let mut env = crate::test_env::test_env();
    *env.permissions.lock().unwrap() = Some([PermissionType::ChangeApplicationState].into());
    let (to_screen, instructions) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(to_screen));
    let placements = vec![(
        PaneId::Terminal(TerminalId::new(1)),
        FloatingPaneCoordinates::default(),
    )];

    run_plugin_command(
        &mut env,
        PluginCommand::ChangeFloatingPanesCoordinates(placements.clone()),
    )
    .unwrap();

    let (instruction, _) = instructions.try_recv().unwrap();
    let ScreenInstruction::ChangeFloatingPanesCoordinates(sent, float_tiled_panes, _) = instruction
    else {
        panic!("expected a coordinates change, got {instruction:?}");
    };
    assert_eq!(sent, placements);
    assert!(!float_tiled_panes);
}
