//! Exact, ignored tests of the built CLI and the actual SSH fixture. The
//! supervisor keeps the fixture lease and can still enforce its deadline if
//! the worker is inside a blocking window or IPC call.
use anyhow::{ensure, Context, Result};
use interprocess::os::unix::uds_local_socket::Stream;
use nix::{
    sys::signal::{kill, killpg, Signal},
    unistd::Pid,
};
use std::io::{Read, Write};
use std::{
    fs,
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};
use yinz_ipc::ipc::{
    ClientToServerMsg as Client, IpcReceiverWithContext, IpcSenderWithContext,
    ServerToClientMsg as Server,
};
use yinz_test_support::remote_fixture::{Identity, Lease, ALIAS};
use yinz_types::{
    render_negotiation as caps,
    session_destination::*,
    structured_render::{FrameBuilder, WireCell},
};

const CASE_ENV: &str = "YINZ_NATIVE_INVENTORY_CASE";
const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const OP: Duration = Duration::from_secs(15);

fn ssh(script: &str, budget: Duration) -> Result<String> {
    let mut command = Command::new(Path::new(ROOT).join("target/remote-test/bin/ssh"));
    command.args(["-o", "BatchMode=yes", "--", ALIAS, script]);
    let output =
        yinz_process::ssh::response_output(&mut command, budget, Some(&AtomicBool::new(false)))?;
    ensure!(
        output.status.success(),
        "fixture command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).context("read fixture response")
}

fn until<T>(phase: &str, mut poll: impl FnMut() -> Option<T>) -> Result<T> {
    let end = Instant::now() + OP;
    loop {
        if let Some(value) = poll() {
            return Ok(value);
        }
        ensure!(Instant::now() < end, "timed out during {phase}");
        std::thread::park_timeout(Duration::from_millis(5));
    }
}

struct Peer {
    send: IpcSenderWithContext<Server>,
    recv: IpcReceiverWithContext<Client>,
}

impl Peer {
    fn new(stream: UnixStream) -> Result<Self> {
        let send = IpcSenderWithContext::new(Stream::from(stream).into());
        let recv = send.get_receiver()?;
        send.set_send_timeout(Some(OP))?;
        recv.set_recv_timeout(Some(OP))?;
        Ok(Self { send, recv })
    }

    fn next(&mut self) -> Result<Client> {
        self.recv
            .recv_client_msg()
            .msg()
            .map(|(msg, _)| msg)
            .context("controlled source stopped answering")
    }

    fn opened(message: Client) -> Result<()> {
        let Client::AttachClient { cli_assets, .. } = message else {
            anyhow::bail!("expected AttachClient")
        };
        ensure!(
            !cli_assets.supports_session_requests,
            "graphical client advertised switching"
        );
        Ok(())
    }

    fn request(&mut self, token: &str, id: &str) -> Result<()> {
        self.send.send_server_msg(Server::SessionRequest(Request {
            token: token.into(),
            request: ClientRequest::Inventory(id.into()),
        }))
    }

    fn advertise(&mut self) -> Result<()> {
        self.send.send_server_msg(Server::Connected {
            native_render_revision: Some(caps::REVISION),
            warp_companions: false,
            warp_held_terminals: false,
            warp_agent_tracking: false,
            warp_terminal_state: 0,
            signal_quit: true,
            update_protocol: 0,
            server_version: String::new(),
            server_host: String::new(),
        })
    }

    fn select(&mut self) -> Result<()> {
        loop {
            if let Client::NativeRenderRequest(caps::Request::Offer(offer)) = self.next()? {
                return self.send.send_server_msg(Server::NativeRenderResult(
                    caps::Decision::Selected(offer.select(None).map_err(anyhow::Error::msg)?),
                ));
            }
        }
    }

    fn frame(&mut self, seq: u64, ch: char) -> Result<()> {
        let mut frame = FrameBuilder::new(18, 2, seq);
        frame.set_full_repaint(true);
        frame.push_row(
            0,
            0,
            &[WireCell {
                ch: ch as u32,
                ..WireCell::BLANK
            }],
        );
        self.send.send_server_msg(Server::RenderFrame {
            frame: frame.finish(),
        })
    }

    fn ack(&mut self, expected: u64) -> Result<()> {
        loop {
            if let Client::RenderFrameAck { seq } = self.next()? {
                ensure!(seq == expected, "unexpected ACK {seq}");
                return Ok(());
            }
        }
    }
}

fn config(dir: &Path, bin: &Path) -> Result<PathBuf> {
    let path = dir.join("config.kdl");
    fs::write(
        &path,
        format!(
            "show_startup_tips false\nterminal {{ system_fonts false; }}\nenv {{\n PATH {:?}\n}}\n",
            bin.display().to_string()
        ),
    )?;
    Ok(path)
}

fn graphical_window(dir: &Path, name: &str, stall: bool) -> Result<()> {
    use yinz_native_terminal::ForwardedWindow;
    let (socket, server) = UnixStream::pair()?;
    let mut peer = Peer::new(server)?;
    let mut window = ForwardedWindow::start(
        yinz_cli::args::CliArgs {
            config: Some(config(
                dir,
                &Path::new(ROOT).join("target/remote-test/bin"),
            )?),
            ..Default::default()
        },
        yinz_cli::args::TerminalArgs {
            rows: Some(2),
            cols: Some(18),
            ..Default::default()
        },
        Stream::from(socket).into(),
        Some(ALIAS.into()),
        "source".into(),
        &Default::default(),
    )?;
    Peer::opened(peer.next()?)?;
    if stall {
        fs::write(dir.join("phase"), "stalled-source")?;
        // Wait for a source response that the supervisor deliberately withholds.
        window.pump_until("withheld source message", OP, |_| false)?;
        anyhow::bail!("the stalled source unexpectedly advanced");
    }
    peer.advertise()?;
    let pump = |window: &mut ForwardedWindow, peer: &mut Peer, label: &str| -> Result<()> {
        peer.send
            .send_server_msg(Server::RenamedSession { name: label.into() })?;
        window.pump_until(label, OP, |window| window.session_name() == Some(label))
    };
    pump(&mut window, &mut peer, "offered")?;
    peer.select()?;
    peer.frame(1, 'A')?;
    window.pump_until("first frame", OP, |window| window.shows("A"))?;
    peer.ack(1)?;
    let end = Instant::now() + OP;
    for n in 0usize.. {
        let token = format!("poll-{n}");
        peer.request(&token, if n == 0 { "replaced" } else { "live" })?;
        pump(&mut window, &mut peer, &token)?;
        let inventory = loop {
            if let Client::SessionReply(reply) = peer.next()? {
                ensure!(reply.token == token, "reply crossed requests");
                let ClientReply::Inventory(inventory) = reply.result.map_err(anyhow::Error::msg)?
                else {
                    anyhow::bail!("missing inventory")
                };
                break inventory;
            }
        };
        ensure!(inventory.current_machine == Destination::Remote(ALIAS.into()));
        if n <= 1 {
            ensure!(
                inventory.entries.iter().any(|e| e.status == "loading…"),
                "missing progressive state"
            );
        }
        if n == 1 {
            window.key("k")?;
            ensure!(matches!(peer.next()?, Client::Key { .. }));
            peer.frame(2, 'B')?;
            window.pump_until("source repaint after key", OP, |window| window.shows("B"))?;
            peer.ack(2)?;
        }
        if n > 1
            && inventory.entries.iter().any(|e| {
                e.destination == Destination::Remote(ALIAS.into())
                    && e.name.as_deref() == Some(name)
                    && e.status == "Running"
            })
        {
            return Ok(());
        }
        ensure!(
            Instant::now() < end,
            "guest session missing from inventory: {inventory:?}"
        );
    }
    unreachable!()
}

fn accept(listener: &UnixListener) -> Result<UnixStream> {
    listener.set_nonblocking(true)?;
    until("local graphical connection", || match listener.accept() {
        Ok((socket, _)) => Some(Ok(socket)),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => None,
        Err(e) => Some(Err(e)),
    })?
    .context("accept controlled source")
}

fn signal_cli(dir: &Path, name: &str) -> Result<()> {
    let paths = yinz_runtime::RuntimePaths::from_process()?;
    fs::create_dir_all(paths.socket_dir())?;
    let source = UnixListener::bind(paths.socket_dir().join("source"))?;
    let shim = dir.join("bin");
    fs::create_dir_all(&shim)?;
    let shared = Path::new(ROOT).join("target/remote-test").join(name);
    let guest = format!("/usr/src/yinz/remote-test/{name}");
    let barrier = shared.join("arrived");
    // The guest writes its arrival through this fixture's bind mount. No
    // second network round trip is necessary between arrival and the signal.
    fs::write(&barrier, "")?;
    fs::set_permissions(&barrier, fs::Permissions::from_mode(0o666))?;
    let configured = Path::new(ROOT).join("target/remote-test/bin/ssh");
    let pidfile = dir.join("child.pid");
    yinz_test_support::write_warm_script(
        &shim.join("ssh"),
        &format!(
            r#"
for arg do
    shift
    case "$arg" in *remote-sessions*)
        arg="set -e; exec 9>{guest}/arrived; flock -x 9; echo arrived >&9; timeout 90 sh -c 'while [ ! -f {guest}/release ]; do sleep .1; done'; $arg";;
    esac
    set -- "$@" "$arg"
done
echo $$ > "$INVENTORY_PIDFILE"
exec "$INVENTORY_SSH" "$@"
"#
        ),
    );
    let mut cli = Command::new(Path::new(ROOT).join("target/debug/yinz"))
        .arg("--config")
        .arg(config(dir, &shim)?)
        .args(["terminal", "--", "source"])
        .env("INVENTORY_PIDFILE", &pidfile)
        .env("INVENTORY_SSH", configured)
        .spawn()?;
    let mut peer = loop {
        let mut peer = Peer::new(accept(&source)?)?;
        match peer.next()? {
            Client::ConnStatus => peer.advertise()?,
            msg => {
                Peer::opened(msg)?;
                break peer;
            },
        }
    };
    peer.advertise()?;
    peer.select()?;
    peer.frame(1, 'A')?;
    peer.ack(1)?;
    yinz_runtime::remote_hosts::remember(paths.cache_dir(), ALIAS)?;
    peer.request("signal", "held")?;
    let mut response = accept(&source)?;
    let mut held = Peer::new(response.try_clone()?)?;
    ensure!(
        matches!(held.next()?, Client::ConnStatus),
        "expected client-local scan"
    );
    // Deliver the start of one ordinary response at two phase boundaries. A
    // broken connection at either boundary fails the test. The remaining
    // payload stays with the peer until the CLI and its SSH child have exited.
    let (encoded, mut bytes) = UnixStream::pair()?;
    Peer::new(encoded)?.advertise()?;
    let mut header = [0; 4];
    bytes.read_exact(&mut header)?;
    response.write_all(&header[..2])?;
    until("guest discovery arrival", || {
        fs::read_to_string(&barrier)
            .ok()
            .filter(|s| s.trim() == "arrived")
    })?;
    response.write_all(&header[2..])?;
    let child: i32 = fs::read_to_string(&pidfile)?.trim().parse()?;
    kill(Pid::from_raw(cli.id() as i32), Signal::SIGTERM)?;
    let status = until("graphical CLI shutdown", || cli.try_wait().transpose())??;
    ensure!(status.code() == Some(143), "graphical CLI exit: {status}");
    let log = fs::read_to_string(paths.log_file())?;
    let cancel = format!("bootstrap ssh pid={child} cleanup cause=cancellation");
    let reap = format!("bootstrap ssh pid={child} reaped cause=cancellation");
    let (_, after) = log
        .split_once(&cancel)
        .context("CLI did not cancel its inventory SSH child")?;
    ensure!(after.contains(&reap), "missing wait for SSH pid {child}");
    let scan = log
        .rsplit_once("ConnStatus send finished")
        .context("missing local probe")?
        .1;
    ensure!(
        !scan.contains(" reply Unresponsive ") && !scan.contains(" reply Alive "),
        "local probe expired before the signal fence"
    );
    ensure!(
        kill(Pid::from_raw(child), None) == Err(nix::errno::Errno::ESRCH),
        "SSH pid survived graphical exit"
    );
    drop(held);
    Ok(())
}

fn worker(phase: &str, dir: &Path, name: &str) -> Result<()> {
    match phase {
        "window" | "stall" => graphical_window(dir, name, phase == "stall"),
        "signal" => signal_cli(dir, name),
        _ => anyhow::bail!("unknown fixture phase"),
    }
}

fn supervise(phase: &str, dir: &Path, name: &str, deadline: Instant) -> Result<()> {
    let test = std::thread::current();
    let mut child = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            test.name().context("missing test name")?,
            "--ignored",
            "--nocapture",
        ])
        .process_group(0)
        .env(CASE_ENV, phase)
        .env("YINZ_INVENTORY_DIR", dir)
        .env("YINZ_INVENTORY_SESSION", name)
        .env("YINZ_TEST_CACHE_DIR", dir.join("cache"))
        .env("YINZ_SOCKET_DIR", dir.join("sockets"))
        .env("TMPDIR", dir)
        .env_remove("YINZ_SESSION_NAME")
        .env_remove("YINZ_PANE_REF")
        .spawn()?;
    let pgid = Pid::from_raw(child.id() as i32);
    let mut stalled = None;
    let result = loop {
        if let Some(status) = child.try_wait()? {
            break if status.success() && phase != "stall" {
                Ok(())
            } else {
                Err(anyhow::anyhow!("{phase} worker exited {status}"))
            };
        }
        if phase == "stall"
            && stalled.is_none()
            && fs::read_to_string(dir.join("phase")).is_ok_and(|s| s == "stalled-source")
        {
            stalled = Some(Instant::now() + Duration::from_millis(300));
        }
        if stalled.is_some_and(|end| Instant::now() >= end) {
            eprintln!("expected watchdog expiration during stalled-source");
            break Ok(());
        }
        if Instant::now() >= deadline {
            break Err(anyhow::anyhow!("fixture budget expired during {phase}"));
        }
        std::thread::park_timeout(Duration::from_millis(10));
    };
    if result.is_err() || phase == "stall" {
        let _ = killpg(pgid, Signal::SIGKILL);
        child.wait().context("reap supervised worker")?;
    }
    ensure!(
        killpg(pgid, None) == Err(nix::errno::Errno::ESRCH),
        "{phase} left a process in the fixture group"
    );
    result
}

fn case(signal: bool) -> Result<()> {
    if let Ok(phase) = std::env::var(CASE_ENV) {
        return worker(
            &phase,
            &PathBuf::from(std::env::var("YINZ_INVENTORY_DIR")?),
            &std::env::var("YINZ_INVENTORY_SESSION")?,
        );
    }
    let deadline = Instant::now() + Duration::from_secs(300);
    let lease = Lease::acquire()?;
    let root = Path::new(ROOT);
    let identity = Identity::read(root, &lease)?;
    let dir = tempfile::Builder::new().prefix("yi-").tempdir_in("/tmp")?;
    let name = format!("inv-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let shared = root.join("target/remote-test").join(&name);
    fs::create_dir(&shared)?;
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o755))?;
    let result = (|| {
        if !signal {
            ssh(&format!("cd /tmp && yinz --layout-string 'layout {{ pane command=\"/bin/sleep\" {{ args \"300\"; }}; }}' attach --create-background {name}"), OP)?;
            supervise(
                "stall",
                dir.path(),
                &name,
                deadline - Duration::from_secs(45),
            )?;
            identity.attest(root, &lease)?;
        }
        supervise(
            if signal { "signal" } else { "window" },
            dir.path(),
            &name,
            deadline - Duration::from_secs(45),
        )
    })();
    fs::write(shared.join("release"), "")?;
    let cleanup = if signal {
        // Descendants of the gated command inherit fd 9. Wait for the guest
        // command too before removing its release marker and temporary files.
        ssh(&format!("f=/usr/src/yinz/remote-test/{name}/arrived; if test -e \"$f\"; then flock -w 8 \"$f\" true; fi"), OP)
    } else {
        ssh(&format!("yinz kill-session {name}"), OP)
    };
    let attested = identity.attest(root, &lease);
    fs::remove_dir_all(shared)?;
    result?;
    cleanup?;
    attested?;
    ensure!(
        Instant::now() < deadline,
        "fixture cleanup exceeded five minutes"
    );
    Ok(())
}

#[test]
#[ignore = "requires reviewed remote-test fixture"]
fn window_polls_inventory_over_ssh() -> Result<()> {
    case(false)
}

#[test]
#[ignore = "requires reviewed remote-test fixture and a graphical display"]
fn graphical_cli_reaps_inventory_ssh_on_signal() -> Result<()> {
    case(true)
}
