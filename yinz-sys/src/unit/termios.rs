use super::*;

#[test]
fn zeroed_settings_have_no_flags() {
    let termios = zeroed();
    assert_eq!((termios.c_iflag, termios.c_lflag), (0, 0));
    assert!(termios.c_cc.iter().all(|&character| character == 0));
}

// Miri has no C library to ask for speeds.
#[cfg(not(miri))]
#[test]
fn speeds_round_trip_and_a_rejected_one_changes_nothing() {
    let mut termios = zeroed();
    set_speeds(&mut termios, libc::B9600, libc::B9600);
    assert_eq!(speeds(&termios), (libc::B9600, libc::B9600));
    #[cfg(target_os = "linux")]
    {
        set_speeds(&mut termios, libc::speed_t::MAX, libc::speed_t::MAX);
        assert_eq!(speeds(&termios), (libc::B9600, libc::B9600));
    }
}
