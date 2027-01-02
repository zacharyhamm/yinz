use super::*;

#[test]
fn session_identity_is_shared_without_changing_the_process_environment() {
    let inherited = std::env::var_os(SESSION_NAME_ENV_KEY);
    let state = SessionState::new("old".into());
    let reader = state.clone();
    let other_server = SessionState::new("other".into());
    std::thread::spawn(move || state.set("new".into()))
        .join()
        .unwrap();
    assert_eq!(reader.current().as_str(), "new");
    assert_eq!(other_server.current().as_str(), "other");
    assert_eq!(std::env::var_os(SESSION_NAME_ENV_KEY), inherited);
}

#[test]
fn a_rename_keeps_the_incarnation_and_only_adopting_replaces_it() {
    let state = SessionState::new("work".into());
    let reader = state.clone();
    let first = state.incarnation();
    assert!(!first.id.is_empty());
    assert_eq!(first.legacy_session, None);
    assert_ne!(first.id, SessionState::new("work".into()).incarnation().id);
    assert_ne!(
        SessionState::default().incarnation().id,
        SessionState::default().incarnation().id
    );

    state.set("renamed".into());
    assert_eq!(reader.incarnation(), first);

    let carried = SessionIncarnation {
        id: "carried".into(),
        legacy_session: Some("older".into()),
    };
    state.adopt_incarnation(carried.clone());
    state.set("again".into());
    assert_eq!(reader.incarnation(), carried);
}

#[test]
fn git_commands_drop_only_the_variables_that_select_a_repository() {
    let command = git_command(Path::new("/project"));
    assert_eq!(command.get_program(), "git");
    assert_eq!(command.get_args().collect::<Vec<_>>(), ["-C", "/project"]);
    let changed: BTreeMap<_, _> = command.get_envs().collect();
    let removed = [
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
        "GIT_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_WORK_TREE",
    ];
    assert_eq!(
        changed,
        removed
            .map(|key| (key.as_ref(), None))
            .into_iter()
            .collect()
    );
}
