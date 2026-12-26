use super::*;

fn options(default_cwd: Option<&str>) -> Options {
    Options {
        default_cwd: default_cwd.map(PathBuf::from),
        ..Default::default()
    }
}

#[test]
fn the_clients_directory_beats_the_configured_default() {
    assert_eq!(
        session_start_cwd(Some(Path::new("/asked/for")), &options(Some("/configured"))),
        Some(PathBuf::from("/asked/for"))
    );
}

#[test]
fn the_configured_default_is_used_when_the_client_names_no_directory() {
    assert_eq!(
        session_start_cwd(None, &options(Some("/configured"))),
        Some(PathBuf::from("/configured"))
    );
}

#[test]
fn no_directory_is_chosen_when_neither_names_one() {
    assert_eq!(session_start_cwd(None, &options(None)), None);
}

#[test]
fn a_deleted_startup_directory_returns_an_error() {
    const CHILD: &str = "YINZ_TEST_DELETED_SERVER_CWD";
    const NAME: &str = "session_start_cwd_tests::a_deleted_startup_directory_returns_an_error";
    if std::env::var_os(CHILD).is_some() {
        let directory = tempfile::tempdir().unwrap();
        std::env::set_current_dir(directory.path()).unwrap();
        directory.close().unwrap();
        let error = start_server(
            std::sync::Arc::new(yinz_runtime::RuntimePaths::from_process().unwrap()),
            None,
            Box::new(crate::capturing_os::CapturingOs::default()),
            PathBuf::from("unused.sock"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("read server startup directory"));
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}

/// Changing one setting must not change where panes open.
#[test]
fn new_panes_start_in_the_configured_folder_before_and_after_an_unrelated_edit() {
    let temp = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.options.default_shell = Some("/bin/sh".into());
    config.options.default_cwd = Some("/configured".into());
    let shutdown = Shutdown::default();
    let (to_server, _server_receiver) = channels::unbounded();
    let to_server = shutdown.sender(to_server);
    // The first worker fails to start, so the session stops before it needs any of them.
    session_shutdown_tests::SPAWN_FAILURE.with(|injection| {
        injection.replace(Some(session_shutdown_tests::SpawnFailure {
            name: "pty",
            to_server: to_server.clone(),
            completed: yinz_test_support::Watched::new(Vec::new()),
        }));
    });
    let ownership = yinz_ipc::session_ownership::SessionOwnership::acquire_for_startup(
        &temp.path().join("session"),
    )
    .unwrap()
    .unwrap();
    let mut starting = None;
    let result = init_session(
        Arc::new(RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(temp.path())).unwrap()),
        None,
        &mut starting,
        Box::new(crate::capturing_os::CapturingOs::default()),
        to_server,
        shutdown,
        Arc::new(ownership),
        envs::SessionState::new("start-folder".into()),
        Arc::new(background_jobs::SessionCheckpointWriter::default()),
        ClientAttributes::default(),
        config.options.clone(),
        Layout::default(),
        CliAssets {
            data_dir: Some(temp.path().join("data")),
            ..Default::default()
        },
        config.clone(),
        None,
        ClientId::new(1),
    );
    session_shutdown_tests::SPAWN_FAILURE.with(|injection| injection.take());
    assert!(format!("{:#}", result.unwrap_err()).contains("start pty thread"));

    let mut session = starting.unwrap();
    let folder = |session: &SessionMetaData| match &session.default_shell {
        Some(TerminalAction::RunCommand(shell)) => shell.cwd.clone(),
        other => panic!("not the configured shell: {other:?}"),
    };
    assert_eq!(folder(&session), Some("/configured".into()));
    session.senders = ThreadSenders {
        context: session.senders.context.clone(),
        ..Default::default()
    }
    .or_sink();
    config.options.visual_bell = Some(false);
    session.propagate_configuration_changes(vec![(ClientId::new(1), config)], false);
    assert_eq!(folder(&session), Some("/configured".into()));
}
