use super::*;
use std::fs;

#[test]
fn native_resume_clipboard_reader_uses_source_after_publication() {
    let directory = tempfile::tempdir().unwrap();
    let install = directory.path().join("yinz");
    let staged = directory.path().join("staged");
    let saved = directory.path().join("displaced");
    let reply = r#"{"memory":false,"regular":{"text":"from source"},"primary":"unsupported"}"#;
    let reader = format!(
        r#"[ "$1" = "--native-clipboard-owner" ] && [ "$2" = read ] || exit 1
printf '\000\000\000\{:03o}%s' '{}' >&0"#,
        reply.len(),
        reply
    );
    yinz_test_support::write_warm_script(&install, &reader);
    let mut source = fs::File::open(&install).unwrap();
    let report = r#"{"build_version":"1","client_server":1,"ssh_bootstrap":1,"update":1,"migration":1,"native_resume_record":1}"#;
    yinz_test_support::write_warm_script(
        &staged,
        &format!(
            r#"[ "$1" = --update-capabilities ] || exit 1
printf '%s\n' '{report}'"#
        ),
    );

    fs::rename(&install, &saved).unwrap();
    fs::rename(&staged, &install).unwrap();
    yinz_client::update::require_native_successor(&install, None, Duration::from_secs(15)).unwrap();
    assert!(capture(&install).is_err());
    // Exercise both the retained backup and repeated capture after its name disappears.
    for unlinked in [false, true, true] {
        if unlinked && saved.exists() {
            fs::remove_file(&saved).unwrap();
        }
        let state = capture_from_image(&mut source, directory.path()).unwrap();
        assert!(matches!(state.regular, ClipboardText::Text(text) if text == "from source"));
        assert!(matches!(state.primary, ClipboardText::Unsupported));
        assert!(fs::read_dir(directory.path()).unwrap().all(|item| !item
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".yinz-clipboard-reader-")));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn native_resume_clipboard_reader_opens_displaced_running_macos_image() {
    use std::{
        ffi::CString,
        os::unix::{ffi::OsStrExt, fs::MetadataExt},
    };
    const CHILD: &str = "YINZ_TEST_CLIPBOARD_READER_EXCHANGE";
    if let Some(directory) = std::env::var_os(CHILD) {
        let directory = std::path::PathBuf::from(directory);
        let installed = directory.join("reader-test");
        assert_eq!(
            installed.canonicalize().unwrap(),
            std::env::current_exe().unwrap().canonicalize().unwrap()
        );
        let before = open_reader_image().unwrap().metadata().unwrap();
        let installed = CString::new(installed.as_os_str().as_bytes()).unwrap();
        let staged = CString::new(directory.join("successor").as_os_str().as_bytes()).unwrap();
        // SAFETY: both nul-terminated paths are private fixture entries on the same volume.
        let exchanged =
            unsafe { libc::renamex_np(installed.as_ptr(), staged.as_ptr(), libc::RENAME_SWAP) };
        assert_eq!(exchanged, 0, "{}", std::io::Error::last_os_error());
        let source = open_reader_image().unwrap();
        let after = source.metadata().unwrap();
        assert_eq!((before.dev(), before.ino()), (after.dev(), after.ino()));
        let reader = directory.join("reader-link");
        assert!(link_reader_image(&source, &reader).unwrap());
        assert_eq!(fs::metadata(reader).unwrap().ino(), before.ino());
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let installed = directory.path().join("reader-test");
    fs::copy(std::env::current_exe().unwrap(), &installed).unwrap();
    yinz_test_support::write_warm_script(&directory.path().join("successor"), "exit 1");
    let result = Command::new(installed)
        .arg("native_resume_clipboard_reader_opens_displaced_running_macos_image")
        .env(CHILD, directory.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
}
