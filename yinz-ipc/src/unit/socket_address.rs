use super::*;
use std::io::ErrorKind;
use std::path::Path;
use yinz_runtime::consts::YINZ_SOCK_MAX_LENGTH;

#[test]
fn connect_retries_distinguish_bsd_refusals_from_linux_backpressure() {
    use std::time::Duration;
    let retry = |kind: ErrorKind, refused_on_full, remaining| {
        backlog_retry_delay(
            Path::new("session"),
            kind.into(),
            refused_on_full,
            remaining,
        )
        .map_err(|error| error.kind())
    };
    let remaining = IPC_CONNECT_RETRY_INTERVAL / 2;
    for refused_on_full in [false, true] {
        assert_eq!(
            retry(ErrorKind::WouldBlock, refused_on_full, remaining),
            Ok(remaining)
        );
        assert_eq!(
            retry(ErrorKind::WouldBlock, refused_on_full, Duration::ZERO),
            Err(ErrorKind::TimedOut)
        );
        assert_eq!(
            retry(
                ErrorKind::ConnectionRefused,
                refused_on_full,
                Duration::ZERO
            ),
            Err(ErrorKind::ConnectionRefused)
        );
        assert_eq!(
            retry(ErrorKind::NotFound, refused_on_full, remaining),
            Err(ErrorKind::NotFound)
        );
    }
    assert_eq!(
        retry(ErrorKind::ConnectionRefused, true, IPC_CONNECT_TIMEOUT),
        Ok(IPC_CONNECT_RETRY_INTERVAL)
    );
    assert_eq!(
        retry(ErrorKind::ConnectionRefused, false, IPC_CONNECT_TIMEOUT),
        Err(ErrorKind::ConnectionRefused)
    );
}

#[test]
fn socket_addresses_reject_nul_and_reserve_the_terminator() {
    let fits = "x".repeat(YINZ_SOCK_MAX_LENGTH - 3) + "é";
    let (addr, _) = unix_socket_address(Path::new(&fits)).unwrap();
    assert_eq!(addr.sun_path.len(), YINZ_SOCK_MAX_LENGTH);
    assert_eq!(addr.sun_path.last(), Some(&0));
    for path in ["session\0other", "\0abstract", &(fits + "x")] {
        let Err(err) = unix_socket_address(Path::new(path)) else {
            panic!("accepted {path:?}");
        };
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
    }
}
