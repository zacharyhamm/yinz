//! The fixture's slow-link profiles, measured rather than trusted.
//!
//! Host traffic reaches the far machine through `toxiproxy` (TCP) and
//! `link-relay` (UDP), and `docker/remote-pane-link-probe.py` answers there.
//! The expected numbers are written out here instead of being read from
//! `Profile`, so a wrong profile fails.
use super::*;
use std::io::BufRead;
use std::net::UdpSocket;
use std::os::unix::process::CommandExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use yinz_test_support::remote_link::{with_link_profile, GuestProcess, LinkProfile, Profile};
use yinz_test_support::Watched;

/// The far end of the measurements, over UDP and over TCP.
const PROBE: &str = "127.0.0.1:2225";
/// Ethernet, IPv4 and UDP headers, which the configured rate includes.
const UDP_OVERHEAD: usize = 14 + 20 + 8;
/// How long to repeat a UDP request that may have been lost.
const ANSWER: Duration = Duration::from_secs(30);
/// Longer than any gap that loss leaves in a numbered stream.
const STREAM_OVER: Duration = Duration::from_secs(2);

struct Expected {
    rtt_ms: (f64, f64),
    /// Small datagrams, sent below the rate so that only random loss drops them.
    datagrams: u32,
    datagrams_per_second: u32,
    loss_percent: (f64, f64),
    /// Twice the configured rate, so that the shaper is always busy.
    offered_kbit: u32,
    offered_for: Duration,
    udp_kbit: (f64, f64),
    tcp_bytes: usize,
    tcp_kbit: (f64, f64),
}

const CLEAN: Expected = Expected {
    rtt_ms: (0.0, 50.0),
    datagrams: 4000,
    datagrams_per_second: 400,
    loss_percent: (0.0, 0.5),
    offered_kbit: 10_000,
    offered_for: Duration::from_secs(2),
    udp_kbit: (5_000.0, f64::INFINITY),
    tcp_bytes: 4 << 20,
    tcp_kbit: (5_000.0, f64::INFINITY),
};

/// 150 ms, 1%, 512 kbit/s.
const RTT150: Expected = Expected {
    rtt_ms: (148.0, 200.0),
    datagrams: 4000,
    datagrams_per_second: 400,
    loss_percent: (0.3, 2.0),
    offered_kbit: 1024,
    offered_for: Duration::from_secs(4),
    udp_kbit: (435.2, 588.8),
    tcp_bytes: 256 << 10,
    tcp_kbit: (0.0, 537.6),
};

/// 500 ms, 5%, 128 kbit/s.
const RTT500: Expected = Expected {
    rtt_ms: (498.0, 550.0),
    datagrams: 1000,
    datagrams_per_second: 100,
    loss_percent: (2.0, 9.0),
    offered_kbit: 256,
    offered_for: Duration::from_secs(8),
    udp_kbit: (108.8, 147.2),
    tcp_bytes: 64 << 10,
    tcp_kbit: (0.0, 134.4),
};

fn assert_within(what: &str, value: f64, (low, high): (f64, f64)) {
    println!("{what}: {value:.2} (expected {low} to {high})");
    assert!(
        (low..=high).contains(&value),
        "{what} was {value:.2}, expected {low} to {high}"
    );
}

// ---------------------------------------------------------------------------
// The probe
// ---------------------------------------------------------------------------

struct Probe(GuestProcess);

impl Probe {
    /// Start the far end. Call it before applying a profile, so that nothing
    /// about starting it depends on the link.
    fn start() -> Self {
        test_env();
        let mut process = GuestProcess::start(&repo_root(), "test", &["link-probe"])
            .expect("failed to start the link probe");
        process.wait_ready().expect("the link probe did not start");
        Self(process)
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        if let Err(error) = self.0.finish() {
            eprintln!("the link probe did not exit: {error:#}");
        }
    }
}

/// Tells one measurement's datagrams from every other's, in eight characters.
fn token() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{:06x}{next:02x}", std::process::id() & 0xff_ffff)
}

fn udp() -> UdpSocket {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("failed to bind a UDP socket");
    socket
        .connect(PROBE)
        .expect("failed to address the UDP relay");
    socket
}

/// Receive one datagram, or nothing within `limit`. A refused datagram is an
/// ordinary loss to these tests, reported on the next call.
fn receive(socket: &UdpSocket, limit: Duration) -> Option<String> {
    let deadline = Instant::now() + limit;
    let mut buffer = [0; 2048];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        socket
            .set_read_timeout(Some(left))
            .expect("failed to set a read timeout");
        if let Ok(count) = socket.recv(&mut buffer) {
            return Some(String::from_utf8_lossy(&buffer[..count]).into_owned());
        }
    }
}

/// Repeat a request until a datagram starting with `prefix` comes back.
fn ask(socket: &UdpSocket, request: &str, prefix: &str) -> String {
    let deadline = Instant::now() + ANSWER;
    while Instant::now() < deadline {
        let _ = socket.send(request.as_bytes());
        let retry = Instant::now() + Duration::from_secs(1);
        while let Some(answer) = receive(socket, retry.saturating_duration_since(Instant::now())) {
            if answer.starts_with(prefix) {
                return answer;
            }
        }
    }
    panic!("the link probe did not answer {request:?} within {ANSWER:?}");
}

fn numbered(token: &str, seq: u32, size: usize) -> Vec<u8> {
    let mut datagram = format!("D {token} {seq} ").into_bytes();
    assert!(datagram.len() <= size, "no room for the sequence number");
    datagram.resize(size, b'x');
    datagram
}

fn sequence(datagram: &str) -> u32 {
    let field = datagram.split_whitespace().nth(2);
    field
        .and_then(|seq| seq.parse().ok())
        .unwrap_or_else(|| panic!("not a numbered datagram: {datagram:?}"))
}

fn sleep_until(when: Instant) {
    std::thread::sleep(when.saturating_duration_since(Instant::now()));
}

/// Distinct datagrams that arrived, their size on the wire, and the time from
/// the first to the last.
#[derive(Debug)]
struct Arrived {
    count: u32,
    wire_bytes: usize,
    elapsed: Duration,
}

impl Arrived {
    fn loss_percent(&self, sent: u32) -> f64 {
        f64::from(sent - self.count) * 100.0 / f64::from(sent)
    }

    /// The first datagram starts the clock, so its own bytes do not count.
    fn kbit(&self) -> f64 {
        let counted = self.wire_bytes as f64 * f64::from(self.count - 1) / f64::from(self.count);
        counted * 8.0 / 1000.0 / self.elapsed.as_secs_f64()
    }
}

/// What the far side saw of the sequences in `[low, high)`.
fn arrived_far(socket: &UdpSocket, token: &str, low: u32, high: u32) -> Arrived {
    let answer = ask(
        socket,
        &format!("Q {token} {low} {high}"),
        &format!("A {token} "),
    );
    let fields: Vec<u64> = answer
        .split_whitespace()
        .skip(2)
        .map(|field| field.parse().expect("the probe answers in numbers"))
        .collect();
    Arrived {
        count: fields[0] as u32,
        wire_bytes: fields[1] as usize,
        elapsed: Duration::from_nanos(fields[2]),
    }
}

/// Send numbered datagrams to the far side, evenly paced.
fn stream_up(count: u32, size: usize, interval: Duration) -> Arrived {
    let socket = udp();
    let token = token();
    let start = Instant::now();
    for seq in 0..count {
        sleep_until(start + interval * seq);
        let _ = socket.send(&numbered(&token, seq, size));
    }
    // The link keeps datagrams in order, so an answer follows everything sent.
    arrived_far(&socket, &token, 0, count)
}

/// Ask for numbered datagrams from the far side, repeating until the first of
/// them arrives.
fn request_stream(
    socket: &UdpSocket,
    token: &str,
    count: u32,
    size: usize,
    interval: Duration,
) -> String {
    let request = format!("S {token} {count} {size} {}", interval.as_micros());
    ask(socket, &request, &format!("D {token} "))
}

/// Have the far side send numbered datagrams, evenly paced.
fn stream_down(count: u32, size: usize, interval: Duration) -> Arrived {
    let socket = udp();
    let token = token();
    let mut seen = std::collections::HashSet::new();
    let mut span: Option<(Instant, Instant)> = None;
    let mut next = Some(request_stream(&socket, &token, count, size, interval));
    while let Some(datagram) = next {
        let now = Instant::now();
        seen.insert(sequence(&datagram));
        span = Some((span.map_or(now, |(first, _)| first), now));
        next = (seen.len() < count as usize)
            .then(|| receive(&socket, STREAM_OVER))
            .flatten();
    }
    let (first, last) = span.expect("the request was answered");
    Arrived {
        count: seen.len() as u32,
        wire_bytes: seen.len() * (size + UDP_OVERHEAD),
        elapsed: last - first,
    }
}

/// Both directions at once, as real traffic uses the link.
fn stream_both(count: u32, size: usize, interval: Duration) -> [(&'static str, Arrived); 2] {
    std::thread::scope(|scope| {
        let up = scope.spawn(|| stream_up(count, size, interval));
        let down = stream_down(count, size, interval);
        [
            ("up", up.join().expect("the upward stream failed")),
            ("down", down),
        ]
    })
}

/// The fastest of several round trips; the others include retransmissions.
fn udp_rtt_ms() -> f64 {
    let socket = udp();
    let token = token();
    let mut best = f64::INFINITY;
    let mut answered = 0;
    for seq in 0..60 {
        let echo = format!("E {token} {seq} ");
        let sent = Instant::now();
        let _ = socket.send(echo.as_bytes());
        while let Some(answer) = receive(
            &socket,
            Duration::from_secs(1).saturating_sub(sent.elapsed()),
        ) {
            if answer == echo {
                best = best.min(sent.elapsed().as_secs_f64() * 1000.0);
                answered += 1;
                break;
            }
        }
        if answered == 10 {
            return best;
        }
    }
    panic!("only {answered} of 60 UDP echoes came back");
}

fn tcp(request: &str) -> TcpStream {
    let mut stream = TcpStream::connect(PROBE).expect("failed to reach the TCP probe");
    stream.set_nodelay(true).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    writeln!(stream, "{request}").expect("failed to send a request to the TCP probe");
    stream
}

fn tcp_echo(stream: &mut TcpStream, byte: u8) -> std::io::Result<()> {
    stream.write_all(&[byte])?;
    let mut answer = [0];
    stream.read_exact(&mut answer)?;
    assert_eq!(answer, [byte], "the TCP echo changed a byte");
    Ok(())
}

fn tcp_rtt_ms() -> f64 {
    let mut stream = tcp("echo");
    (0..10)
        .map(|round| {
            let sent = Instant::now();
            tcp_echo(&mut stream, round).expect("a TCP echo did not come back");
            sent.elapsed().as_secs_f64() * 1000.0
        })
        .fold(f64::INFINITY, f64::min)
}

/// Both times start before the first data byte is sent, so they include a round
/// trip. Data held back behind a lost first segment therefore cannot arrive in a
/// burst that makes the link look faster than it is.
fn tcp_up_kbit(bytes: usize) -> f64 {
    let mut stream = tcp(&format!("sink {bytes}"));
    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .expect("the TCP sink did not start");
    assert_eq!(line, "go\n");
    stream
        .write_all(&vec![b'x'; bytes])
        .expect("failed to send to the TCP sink");
    line.clear();
    reader
        .read_line(&mut line)
        .expect("the TCP sink did not finish");
    let elapsed: u64 = line.trim().parse().expect("the TCP sink answers in ns");
    bytes as f64 * 8.0 * 1e6 / elapsed as f64
}

fn tcp_down_kbit(bytes: usize) -> f64 {
    let start = Instant::now();
    let mut stream = tcp(&format!("source {bytes}"));
    stream
        .read_exact(&mut vec![0; bytes])
        .expect("the TCP source did not finish");
    bytes as f64 * 8.0 / 1000.0 / start.elapsed().as_secs_f64()
}

fn measure(profile: Profile, expected: &Expected) {
    const SMALL: usize = 40;
    const LARGE: usize = 1200;
    let _probe = Probe::start();
    let _link = LinkProfile::apply(&repo_root(), profile).unwrap();

    assert_within("UDP RTT in ms", udp_rtt_ms(), expected.rtt_ms);
    assert_within("TCP RTT in ms", tcp_rtt_ms(), expected.rtt_ms);

    // Before the rate, so that no datagram is lost to a full queue.
    let interval = Duration::from_secs(1) / expected.datagrams_per_second;
    for (direction, arrived) in stream_both(expected.datagrams, SMALL, interval) {
        assert_within(
            &format!("UDP loss {direction} in %"),
            arrived.loss_percent(expected.datagrams),
            expected.loss_percent,
        );
    }

    let bits = ((LARGE + UDP_OVERHEAD) * 8) as f64;
    let interval = Duration::from_secs_f64(bits / f64::from(expected.offered_kbit) / 1000.0);
    let count = (expected.offered_for.as_secs_f64() / interval.as_secs_f64()) as u32;
    for (direction, arrived) in stream_both(count, LARGE, interval) {
        assert_within(
            &format!("UDP rate {direction} in kbit/s"),
            arrived.kbit(),
            expected.udp_kbit,
        );
    }

    assert_within(
        "TCP goodput up in kbit/s",
        tcp_up_kbit(expected.tcp_bytes),
        expected.tcp_kbit,
    );
    assert_within(
        "TCP goodput down in kbit/s",
        tcp_down_kbit(expected.tcp_bytes),
        expected.tcp_kbit,
    );
}

#[test]
#[ignore = "requires the Docker SSH fixture"]
fn clean_link_is_fast_and_lossless() {
    measure(Profile::Clean, &CLEAN);
}

#[test]
#[ignore = "requires the Docker SSH fixture"]
fn rtt150_has_its_delay_loss_and_rate_both_ways() {
    measure(Profile::Rtt150, &RTT150);
}

#[test]
#[ignore = "requires the Docker SSH fixture"]
fn rtt500_has_its_delay_loss_and_rate_both_ways() {
    measure(Profile::Rtt500, &RTT500);
}

// ---------------------------------------------------------------------------
// What a profile reaches, and what it leaves behind
// ---------------------------------------------------------------------------

/// The time until sshd's banner arrives over the port every other test uses.
fn ssh_banner(limit: Duration) -> std::io::Result<Duration> {
    let start = Instant::now();
    let mut stream = TcpStream::connect("127.0.0.1:2223")?;
    stream.set_read_timeout(Some(limit))?;
    let mut banner = [0; 4];
    stream.read_exact(&mut banner)?;
    assert_eq!(&banner, b"SSH-");
    Ok(start.elapsed())
}

#[test]
#[ignore = "requires the Docker SSH fixture"]
fn ssh_path_is_shaped_and_cut() {
    test_env();
    proxy_set_enabled(true);
    let mut link = LinkProfile::apply(&repo_root(), Profile::Clean).unwrap();
    let clean = (0..3)
        .map(|_| ssh_banner(SETTLE).expect("no SSH banner on a clean link"))
        .min()
        .unwrap();
    assert!(
        clean < Duration::from_millis(150),
        "clean banner: {clean:?}"
    );

    link.set(Profile::Rtt150).unwrap();
    let slow = ssh_banner(ANSWER).expect("no SSH banner on a slow link");
    assert!(slow >= Duration::from_millis(150), "slow banner: {slow:?}");

    link.set(Profile::Cut).unwrap();
    let cut = ssh_banner(Duration::from_secs(3)).unwrap_err();
    assert!(
        matches!(
            cut.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ),
        "a cut must be silent, not {cut:?}"
    );
}

#[test]
#[ignore = "requires the Docker SSH fixture"]
fn cut_passes_nothing_and_streams_resume_after_it() {
    const SIZE: usize = 40;
    const EVERY: Duration = Duration::from_millis(20);
    /// Long enough for a neighbor entry to expire if ARP were cut as well, about
    /// eight seconds. The relay would then queue datagrams sent during the cut
    /// and deliver them after it.
    const HELD: Duration = Duration::from_secs(12);

    let _probe = Probe::start();
    let mut link = LinkProfile::apply(&repo_root(), Profile::Rtt150).unwrap();
    let mut connection = tcp("echo");
    tcp_echo(&mut connection, 1).expect("the connection did not open");

    let far = udp();
    let down_token = token();
    request_stream(&far, &down_token, 10_000, SIZE, EVERY);
    let up_token = token();
    let sent = Watched::new(0_u32);
    let received = Watched::new(Vec::<u32>::new());
    let stop = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        // Ends both threads when an assertion below fails, or the scope would
        // wait for them forever.
        struct Stop<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let _stop = Stop(&stop);
        scope.spawn(|| {
            let socket = udp();
            let start = Instant::now();
            for seq in 0.. {
                sleep_until(start + EVERY * seq);
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let _ = socket.send(&numbered(&up_token, seq, SIZE));
                *sent.lock() = seq + 1;
            }
        });
        scope.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                if let Some(datagram) = receive(&far, Duration::from_millis(200)) {
                    received.lock().push(sequence(&datagram));
                }
            }
        });
        received.wait_until("the downward stream", ANSWER, |seen| {
            (seen.len() > 20).then_some(())
        });
        let query = udp();
        assert!(arrived_far(&query, &up_token, 0, u32::MAX).count > 0);

        link.set(Profile::Cut).unwrap();
        // What was already on its way still arrives, 75 ms later.
        std::thread::sleep(Duration::from_secs(1));
        let (up_from, down_from) = (sent.get(), received.lock().len());
        connection.write_all(&[2]).unwrap();
        connection
            .set_read_timeout(Some(HELD))
            .expect("failed to set a read timeout");
        let silent = connection.read(&mut [0]).unwrap_err();
        assert!(
            matches!(
                silent.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ),
            "a cut must be silent, not {silent:?}"
        );
        let up_to = sent.get();
        assert!(up_to - up_from > 300, "the upward stream stalled by itself");
        let seen = received.get();
        assert_eq!(seen.len(), down_from, "datagrams came down through the cut");
        let last_before = *seen.last().unwrap();

        link.set(Profile::Clean).unwrap();
        connection
            .set_read_timeout(Some(Duration::from_secs(60)))
            .unwrap();
        let mut answer = [0];
        connection
            .read_exact(&mut answer)
            .expect("the open connection did not survive the cut");
        assert_eq!(answer, [2]);

        let first_after = received.wait_until("the downward stream to resume", ANSWER, |seen| {
            (seen.len() > down_from + 20).then(|| seen[down_from])
        });
        assert!(
            first_after - last_before > 300,
            "the far side stopped sending: {last_before} then {first_after}"
        );
        assert_eq!(
            arrived_far(&query, &up_token, up_from, up_to).count,
            0,
            "datagrams went up through the cut"
        );
        wait_within("the upward stream to resume", ANSWER, || {
            arrived_far(&query, &up_token, up_to, u32::MAX).count > 20
        });
    });
}

/// Fails unless the container holds no shaping and the link measures clean.
fn assert_link_is_clean() {
    let state = remote_exec(&[
        "sh",
        "-c",
        "tc qdisc show && tc filter show dev eth0 ingress && ip -o link show && echo complete",
    ]);
    assert!(state.ends_with("complete"), "{state}");
    for leftover in ["netem", "tbf", "prio", "ingress", "shape0", "mirred"] {
        assert!(!state.contains(leftover), "{leftover} is left: {state}");
    }
    assert_within("UDP RTT after cleanup in ms", udp_rtt_ms(), (0.0, 50.0));
    assert_within("TCP RTT after cleanup in ms", tcp_rtt_ms(), (0.0, 50.0));
}

#[test]
#[ignore = "requires the Docker SSH fixture"]
fn a_panicking_test_leaves_the_link_clean() {
    let _probe = Probe::start();
    let panic = catch_unwind(AssertUnwindSafe(|| {
        with_link_profile(&repo_root(), Profile::Rtt500, |_| {
            assert_within("UDP RTT in ms", udp_rtt_ms(), RTT500.rtt_ms);
            panic!("the body failed on purpose");
        })
        .unwrap();
    }))
    .unwrap_err();
    assert_eq!(
        panic.downcast_ref::<&str>(),
        Some(&"the body failed on purpose")
    );
    assert_link_is_clean();
}

/// SIGKILL to the whole process group is the least orderly end a test can have:
/// no destructor runs, and it is what a test runner does after a timeout.
#[test]
#[ignore = "requires the Docker SSH fixture"]
fn a_killed_test_leaves_the_link_clean() {
    const OWNER_ENV: &str = "YINZ_LINK_PROFILE_OWNER";
    if std::env::var_os(OWNER_ENV).is_some() {
        let _link = LinkProfile::apply(&repo_root(), Profile::Rtt500).unwrap();
        println!("held");
        loop {
            std::thread::park();
        }
    }

    let _probe = Probe::start();
    let mut owner = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "link_profiles_ssh::a_killed_test_leaves_the_link_clean",
            "--ignored",
            "--nocapture",
        ])
        .env(OWNER_ENV, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn()
        .expect("failed to start the profile's owner");
    let group = nix::unistd::Pid::from_raw(owner.id() as i32);
    let held = std::io::BufReader::new(owner.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .any(|line| line.ends_with("held"));
    let slow = held.then(|| catch_unwind(udp_rtt_ms));
    nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL).unwrap();
    owner.wait().unwrap();
    let slow = slow
        .expect("the owner never held the profile")
        .expect("no UDP echo under the owner's profile");
    assert_within("UDP RTT in ms", slow, RTT500.rtt_ms);

    // Taking the link waits for nothing: it fails while the old holder lives.
    // Watch the container instead, without repairing anything.
    wait_for_remote("the abandoned profile to be removed", || {
        !remote_exec(&["tc", "qdisc", "show"]).contains("netem")
            && remote_pids("link-profile hold").is_empty()
    });
    assert_link_is_clean();
}

#[test]
#[ignore = "requires the Docker SSH fixture"]
fn shaping_is_confined_to_the_far_machine() {
    #[cfg(target_os = "linux")]
    fn host_ifb_devices() -> Vec<std::ffi::OsString> {
        let mut names: Vec<_> = std::fs::read_dir("/sys/class/net")
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().starts_with("ifb"))
            .collect();
        names.sort();
        names
    }

    test_env();
    proxy_set_enabled(true);
    #[cfg(target_os = "linux")]
    let before = host_ifb_devices();
    let _link = LinkProfile::apply(&repo_root(), Profile::Rtt150).unwrap();
    #[cfg(target_os = "linux")]
    {
        assert_eq!(host_ifb_devices(), before);
        let host = std::fs::read_link("/proc/self/ns/net").unwrap();
        let guest = remote_exec(&["readlink", "/proc/self/ns/net"]);
        assert!(guest.starts_with("net:["), "{guest}");
        assert_ne!(host.to_str(), Some(guest.as_str()));
    }

    // Over ssh, because that is where pane processes come from.
    let output = Command::new("ssh")
        .args([
            HOST,
            "grep CapEff /proc/self/status; tc qdisc del dev eth0 root; echo status=$?",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("failed to run ssh");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("CapEff:\t0000000000000000"), "{output:?}");
    assert!(stdout.contains("status="), "{output:?}");
    assert!(!stdout.contains("status=0"), "{output:?}");
    assert!(remote_exec(&["tc", "qdisc", "show"]).contains("netem"));
}

/// Without the timeout every UDP client would leave a process in the relay for
/// good, and nothing else here would notice.
#[test]
#[ignore = "requires the Docker SSH fixture"]
fn relay_ends_idle_clients() {
    test_env();
    let output = Command::new("docker")
        .args(["compose", "-p", COMPOSE_PROJECT, "-f", COMPOSE_FILE])
        .args(["exec", "-T", "link-relay", "cat", "/proc/1/cmdline"])
        .current_dir(repo_root())
        .output()
        .expect("failed to run docker compose exec");
    assert!(output.status.success(), "{output:?}");
    let command = String::from_utf8(output.stdout).unwrap();
    let arguments: Vec<&str> = command.trim_end_matches('\0').split('\0').collect();
    assert!(
        arguments[0].ends_with("socat") && arguments[1..].starts_with(&["-T", "60"]),
        "{arguments:?}"
    );
}
