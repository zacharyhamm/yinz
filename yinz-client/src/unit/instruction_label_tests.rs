use crate::ClientInstruction;

#[test]
fn instruction_label_names_the_variant() {
    assert_eq!(ClientInstruction::Render(String::new()).label(), "Render");
    assert_eq!(
        ClientInstruction::SetMouseMode(true).label(),
        "SetMouseMode"
    );
    assert_eq!(
        ClientInstruction::ConfigFileUpdated.label(),
        "ConfigFileUpdated"
    );
    assert_eq!(
        ClientInstruction::ClipboardDrainTimedOut.label(),
        "ClipboardDrainTimedOut"
    );
    // A generation-tagged server message is labelled by the message it carries.
    assert_eq!(
        ClientInstruction::FromServer(3, Box::new(ClientInstruction::UnblockInputThread)).label(),
        "UnblockInputThread"
    );
}
