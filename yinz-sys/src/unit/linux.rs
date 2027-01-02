use super::*;

#[test]
fn statx_reports_what_was_asked_and_the_error_of_a_missing_name() {
    let file = tempfile::tempfile().unwrap();
    let request = libc::STATX_TYPE | libc::STATX_INO;
    let status = statx(&file, c"", libc::AT_EMPTY_PATH, request).unwrap();
    let expected = rustix::fs::fstat(&file).unwrap();
    assert_eq!(status.stx_mask & request, request);
    assert_eq!(status.stx_ino, expected.st_ino);
    let missing = statx(rustix::fs::CWD, c"/no such file", 0, request).err();
    assert_eq!(
        missing.and_then(|error| error.raw_os_error()),
        Some(libc::ENOENT)
    );
}
