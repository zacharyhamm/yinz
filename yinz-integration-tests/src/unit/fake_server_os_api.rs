use super::*;

#[test]
fn reserved_terminal_leaves_launch_input_with_the_writer_until_spawn() {
    let server = FakeServerOsApi::default();
    let id = server.reserve_terminal_id().unwrap();
    let input = b"make test\r";

    // The screen can finish laying out the tab before the spawn worker runs.
    assert_eq!(server.write_to_tty_stdin(id, input).unwrap(), 0);
    let _spawn = server
        .spawn_with_id(
            id,
            TerminalAction::RunCommand(RunCommand::default()),
            Box::new(|_, _, _| {}),
        )
        .unwrap();
    assert_eq!(server.write_to_tty_stdin(id, input).unwrap(), input.len());
    let terminal = crate::FakePtyHandle {
        terminal_id: id,
        shared_ptys: server.shared_ptys,
    };
    assert_eq!(terminal.stdin_bytes(), input);
}
