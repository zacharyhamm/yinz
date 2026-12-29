//! Slow-link profiles for the remote-test compose project.
//!
//! A profile shapes the far machine's own network interface, in both
//! directions, for TCP and UDP. `docker/remote-pane-link-profile.sh` does the
//! shaping inside the container and undoes it when its stdin closes. A
//! [`LinkProfile`] owns that stdin, so the link returns to clean when the guard
//! drops, when the test panics and when the test process is killed.
//!
//! A [`UdpSwitch`] changes the address from which a UDP client reaches the far
//! machine, as moving to another network does.
//!
//! The fixture has one link. Hold the [`Lease`](crate::remote_fixture::Lease)
//! and run tests that use a profile one at a time.

use crate::Watched;
use anyhow::{bail, ensure, Context, Result};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, UdpSocket},
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

const COMPOSE_FILE: &str = "docker-compose.remote-panes.yml";
const COMPOSE_PROJECT: &str = "yinz-remote-panes";

/// `docker compose exec` alone can take seconds on a loaded machine.
const START_LIMIT: Duration = Duration::from_secs(30);
const REPLY_LIMIT: Duration = Duration::from_secs(20);

/// What the link does to every IPv4 packet, separately in each direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    /// No shaping at all, as every other remote test sees it.
    Clean,
    /// 150 ms round trip, 1% loss, 512 kbit/s.
    Rtt150,
    /// 500 ms round trip, 5% loss, 128 kbit/s.
    Rtt500,
    /// Synthetic 100 ± 30 ms each way, 2% loss, 5 Mbit/s.
    Zeus,
    /// Hotel Wi-Fi: 80 ± 20 ms each way, 0.5% loss, 10 Mbit/s.
    Hotel,
    /// Every packet is lost and nothing is told so. Unlike disabling the
    /// Toxiproxy entry, connections stay open.
    Cut,
}

impl Profile {
    /// The request line for the holder: one-way delay in milliseconds, loss in
    /// percent, rate in kbit/s, queue in packets and optional jitter in ms.
    ///
    /// The queue holds the packets in flight as well as those waiting for the
    /// rate limit, so it must stay well above the first or it adds loss.
    fn request(self) -> &'static str {
        match self {
            Profile::Clean => "clean",
            Profile::Rtt150 => "shape 75 1 512 100",
            Profile::Rtt500 => "shape 250 5 128 64",
            Profile::Zeus => "shape 100 2 5000 256 30",
            Profile::Hotel => "shape 80 0.5 10000 256 20",
            Profile::Cut => "shape 0 100 512 100",
        }
    }
}

#[derive(Debug, Default)]
struct Output {
    lines: Vec<String>,
    stderr: String,
    open_pipes: usize,
}

/// A command in a fixture container that runs until its stdin closes and
/// reports its progress as lines on stdout.
///
/// Dropping it closes stdin and leaves the Docker client to finish. Killing the
/// client instead would leave the command running in the container.
pub struct GuestProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    output: Watched<Output>,
    seen: usize,
}

impl GuestProcess {
    /// Start `argv` in the `remote` container as `user`.
    pub fn start(root: &Path, user: &str, argv: &[&str]) -> Result<Self> {
        let mut command = Command::new("docker");
        command
            .args(["compose", "-p", COMPOSE_PROJECT, "-f", COMPOSE_FILE])
            .args(["exec", "-T", "--user", user, "remote"])
            .args(argv)
            .current_dir(root);
        Self::spawn(command)
    }

    fn spawn(mut command: Command) -> Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // A Ctrl-C or a test runner's timeout signals the whole process
            // group. The client must outlive that to pass on the closed stdin.
            .process_group(0)
            .spawn()
            .with_context(|| format!("start {command:?}. Is docker installed?"))?;
        let output = Watched::new(Output {
            open_pipes: 2,
            ..Output::default()
        });
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().context("take the guest's stdout")?;
        let stderr = child.stderr.take().context("take the guest's stderr")?;
        let lines = output.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                lines.lock().lines.push(line);
            }
            lines.lock().open_pipes -= 1;
        });
        let errors = output.clone();
        std::thread::spawn(move || {
            let mut stderr = stderr;
            let mut buffer = [0; 4096];
            while let Ok(count @ 1..) = stderr.read(&mut buffer) {
                let text = String::from_utf8_lossy(&buffer[..count]);
                errors.lock().stderr.push_str(&text);
            }
            errors.lock().open_pipes -= 1;
        });
        Ok(Self {
            child,
            stdin,
            output,
            seen: 0,
        })
    }

    /// The next line of output. An error carries what the command said on stderr.
    fn next_line(&mut self, limit: Duration) -> Result<String> {
        let seen = self.seen;
        let found = self.output.wait_deadline(
            Instant::now() + limit,
            |output| match output.lines.get(seen) {
                Some(line) => Some(Ok(line.clone())),
                None if output.open_pipes == 0 => Some(Err(output.stderr.trim().to_owned())),
                None => None,
            },
            |output| output.stderr.trim().to_owned(),
        );
        match found {
            Ok(Ok(line)) => {
                self.seen += 1;
                Ok(line)
            },
            Ok(Err(stderr)) => bail!("the fixture command exited: {stderr}"),
            Err(stderr) => bail!("no answer from the fixture within {limit:?}: {stderr}"),
        }
    }

    /// Wait for the command to report that it is ready.
    pub fn wait_ready(&mut self) -> Result<()> {
        let line = self.next_line(START_LIMIT)?;
        ensure!(line == "ready", "expected 'ready', got {line:?}");
        Ok(())
    }

    fn request(&mut self, line: &str) -> Result<()> {
        let stdin = self.stdin.as_mut().context("the fixture command is over")?;
        writeln!(stdin, "{line}").with_context(|| format!("send {line:?} to the fixture"))
    }

    /// What the command says as it goes away, once both pipes are closed.
    fn last_words(&self) -> String {
        let read = |output: &Output| output.stderr.trim().to_owned();
        self.output
            .wait_deadline(
                Instant::now() + REPLY_LIMIT,
                |output| (output.open_pipes == 0).then(|| read(output)),
                read,
            )
            .unwrap_or_else(|partial| partial)
    }

    /// Close stdin and wait for the command to exit.
    pub fn finish(&mut self) -> Result<()> {
        self.finish_within(REPLY_LIMIT)
    }

    fn finish_within(&mut self, limit: Duration) -> Result<()> {
        drop(self.stdin.take());
        let deadline = Instant::now() + limit;
        while self
            .child
            .try_wait()
            .context("wait for the fixture command")?
            .is_none()
        {
            ensure!(
                Instant::now() < deadline,
                "the fixture command did not exit within {limit:?}"
            );
            std::thread::park_timeout(Duration::from_millis(10));
        }
        Ok(())
    }
}

/// Holds the fixture's link in a profile, and returns it to clean on drop.
///
/// Dropping panics if the container does not confirm that the shaping is gone,
/// or prints the reason when the test is already panicking.
pub struct LinkProfile {
    holder: GuestProcess,
    restored: bool,
    restore_limit: Duration,
}

impl LinkProfile {
    /// Take the link and put it in `profile`. Returns once it is in effect.
    ///
    /// `root` is the checkout whose compose file describes the fixture.
    pub fn apply(root: &Path, profile: Profile) -> Result<Self> {
        let holder = GuestProcess::start(root, "root", &["link-profile", "hold"])?;
        Self::hold(holder, profile, REPLY_LIMIT)
    }

    fn hold(mut holder: GuestProcess, profile: Profile, restore_limit: Duration) -> Result<Self> {
        // Nothing is shaped before this answer, so a failure leaves nothing to undo.
        holder.wait_ready().context(
            "take the fixture's link. Are the containers up? ('cargo x remote-test --build')",
        )?;
        let mut link = Self {
            holder,
            restored: false,
            restore_limit,
        };
        match link.set(profile) {
            Ok(()) => Ok(link),
            Err(error) => Err(match link.restore() {
                Ok(()) => error,
                Err(restore) => error.context(format!("{restore:#}")),
            }),
        }
    }

    /// Switch to another profile in place. Going from one shaped profile to
    /// another never passes through a clean link.
    pub fn set(&mut self, profile: Profile) -> Result<()> {
        let request = profile.request();
        self.holder.request(request)?;
        let line = self
            .holder
            .next_line(REPLY_LIMIT)
            .with_context(|| format!("apply {profile:?}"))?;
        if line == "restored" {
            self.restored = true;
            bail!("could not apply {profile:?}: {}", self.holder.last_words());
        }
        ensure!(
            line == format!("applied {request}"),
            "unexpected answer to {request:?}: {line:?}"
        );
        Ok(())
    }

    /// Give the link back. The first call decides; later ones do nothing.
    fn restore(&mut self) -> Result<()> {
        if std::mem::replace(&mut self.restored, true) {
            return Ok(());
        }
        drop(self.holder.stdin.take());
        let deadline = Instant::now() + self.restore_limit;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            // An answer to an earlier request that timed out may come first.
            let line = self
                .holder
                .next_line(left)
                .context("the fixture's link was not confirmed clean")?;
            if line == "restored" {
                break;
            }
        }
        self.holder
            .finish_within(deadline.saturating_duration_since(Instant::now()))
    }
}

impl Drop for LinkProfile {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            if std::thread::panicking() {
                eprintln!("{error:#}");
            } else {
                panic!("{error:#}");
            }
        }
    }
}

/// Run `body` with the link in `profile`, and return it to clean afterwards even
/// if `body` panics.
pub fn with_link_profile<T>(
    root: &Path,
    profile: Profile,
    body: impl FnOnce(&mut LinkProfile) -> T,
) -> Result<T> {
    let mut link = LinkProfile::apply(root, profile)?;
    Ok(body(&mut link))
}

/// The two ways from this machine to a QUIC relay on the far `port`: the services
/// `link-relay` and `link-relay-2` of the compose file.
pub fn relay_forwarders(port: u16) -> [SocketAddr; 2] {
    assert!(
        (60000..=60003).contains(&port),
        "the relay took port {port}, and the fixture publishes only 60000 to 60003. Something \
         else on the far machine holds those"
    );
    [port, port - 60000 + 2230].map(|port| SocketAddr::from(([127, 0, 0, 1], port)))
}

/// Datagrams that came back from the far machine through one forwarder.
#[derive(Default)]
struct Returned {
    /// Passed on to the client, because the forwarder was the current one.
    delivered: AtomicUsize,
    /// Dropped, because the client had moved away.
    discarded: AtomicUsize,
}

#[derive(Default)]
struct SwitchState {
    current: AtomicUsize,
    returned: [Returned; 2],
    stop: AtomicBool,
}

/// A UDP port on this machine that leads one client to the far machine through
/// one of two forwarders, each with its own address on the far network.
/// Changing the forwarder is a change of the client's address, and as after a
/// real one, nothing arrives at the old address any more.
pub struct UdpSwitch {
    address: SocketAddr,
    state: Arc<SwitchState>,
}

impl UdpSwitch {
    /// `forwarders` is called once, at the client's first datagram. The caller
    /// may therefore learn the far port only after the switch has its own. If it
    /// panics, the switch passes nothing on.
    pub fn start(
        forwarders: impl FnOnce() -> [SocketAddr; 2] + Send + 'static,
    ) -> std::io::Result<Self> {
        let front = Arc::new(Self::bind()?);
        let switch = Self {
            address: front.local_addr()?,
            state: Arc::default(),
        };
        let state = switch.state.clone();
        std::thread::spawn(move || Self::forward(&front, forwarders, &state));
        Ok(switch)
    }

    fn bind() -> std::io::Result<UdpSocket> {
        let socket = UdpSocket::bind("127.0.0.1:0")?;
        // So that the threads notice `stop`.
        socket.set_read_timeout(Some(Duration::from_millis(100)))?;
        Ok(socket)
    }

    fn forward(
        front: &Arc<UdpSocket>,
        forwarders: impl FnOnce() -> [SocketAddr; 2],
        state: &Arc<SwitchState>,
    ) {
        let mut datagram = [0; 65536];
        let (mut size, client) = loop {
            if state.stop.load(Ordering::Relaxed) {
                return;
            }
            // An error is a timeout, or an earlier datagram that was refused.
            if let Ok(first) = front.recv_from(&mut datagram) {
                break first;
            }
        };
        let backs = forwarders().map(|forwarder| {
            let back = Self::bind().expect("bind the switch's socket to a forwarder");
            back.connect(forwarder)
                .expect("connect the switch to a forwarder");
            Arc::new(back)
        });
        for (index, back) in backs.iter().enumerate() {
            let (front, back, state) = (front.clone(), back.clone(), state.clone());
            std::thread::spawn(move || Self::give_back(&front, &back, client, index, &state));
        }
        loop {
            let _ = backs[state.current.load(Ordering::SeqCst)].send(&datagram[..size]);
            size = loop {
                if state.stop.load(Ordering::Relaxed) {
                    return;
                }
                if let Ok((size, _)) = front.recv_from(&mut datagram) {
                    break size;
                }
            };
        }
    }

    fn give_back(
        front: &UdpSocket,
        back: &UdpSocket,
        client: SocketAddr,
        index: usize,
        state: &SwitchState,
    ) {
        let mut datagram = [0; 65536];
        while !state.stop.load(Ordering::Relaxed) {
            let Ok(size) = back.recv(&mut datagram) else {
                continue;
            };
            let returned = &state.returned[index];
            if state.current.load(Ordering::SeqCst) == index {
                returned.delivered.fetch_add(1, Ordering::SeqCst);
                let _ = front.send_to(&datagram[..size], client);
            } else {
                returned.discarded.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    /// Where the client sends to.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub fn move_to(&self, forwarder: usize) {
        self.state.current.store(forwarder, Ordering::SeqCst);
    }

    /// Datagrams that came back through `forwarder` while it was the current one.
    pub fn returned(&self, forwarder: usize) -> usize {
        self.state.returned[forwarder]
            .delivered
            .load(Ordering::SeqCst)
    }

    /// Datagrams that came back through `forwarder` while the other one was the
    /// current one. The client never sees them.
    pub fn discarded(&self, forwarder: usize) -> usize {
        self.state.returned[forwarder]
            .discarded
            .load(Ordering::SeqCst)
    }
}

impl Drop for UdpSwitch {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
#[path = "unit/remote_link.rs"]
mod tests;
