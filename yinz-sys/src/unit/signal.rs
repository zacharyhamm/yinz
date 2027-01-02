use super::*;

#[test]
fn dispositions_round_trip() {
    // SIGWINCH is ignored by default, so a stray one cannot end the test process.
    assert!(!is_ignored(libc::SIGWINCH).unwrap());
    ignore(libc::SIGWINCH).unwrap();
    assert!(is_ignored(libc::SIGWINCH).unwrap());
    reset(libc::SIGWINCH).unwrap();
    assert!(!is_ignored(libc::SIGWINCH).unwrap());
}

#[test]
fn invalid_signals_are_errors() {
    for signal in [-1, 0, 4096, libc::SIGKILL] {
        assert_eq!(
            ignore(signal).unwrap_err().raw_os_error(),
            Some(libc::EINVAL)
        );
    }
}
