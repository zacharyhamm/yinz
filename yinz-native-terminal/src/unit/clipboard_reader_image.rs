use super::*;
#[cfg(target_os = "macos")]
use std::fs;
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

#[cfg(target_os = "linux")]
#[test]
fn native_capture_linux_binds_each_read_to_the_opened_display() {
    let x = Source::from_displays(Some(":2".into()), None, None, None);
    let w = Source::from_displays(
        None,
        Some("wayland-3".into()),
        Some("/run/test".into()),
        None,
    );
    let ambiguous = Source::from_displays(Some(":2".into()), Some("wayland-3".into()), None, None);
    let root = tempfile::tempdir().unwrap();
    let stub = root.path().join("reader");
    yinz_test_support::write_warm_script(
        &stub,
        r#"
# Both providers can answer now. Reply according to the reader's bound display.
if [ -n "$WAYLAND_DISPLAY" ]; then backend=w; elif [ -n "$DISPLAY" ]; then backend=x; else exit 2; fi
printf '\000\000\000\014{"text":"%s"}' "$backend" >&0
"#,
    );
    assert!(ambiguous.reader(&stub, "regular").is_none());
    for (source, key, value, absent) in [
        (x, "DISPLAY", ":2", "WAYLAND_DISPLAY"),
        (w, "WAYLAND_DISPLAY", "/run/test/wayland-3", "DISPLAY"),
    ] {
        let reader = source.reader(&stub, "regular").unwrap();
        let env: std::collections::HashMap<_, _> = reader.get_envs().collect();
        assert_eq!(
            env[std::ffi::OsStr::new(key)],
            Some(std::ffi::OsStr::new(value))
        );
        assert_eq!(env[std::ffi::OsStr::new(absent)], None);
        let result = reader_reply::<ClipboardText>(reader, Instant::now() + TIMEOUT, None).unwrap();
        assert!(
            matches!(result,ClipboardText::Text(text) if text == if key == "DISPLAY" { "x" } else { "w" })
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn native_capture_stalled_offer_preserves_other_selection() {
    let root = tempfile::tempdir().unwrap();
    let stub = root.path().join("reader");
    yinz_test_support::write_warm_script(
        &stub,
        r#"
if [ "$2" = "$STALL" ]; then exec sleep 15; fi
printf '\000\000\000\015%s' '{"text":"ok"}' >&0
"#,
    );
    for stall in ["regular", "primary"] {
        let mut state = ClipboardState::unavailable();
        read_offers(
            |primary| {
                let mut cmd = command(&stub, if primary { "primary" } else { "regular" });
                cmd.env("STALL", stall);
                Some(cmd)
            },
            None,
            Instant::now() + Duration::from_secs(2),
            &mut |value| value.apply(&mut state),
        );
        let (stalled, available) = if stall == "regular" {
            (state.regular, state.primary)
        } else {
            (state.primary, state.regular)
        };
        assert!(matches!(stalled, ClipboardText::Indeterminate));
        assert!(matches!(available,ClipboardText::Text(text) if text=="ok"));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn native_capture_reader_refuses_wrong_image_and_unlinked_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    fs::write(&path, b"wrong image").unwrap();
    let file = fs::File::open(&path).unwrap();
    assert!(!matches_running_image(&file).unwrap());
    fs::remove_file(&path).unwrap();
    fs::write(&path, b"replacement entry").unwrap();
    let link = dir.path().join("reader");
    assert!(!link_reader_image(&file, &link).unwrap());
    assert!(!link.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn native_capture_wayland_requests_the_original_seat_for_both_offers() {
    let root = tempfile::tempdir().unwrap();
    let stub = root.path().join("reader");
    yinz_test_support::write_warm_script(
        &stub,
        r#"
seat='{"global":7,"name":"A"}'
case "$2" in
    wayland-seat)
        if [ -f "$0.changed" ]; then seat='{"global":8,"name":"B"}'; fi
        printf '\000\000\000\027%s' "$seat" >&0 ;;
    regular|primary)
        head -c 4 >/dev/null
        requested=$(head -c 23)
        printf '%s' "$requested" >"$0.$2"
        if [ "$2" = regular ]; then
            touch "$0.changed"
        else
            seat='{"global":8,"name":"B"}'
        fi
        if [ "$requested" = "$seat" ]; then
            printf '\000\000\000\014%s' '{"text":"x"}' >&0
        else
            printf '\000\000\000\017%s' '"indeterminate"' >&0
        fi ;;
esac
"#,
    );
    let mut state = ClipboardState::unavailable();
    snapshot_with_reader(
        &Source::Wayland(root.path().join("display")),
        &stub,
        Instant::now() + TIMEOUT,
        &mut |value| value.apply(&mut state),
    );
    assert!(matches!(state.regular, ClipboardText::Text(text) if text == "x"));
    assert!(matches!(state.primary, ClipboardText::Indeterminate));
    for mode in ["regular", "primary"] {
        let request = std::fs::read_to_string(stub.with_extension(mode)).unwrap();
        assert_eq!(request, r#"{"global":7,"name":"A"}"#);
    }
}
