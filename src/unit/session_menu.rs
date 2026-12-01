use super::*;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;

#[test]
fn discovery_is_progressive_bounded_and_joins_cancelled_workers() {
    let (started, starts) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let released = std::sync::Mutex::new(released);
    let finished = Arc::new(AtomicUsize::new(0));
    let done = finished.clone();
    let mut discovery = Discovery::start_with(
        (0..8).map(|n| n.to_string()).collect(),
        move |host, cancelled| {
            started.send(host.to_owned()).unwrap();
            if host == "0" {
                released
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(30))
                    .unwrap();
                done.fetch_add(1, Ordering::SeqCst);
                return Ok(Vec::new());
            }
            while !cancelled.load(Ordering::Acquire) {
                std::thread::park_timeout(Duration::from_millis(10));
            }
            done.fetch_add(1, Ordering::SeqCst);
            anyhow::bail!("cancelled")
        },
    );
    let mut first = (0..4)
        .map(|_| starts.recv_timeout(Duration::from_secs(30)).unwrap())
        .collect::<Vec<_>>();
    first.sort();
    assert_eq!(first, ["0", "1", "2", "3"]);
    assert!(starts.try_recv().is_err());
    assert!(discovery
        .rows(&[])
        .iter()
        .all(|row| row.status.as_deref() == Some("loading…")));
    release.send(()).unwrap();
    assert_eq!(starts.recv_timeout(Duration::from_secs(30)).unwrap(), "4");
    assert!(discovery.update());
    assert_eq!(
        discovery.rows(&[])[0].status.as_deref(),
        Some("no live sessions")
    );
    drop(discovery);
    assert_eq!(finished.load(Ordering::SeqCst), 5);
    assert!(starts.try_recv().is_err());
}

#[test]
fn standalone_picker_uses_remembered_host_and_configured_env() {
    use std::fs::{self, File};
    use std::io::{Read, Write};
    use yinz_test_support::{default_timeout, Watched};
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    yinz_runtime::remote_hosts::remember(&cache, "menu-host").unwrap();
    let gate = dir.path().join("release");
    let body = serde_json::json!({
        "yinz_version":"test", "contract_version":yinz_runtime::consts::CLIENT_SERVER_CONTRACT_VERSION,
        "bootstrap_version":yinz_runtime::consts::REMOTE_BOOTSTRAP_VERSION,
        "sessions":[["unavailable",Duration::ZERO,"Denied"],["selectable",Duration::ZERO,"Running"]]
    });
    fs::write(dir.path().join("reply"), body.to_string()).unwrap();
    yinz_test_support::write_warm_script(
        &dir.path().join("ssh"),
        r#"
[ "$MENU_FIXTURE" = configured ] || exit 32
while [ ! -f "$MENU_ROOT/release" ]; do /bin/sleep 0.02; done
exec /bin/cat "$MENU_ROOT/reply"
"#,
    );
    let config = dir.path().join("config.kdl");
    fs::write(
        &config,
        format!(
            "env {{\n PATH {:?}\n MENU_FIXTURE \"configured\"\n MENU_ROOT {:?}\n}}\n",
            dir.path(),
            dir.path()
        ),
    )
    .unwrap();
    let size = nix::pty::Winsize {
        ws_row: 24,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let pty = nix::pty::openpty(Some(&size), None).unwrap();
    let slave = File::from(pty.slave);
    let mut master = File::from(pty.master);
    let mut reader = master.try_clone().unwrap();
    let screen = Watched::new(Vec::new());
    let capture = screen.clone();
    let mut client = std::process::Command::new(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/debug/yinz"),
    )
    .arg("--config")
    .arg(&config)
    .arg("attach")
    .env("YINZ_TEST_CACHE_DIR", &cache)
    .env("YINZ_SOCKET_DIR", dir.path().join("sockets"))
    .env_remove("YINZ_SESSION_NAME")
    .env_remove("MENU_FIXTURE")
    .stdin(slave.try_clone().unwrap())
    .stdout(slave.try_clone().unwrap())
    .stderr(slave)
    .spawn()
    .unwrap();
    let reader = std::thread::spawn(move || {
        let mut buf = [0; 4096];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            capture.lock().extend_from_slice(&buf[..n]);
        }
    });
    let wait = |needle: &str| {
        screen.wait_until(needle, default_timeout(), |bytes| {
            String::from_utf8_lossy(bytes)
                .contains(needle)
                .then_some(())
        })
    };
    // Dropping the PTY alone would leave a still-discovering child on a failing assertion.
    struct Client<'a>(&'a mut std::process::Child);
    impl Drop for Client<'_> {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let client = Client(&mut client);
    wait("loading…");
    fs::write(gate, "").unwrap();
    wait("menu-host / selectable");
    wait("menu-host / unavailable");
    master.write_all(b"unavailable\r").unwrap();
    // A later redraw on the same PTY proves Enter kept the picker active.
    master.write_all(b"x").unwrap();
    wait("unavailablex");
    master.write_all(&[3]).unwrap();
    assert_eq!(client.0.wait().unwrap().code(), Some(130));
    reader.join().unwrap();
}
