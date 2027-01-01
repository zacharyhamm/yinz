//! Exact, ignored tests of the built CLI and the actual SSH fixture. The
//! supervisor keeps the fixture lease and can still enforce its deadline if
//! the worker is inside a blocking window or IPC call.
use anyhow::{ensure, Context, Result};
use interprocess::os::unix::uds_local_socket::Stream;
use nix::{
    sys::signal::{kill, killpg, Signal},
    unistd::Pid,
};
use prost::Message;
use std::io::{Read, Write};
use std::{
    fs,
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};
use yinz_ipc::client_server_contract::client_server_contract as wire;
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
            cli_assets.supports_session_requests,
            "graphical client did not advertise session requests"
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
        self.send
            .send_server_msg(Self::advertisement(String::new()))
    }

    fn advertisement(server_host: String) -> Server {
        Server::Connected {
            native_render_revision: Some(caps::REVISION),
            warp_companions: false,
            warp_pane_metadata: false,
            warp_held_terminals: false,
            warp_agent_tracking: false,
            warp_terminal_state: 0,
            signal_quit: true,
            window_visibility: false,
            update_protocol: 0,
            server_version: String::new(),
            server_host,
        }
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
    // Pace a length-prefixed Connected frame one byte per poll to refresh the
    // production 500 ms read timeout. Leave enough bytes for both 15 s waits
    // at the 5 ms polling interval, withholding the final byte throughout.
    let connected = wire::ServerToClientMsg::from(Peer::advertisement("x".repeat(8192)));
    let mut frame = u32::try_from(connected.encoded_len())?
        .to_le_bytes()
        .to_vec();
    connected.encode(&mut frame)?;
    let mut remaining = &frame[..frame.len() - 1];
    peer.request("signal", "held")?;
    let mut response = accept(&source)?;
    let mut held = Peer::new(response.try_clone()?)?;
    ensure!(
        matches!(held.next()?, Client::ConnStatus),
        "expected client-local scan"
    );
    let mut progress = || -> std::io::Result<()> {
        let mut byte = [0];
        remaining.read_exact(&mut byte)?;
        response.write_all(&byte)
    };
    until("guest discovery arrival", || {
        if let Err(error) = progress() {
            return Some(Err(error));
        }
        fs::read_to_string(&barrier)
            .ok()
            .filter(|s| s.trim() == "arrived")
            .map(Ok)
    })??;
    let child: i32 = fs::read_to_string(&pidfile)?.trim().parse()?;
    progress().context("local probe closed before CLI signal")?;
    kill(Pid::from_raw(cli.id() as i32), Signal::SIGTERM)?;
    let mut probe_closed = false;
    let status = until("graphical CLI shutdown", || {
        if let Some(status) = cli.try_wait().transpose() {
            return Some(status);
        }
        if !probe_closed && let Err(error) = progress() {
            match error.kind() {
                // Descriptor teardown may precede the waitable exit. The
                // trace below distinguishes that from a completed probe.
                std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset => {
                    if kill(Pid::from_raw(child), None) != Err(nix::errno::Errno::ESRCH) {
                        return Some(Err(std::io::Error::other(
                            "local probe closed before SSH reap",
                        )));
                    }
                    probe_closed = true
                },
                _ => return Some(Err(error)),
            }
        }
        None
    })??;
    ensure!(status.code() == Some(143), "graphical CLI exit: {status}");
    let log = fs::read_to_string(paths.log_file())?;
    let cancel = format!("bootstrap ssh pid={child} cleanup cause=cancellation");
    let reap = format!("bootstrap ssh pid={child} reaped cause=cancellation");
    let (_, after) = log
        .split_once(&cancel)
        .context("CLI did not cancel its inventory SSH child")?;
    ensure!(after.contains(&reap), "missing wait for SSH pid {child}");
    let source = yinz_types::internal_ids::SessionName::new("source");
    let trace = format!("attach trace: probe {source:?}");
    let scan = log
        .rsplit_once(&format!("{trace} ConnStatus send finished"))
        .context("missing local probe")?
        .1;
    ensure!(
        !scan.contains(&format!("{trace} reply ")),
        "local probe expired before the signal fence: {scan}"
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
    let child = Command::new(std::env::current_exe()?)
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
    supervise_worker(child, phase, dir, deadline)
}

fn supervise_worker(mut child: Child, phase: &str, dir: &Path, deadline: Instant) -> Result<()> {
    use nix::errno::Errno;
    let pgid = Pid::from_raw(child.id() as i32);
    let mut stalled = None;
    let result = loop {
        let status = match child.try_wait() {
            Ok(status) => status,
            Err(error) => break Err(error).context("poll supervised worker"),
        };
        if let Some(status) = status {
            if !status.success() || phase == "stall" {
                break Err(anyhow::anyhow!("{phase} worker exited {status}"));
            }
            if killpg(pgid, None) == Err(Errno::ESRCH) {
                return Ok(());
            }
            break Err(anyhow::anyhow!(
                "{phase} left a process in the fixture group"
            ));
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
    // Every path here either failed or deliberately stalled. Even a successful
    // leader exit can leave another member of its isolated group behind.
    match killpg(pgid, Signal::SIGKILL) {
        Ok(()) | Err(Errno::ESRCH) => {},
        Err(error) => return Err(error).context("kill supervised fixture group"),
    }
    until(
        "reap supervised worker and release its group",
        || match child.try_wait() {
            Ok(Some(_)) if killpg(pgid, None) == Err(Errno::ESRCH) => Some(Ok(())),
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        },
    )??;
    result
}

#[test]
fn successful_worker_with_surviving_group_is_cleaned_up_and_fails() -> Result<()> {
    use std::{os::unix::process::ExitStatusExt, process::Stdio};
    let dir = tempfile::tempdir()?;
    let mut leader = Command::new("/bin/cat")
        .stdin(Stdio::piped())
        .process_group(0)
        .spawn()?;
    let pgid = leader.id() as i32;
    // Parent both members here so we can observe the cleanup signal and reap
    // the survivor independently of the host's orphan-reaping policy.
    let mut survivor = Command::new("/bin/sleep")
        .arg("20")
        .process_group(pgid)
        .spawn()?;
    drop(leader.stdin.take());
    std::thread::scope(|scope| -> Result<()> {
        let reaped = scope.spawn(move || survivor.wait());
        let error =
            supervise_worker(leader, "window", dir.path(), Instant::now() + OP).unwrap_err();
        ensure!(error.to_string().contains("left a process"), "{error:#}");
        ensure!(reaped.join().unwrap()?.signal() == Some(Signal::SIGKILL as i32));
        ensure!(killpg(Pid::from_raw(pgid), None) == Err(nix::errno::Errno::ESRCH));
        Ok(())
    })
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
    // This fixture uses the Debian guest's XDG cache. Check the specific directory
    // on both sides of deletion, including recovery-only state with no saved layout.
    let guest_state = format!(
        r#""${{XDG_CACHE_HOME:-$HOME/.cache}}/yinz/{}/session_info/{name}""#,
        *yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR
    );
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
    let cleanup = if signal {
        fs::write(shared.join("release"), "")?;
        // Descendants of the gated command inherit fd 9. Wait for the guest
        // command too before removing its release marker and temporary files.
        ssh(&format!("f=/usr/src/yinz/remote-test/{name}/arrived; if test -e \"$f\"; then flock -w 8 \"$f\" true; fi"), OP)
    } else {
        ssh(
            &format!(
                r#"state={guest_state}
status=0
yinz kill-session {name} || status=1
test -d "$state" || status=1
yinz delete-session --force {name} || status=1
test ! -e "$state" || status=1
exit "$status""#
            ),
            OP,
        )
    };
    let attested = identity.attest(root, &lease);
    fs::remove_dir_all(shared)?;
    if let Err(error) = cleanup {
        result.with_context(|| format!("fixture cleanup also failed: {error:#}"))?;
        return Err(error).context("inventory SSH fixture cleanup failed");
    }
    result?;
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
