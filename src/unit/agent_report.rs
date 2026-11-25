use super::journal_data_dir;
use std::path::Path;

#[test]
fn hooks_find_the_journal_in_their_server_s_data_directory() {
    let default = yinz_runtime::RuntimePaths::from_process()
        .unwrap()
        .data_dir()
        .to_path_buf();
    let session = || Some("/srv/session-data".into());
    // An explicit `--data-dir` wins over the pane's server.
    assert_eq!(
        journal_data_dir(
            &yinz_runtime::RuntimePaths::from_process().unwrap(),
            Some(Path::new("/explicit")),
            session()
        ),
        Path::new("/explicit")
    );
    assert_eq!(
        journal_data_dir(
            &yinz_runtime::RuntimePaths::from_process().unwrap(),
            None,
            session()
        ),
        Path::new("/srv/session-data")
    );
    // An unconfigured server exports an empty value, and only absolute paths are trusted:
    // a hook runs in its pane's working directory, not the server's.
    for unusable in [None, Some("".into()), Some("relative/data".into())] {
        assert_eq!(
            journal_data_dir(
                &yinz_runtime::RuntimePaths::from_process().unwrap(),
                None,
                unusable
            ),
            default
        );
    }
}
