//! Two real endpoints exchange data through a UDP proxy that can cut the path and change the
//! client's address. Most tests pause Tokio's clock, so a 300-second cut takes no real time.

use super::*;
use crate::{
    endpoint::{client_config, client_tls, server_config, server_tls, transport},
    Identity, SERVER_NAME,
};
use quinn::{Connection, Endpoint, EndpointConfig, RecvStream, SendStream};
use std::{
    fmt,
    future::Future,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        atomic::{AtomicUsize, Ordering},
        LazyLock, Mutex,
    },
};
use tokio::{
    net::UdpSocket,
    sync::{mpsc, watch},
    task::{JoinHandle, JoinSet},
    time::{self, sleep, sleep_until, timeout},
};

const CUT: Duration = Duration::from_secs(300);
/// The acceptance limit for a path that returns without random loss.
const LIMIT: Duration = Duration::from_secs(2);
/// How long to watch for a recovery that should meet a limit, so that a failure shows how late it
/// was.
const OBSERVED: Duration = Duration::from_secs(40);
/// How long traffic may take to reach the state in which a cut proves something.
const START_LIMIT: Duration = Duration::from_secs(30);

// The proxy.

/// A link's behavior in each direction.
#[derive(Clone, Copy, Debug)]
struct Shape {
    one_way_delay: Duration,
    /// Random loss, in datagrams per thousand.
    loss_per_mille: u64,
    bytes_per_second: u64,
    /// Bytes that each datagram occupies on the link besides its payload.
    header: usize,
    queue: Queue,
}

/// What the link holds before it drops new datagrams.
#[derive(Clone, Copy, Debug)]
enum Queue {
    /// Bytes waiting for the bottleneck.
    Bytes(u64),
    /// Datagrams anywhere on the link, including those only waiting out the delay, as netem counts.
    Datagrams(usize),
}

impl Shape {
    /// No random loss. The bottleneck keeps Quinn's window well below the flow-control window.
    fn lossless(rtt_ms: u64) -> Self {
        Self {
            one_way_delay: Duration::from_millis(rtt_ms / 2),
            loss_per_mille: 0,
            bytes_per_second: 2_000_000,
            header: 0,
            queue: Queue::Bytes(100_000),
        }
    }

    /// `Rtt150` in docs/REMOTE_SESSIONS.md, shaped as docker/remote-pane-link-profile.sh does it.
    /// The header is Ethernet, IPv4 and UDP.
    fn rtt150() -> Self {
        Self {
            one_way_delay: Duration::from_millis(75),
            loss_per_mille: 10,
            bytes_per_second: 512_000 / 8,
            header: 42,
            queue: Queue::Datagrams(100),
        }
    }

    /// `Rtt500` in docs/REMOTE_SESSIONS.md.
    fn rtt500() -> Self {
        Self {
            one_way_delay: Duration::from_millis(250),
            loss_per_mille: 50,
            bytes_per_second: 128_000 / 8,
            header: 42,
            queue: Queue::Datagrams(64),
        }
    }
}

/// SplitMix64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

/// A datagram on the link.
struct InFlight {
    deliver_at: time::Instant,
    payload: Vec<u8>,
    /// The upstream socket when the datagram entered the link.
    upstream: Arc<UdpSocket>,
}

/// One direction of the link.
struct Lane {
    shape: Shape,
    rng: Rng,
    /// When the bottleneck has sent everything it has accepted.
    free_at: time::Instant,
    on_link: Arc<AtomicUsize>,
    deliveries: mpsc::UnboundedSender<InFlight>,
}

impl Lane {
    fn offer(&mut self, payload: &[u8], upstream: &Arc<UdpSocket>) {
        // One draw for each datagram, even if it is then dropped for another reason.
        if self.rng.next() % 1000 < self.shape.loss_per_mille {
            return;
        }
        let now = time::Instant::now();
        let start = self.free_at.max(now);
        let size = (payload.len() + self.shape.header) as u64;
        let full = match self.shape.queue {
            Queue::Bytes(limit) => {
                let waiting = (start - now).as_secs_f64() * self.shape.bytes_per_second as f64;
                waiting as u64 + size > limit
            },
            Queue::Datagrams(limit) => self.on_link.load(Ordering::SeqCst) >= limit,
        };
        if full {
            return;
        }
        self.free_at =
            start + Duration::from_secs_f64(size as f64 / self.shape.bytes_per_second as f64);
        self.on_link.fetch_add(1, Ordering::SeqCst);
        // The delivery task outlives the lane, except while the proxy is being dropped.
        let _ = self.deliveries.send(InFlight {
            // Serving the bottleneck before the delay gives the same time as serving it after.
            deliver_at: self.free_at + self.shape.one_way_delay,
            payload: payload.to_vec(),
            upstream: upstream.clone(),
        });
    }
}

struct Path {
    cut: bool,
    /// Larger payloads are dropped.
    max_payload: usize,
    /// The socket whose address the server sees as the client's.
    upstream: Arc<UdpSocket>,
    /// Where the client is.
    client: Option<SocketAddr>,
    up: Lane,
    down: Lane,
}

/// The client's address after a change, as the server sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Address {
    Same,
    /// Quinn treats this as a NAT rebinding and clones the congestion controller.
    NewPort,
    /// Quinn starts again with a new controller, window and round-trip estimate. Only Linux accepts
    /// any 127.0.0.0/8 address without setup; macOS needs an alias.
    #[cfg(target_os = "linux")]
    NewIp,
}

const ADDRESSES: &[Address] = &[
    Address::Same,
    Address::NewPort,
    #[cfg(target_os = "linux")]
    Address::NewIp,
];

struct Proxy {
    path: Arc<Mutex<Path>>,
    front: Arc<UdpSocket>,
    _tasks: JoinSet<()>,
    upstream_reader: AbortOnDrop,
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn bind(ip: Ipv4Addr) -> std::net::UdpSocket {
    let socket = std::net::UdpSocket::bind((ip, 0)).unwrap();
    socket.set_nonblocking(true).unwrap();
    socket
}

fn proxy_socket(ip: Ipv4Addr) -> Arc<UdpSocket> {
    Arc::new(UdpSocket::from_std(bind(ip)).unwrap())
}

impl Proxy {
    fn new(server: SocketAddr, shape: Shape, seed: u64) -> Self {
        let front = proxy_socket(Ipv4Addr::LOCALHOST);
        let upstream = proxy_socket(Ipv4Addr::LOCALHOST);
        let lane = || {
            let (deliveries, queue) = mpsc::unbounded_channel();
            let lane = Lane {
                shape,
                rng: Rng(0),
                free_at: time::Instant::now(),
                on_link: Arc::default(),
                deliveries,
            };
            (lane, queue)
        };
        let ((up, up_queue), (down, down_queue)) = (lane(), lane());
        let (up_count, down_count) = (up.on_link.clone(), down.on_link.clone());
        let mut state = Path {
            cut: false,
            max_payload: usize::MAX,
            upstream: upstream.clone(),
            client: None,
            up,
            down,
        };
        state.seed_loss(seed);
        let path = Arc::new(Mutex::new(state));

        let mut tasks = JoinSet::new();
        tasks.spawn({
            let (path, front) = (path.clone(), front.clone());
            async move {
                let mut buffer = vec![0; 65_536];
                loop {
                    let (len, from) = front.recv_from(&mut buffer).await.unwrap();
                    let mut path = path.lock().unwrap();
                    path.client = Some(from);
                    if path.admits(len) {
                        let upstream = path.upstream.clone();
                        path.up.offer(&buffer[..len], &upstream);
                    }
                }
            }
        });
        tasks.spawn(deliver(
            up_queue,
            up_count,
            path.clone(),
            move |_, packet| Some((packet.upstream.clone(), server)),
        ));
        tasks.spawn(deliver(down_queue, down_count, path.clone(), {
            let front = front.clone();
            move |path, packet| {
                // Sent to an address the client has left.
                Arc::ptr_eq(&path.upstream, &packet.upstream)
                    .then_some(path.client)
                    .flatten()
                    .map(|client| (front.clone(), client))
            }
        }));
        Self {
            upstream_reader: read_upstream(upstream, path.clone()),
            path,
            front,
            _tasks: tasks,
        }
    }

    fn address(&self) -> SocketAddr {
        self.front.local_addr().unwrap()
    }

    /// Drops everything in both directions, including what is already on the link.
    fn cut(&self) {
        self.path.lock().unwrap().cut = true;
    }

    fn restore(&self, seed: u64) {
        let mut path = self.path.lock().unwrap();
        path.cut = false;
        path.seed_loss(seed);
    }

    /// Moves the client to a new address. The old one stops working.
    fn change_address(&mut self, address: Address) {
        let ip = match address {
            Address::Same => return,
            Address::NewPort => Ipv4Addr::LOCALHOST,
            #[cfg(target_os = "linux")]
            Address::NewIp => Ipv4Addr::new(127, 0, 0, 2),
        };
        // The old socket is still open, so the new one cannot get the same port.
        let upstream = proxy_socket(ip);
        self.upstream_reader = read_upstream(upstream.clone(), self.path.clone());
        self.path.lock().unwrap().upstream = upstream;
    }

    fn limit_payload(&self, max: usize) {
        self.path.lock().unwrap().max_payload = max;
    }
}

impl Path {
    fn admits(&self, len: usize) -> bool {
        !self.cut && len <= self.max_payload
    }

    fn seed_loss(&mut self, seed: u64) {
        self.up.rng = Rng(seed);
        self.down.rng = Rng(!seed);
    }
}

fn read_upstream(socket: Arc<UdpSocket>, path: Arc<Mutex<Path>>) -> AbortOnDrop {
    AbortOnDrop(tokio::spawn(async move {
        let mut buffer = vec![0; 65_536];
        loop {
            let (len, _) = socket.recv_from(&mut buffer).await.unwrap();
            let mut path = path.lock().unwrap();
            if path.admits(len) {
                path.down.offer(&buffer[..len], &socket);
            }
        }
    }))
}

/// Delivers one direction in order. `route` picks the socket and destination.
async fn deliver(
    mut queue: mpsc::UnboundedReceiver<InFlight>,
    on_link: Arc<AtomicUsize>,
    path: Arc<Mutex<Path>>,
    route: impl Fn(&Path, &InFlight) -> Option<(Arc<UdpSocket>, SocketAddr)>,
) {
    while let Some(packet) = queue.recv().await {
        sleep_until(packet.deliver_at).await;
        on_link.fetch_sub(1, Ordering::SeqCst);
        let route = {
            let path = path.lock().unwrap();
            if path.cut {
                None
            } else {
                route(&path, &packet)
            }
        };
        if let Some((socket, to)) = route {
            // UDP may lose it, and QUIC then recovers.
            let _ = socket.send_to(&packet.payload, to).await;
        }
    }
}

// The data.

/// How far a peer lets a sender go beyond what the peer has read. This is Quinn's default, which
/// the endpoints keep.
const STREAM_WINDOW: u64 = 1_250_000;
/// How much each side tries to keep written but not yet received by the peer. It is well over twice
/// the window that the bottleneck allows. A writer can stay below it while the peer's latest credit
/// is on its way, so no test may require a side to write during a cut.
const BACKLOG: u64 = 700_000;
/// What each side adds to its backlog during a cut, as far as the peer's credit allows, and once more
/// before it finishes. The probes of a 300-second cut carry about 720 KB, so without the addition
/// more senders have no unsent data left when the path returns. The lossy recovery times in the crate
/// docs depend on it.
const EXTRA: u64 = 100_000;
/// The length is prime, so bytes that are lost, repeated or moved do not match.
const PATTERN_LEN: usize = 1_000_003;

static PATTERN: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let mut rng = Rng(948);
    (0..PATTERN_LEN).map(|_| rng.next() as u8).collect()
});

/// The bytes from `offset` to the end of the pattern. The two directions carry different bytes.
fn pattern(from: Role, offset: u64) -> &'static [u8] {
    let salt = match from {
        Role::Client => 0,
        Role::Server => PATTERN_LEN as u64 / 2,
    };
    &PATTERN[((offset + salt) % PATTERN_LEN as u64) as usize..]
}

#[derive(Clone, Copy, Debug)]
enum Role {
    Client,
    Server,
}

#[derive(Clone, Copy)]
struct Demand {
    backlog: u64,
    finish: bool,
}

/// Writes until told to finish, and returns the number of bytes written.
async fn write_bulk(
    from: Role,
    mut stream: SendStream,
    mut demand: watch::Receiver<Demand>,
    mut received: watch::Receiver<u64>,
    written: watch::Sender<u64>,
) -> u64 {
    let mut total = 0;
    let mut end = None;
    loop {
        let Demand { backlog, finish } = *demand.borrow_and_update();
        if finish && end.is_none() {
            end = Some(total + EXTRA);
        }
        let target = end.unwrap_or(*received.borrow_and_update() + backlog);
        if total < target {
            let chunk = pattern(from, total);
            let len = chunk.len().min(16_384).min((target - total) as usize);
            total += stream.write(&chunk[..len]).await.unwrap() as u64;
            written.send_replace(total);
        } else if end.is_some() {
            stream.finish().unwrap();
            return total;
        } else {
            tokio::select! {
                changed = demand.changed() => changed.unwrap(),
                changed = received.changed() => changed.unwrap(),
            }
        }
    }
}

/// Checks every byte, and returns how many arrived before the stream ended.
async fn read_bulk(
    from: Role,
    mut stream: RecvStream,
    received: watch::Sender<u64>,
    activity: Arc<watch::Sender<()>>,
) -> u64 {
    let mut total = 0;
    while let Some(chunk) = stream.read_chunk(usize::MAX, true).await.unwrap() {
        let mut bytes = &chunk.bytes[..];
        while !bytes.is_empty() {
            let expected = pattern(from, total);
            let len = expected.len().min(bytes.len());
            assert!(bytes[..len] == expected[..len], "wrong bytes at {total}");
            total += len as u64;
            bytes = &bytes[len..];
        }
        received.send_replace(total);
        activity.send_replace(());
    }
    total
}

/// The bulk data one side sends.
struct Bulk {
    sender: Connection,
    demand: watch::Sender<Demand>,
    written: watch::Receiver<u64>,
    received: watch::Receiver<u64>,
    writer: JoinHandle<u64>,
    reader: JoinHandle<u64>,
}

impl Bulk {
    fn start(
        from: Role,
        sender: Connection,
        send: SendStream,
        recv: RecvStream,
        activity: Arc<watch::Sender<()>>,
    ) -> Self {
        let (demand, demand_rx) = watch::channel(Demand {
            backlog: BACKLOG,
            finish: false,
        });
        let (written_tx, written) = watch::channel(0);
        let (received_tx, received) = watch::channel(0);
        Self {
            sender,
            demand,
            written,
            writer: tokio::spawn(write_bulk(
                from,
                send,
                demand_rx,
                received.clone(),
                written_tx,
            )),
            reader: tokio::spawn(read_bulk(from, recv, received_tx, activity)),
            received,
        }
    }

    fn written(&self) -> u64 {
        *self.written.borrow()
    }

    fn state(&self) -> SenderState {
        let path = self.sender.stats().path;
        SenderState {
            cwnd: path.cwnd,
            congestion_events: path.congestion_events,
            // The writer reports what it wrote afterwards, so the reader may briefly be ahead.
            backlog: self.written().saturating_sub(*self.received.borrow()),
        }
    }

    /// Waits for the first byte beyond those received so far.
    fn next_byte(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut received = self.received.clone();
        let before = *received.borrow();
        async move {
            received.wait_for(|now| *now > before).await.unwrap();
        }
    }

    /// Everything written has arrived, once and in order.
    async fn complete(self) {
        self.demand.send_modify(|demand| demand.finish = true);
        let (written, read) = tokio::join!(self.writer, self.reader);
        assert_eq!(written.unwrap(), read.unwrap());
    }
}

#[derive(Debug)]
struct SenderState {
    cwnd: u64,
    congestion_events: u64,
    backlog: u64,
}

impl SenderState {
    /// Only the congestion window holds back data that is already written: more than the window is
    /// waiting, and Quinn accepts no more from a writer than the peer's credit covers. This is the
    /// state in which Quinn stalls after a cut. The writer itself may be waiting for credit.
    ///
    /// The window must also be well below the stream window. With flow control as the limit, Quinn's
    /// own controller would recover too, so a cut would prove nothing.
    fn blocked_by_congestion(&self) -> bool {
        self.congestion_events > 0 && self.cwnd < STREAM_WINDOW / 2 && self.backlog > 2 * self.cwnd
    }
}

// The connection under test.

#[derive(Clone, Copy, Debug)]
struct Setup {
    shape: Shape,
    /// Use Quinn's CUBIC directly, to show that a test can fail.
    stock_controller: bool,
    server_migration: bool,
    /// Fixes Quinn's random choices as well as the link's losses. Production endpoints must keep
    /// Quinn's random seed, because connection IDs and path challenges come from it.
    seed: Option<u64>,
}

impl Setup {
    fn shipped(shape: Shape) -> Self {
        Self {
            shape,
            stock_controller: false,
            server_migration: true,
            seed: None,
        }
    }

    fn stock_controller(self) -> Self {
        Self {
            stock_controller: true,
            ..self
        }
    }

    fn seeded(self, seed: u64) -> Self {
        Self {
            seed: Some(seed),
            ..self
        }
    }

    fn transport(&self) -> quinn::TransportConfig {
        let mut transport = transport().unwrap();
        if self.stock_controller {
            transport.congestion_controller_factory(Arc::new(CubicConfig::default()));
        }
        transport
    }

    fn endpoint(
        &self,
        ip: Ipv4Addr,
        role: Role,
        server_config: Option<quinn::ServerConfig>,
    ) -> Endpoint {
        let mut config = EndpointConfig::default();
        config.rng_seed(self.seed.map(|seed| {
            let mut bytes = [role as u8; 32];
            bytes[..8].copy_from_slice(&seed.to_le_bytes());
            bytes
        }));
        Endpoint::new(config, server_config, bind(ip), Arc::new(TokioRuntime)).unwrap()
    }

    /// Connects through a new proxy and opens the stream for single bytes.
    async fn connect(self) -> Pair {
        let (server_id, client_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let (server_pin, client_pin) = (server_id.fingerprint(), client_id.fingerprint());

        let tls = server_tls(server_id, client_pin).unwrap();
        let mut config = server_config(tls, self.transport()).unwrap();
        config.migration(self.server_migration);
        let server = self.endpoint(Ipv4Addr::UNSPECIFIED, Role::Server, Some(config));
        let tls = client_tls(client_id, server_pin).unwrap();
        let mut client = self.endpoint(Ipv4Addr::LOCALHOST, Role::Client, None);
        client.set_default_client_config(client_config(tls, self.transport()).unwrap());

        let port = server.local_addr().unwrap().port();
        let proxy = Proxy::new(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            self.shape,
            self.seed.unwrap_or(0),
        );
        let (accepted, connected) = timeout(Duration::from_secs(60), async {
            tokio::join!(
                async { server.accept().await.unwrap().await.unwrap() },
                async {
                    client
                        .connect(proxy.address(), SERVER_NAME)
                        .unwrap()
                        .await
                        .unwrap()
                },
            )
        })
        .await
        .expect("the handshake did not finish");
        let single = Single::open(&connected, &accepted).await;
        Pair {
            setup: self,
            client,
            server,
            connected,
            accepted,
            proxy,
            single,
            bulk: None,
            activity: Arc::new(watch::channel(()).0),
        }
    }
}

/// A stream that is idle except for the single bytes a test writes. Its first byte after an event
/// cannot be data that was already queued.
struct Single {
    client: (SendStream, RecvStream),
    server: (SendStream, RecvStream),
}

impl Single {
    async fn open(client: &Connection, server: &Connection) -> Self {
        let mut client = client.open_bi().await.unwrap();
        // The server learns of the stream from its first byte.
        client.0.write_all(&[0]).await.unwrap();
        let mut server = server.accept_bi().await.unwrap();
        receive(&mut server.1).await;
        Self { client, server }
    }

    /// Each side writes one byte now. The result is how long each took to arrive, or none if it did
    /// not within `limit`.
    async fn exchange(&mut self, limit: Duration) -> Times {
        let ((client_send, client_recv), (server_send, server_recv)) =
            (&mut self.client, &mut self.server);
        let start = time::Instant::now();
        let (to_server, to_client) = tokio::join!(
            elapsed(start, limit, async {
                client_send.write_all(&[1]).await.unwrap();
                receive(server_recv).await;
            }),
            elapsed(start, limit, async {
                server_send.write_all(&[1]).await.unwrap();
                receive(client_recv).await;
            }),
        );
        Times {
            to_server,
            to_client,
        }
    }
}

async fn receive(stream: &mut RecvStream) {
    stream.read_exact(&mut [0]).await.unwrap();
}

async fn elapsed(
    start: time::Instant,
    limit: Duration,
    event: impl Future<Output = ()>,
) -> Option<Duration> {
    timeout(limit, event).await.ok()?;
    Some(start.elapsed())
}

/// How long each direction took, or none if it missed the time for which it was watched.
#[derive(Clone, Copy, Debug)]
struct Times {
    to_server: Option<Duration>,
    to_client: Option<Duration>,
}

impl Times {
    fn both_within(self, limit: Duration) -> bool {
        self.slower().is_some_and(|time| time <= limit)
    }

    fn neither(self) -> bool {
        self.to_server.is_none() && self.to_client.is_none()
    }

    fn slower(self) -> Option<Duration> {
        Some(self.to_server?.max(self.to_client?))
    }
}

/// Keeps a paused clock accurate while it lives.
///
/// This is an exception to the rule against sleeping in tests: the sleep waits for nothing. When
/// no task can run, a paused Tokio runtime polls the sockets without waiting and then advances the
/// clock to the next timer, even if that poll found a datagram. The datagram is then handled at the
/// later time. After an outage the next timer is often a keep-alive, so each hop could add up to
/// 500 ms to the recovery. With this task the next timer is never more than 1 ms away.
///
/// Every recovery that is timed on a paused clock needs it, from the step in which the path returns
/// until the times are taken. That includes the controls, which must fail because of Quinn and not
/// because of the clock.
fn ticker() -> AbortOnDrop {
    AbortOnDrop(tokio::spawn(async {
        loop {
            sleep(Duration::from_millis(1)).await;
        }
    }))
}

/// Which clock a test runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Clock {
    Paused,
    Real,
}

struct Pair {
    setup: Setup,
    client: Endpoint,
    server: Endpoint,
    connected: Connection,
    accepted: Connection,
    proxy: Proxy,
    single: Single,
    /// From the client, then from the server.
    bulk: Option<[Bulk; 2]>,
    /// Changes whenever any bulk data arrives.
    activity: Arc<watch::Sender<()>>,
}

impl Pair {
    /// Both sides start to write continuously.
    async fn start_bulk(&mut self, activity: Arc<watch::Sender<()>>) {
        let (mut client_send, client_recv) = self.connected.open_bi().await.unwrap();
        // The server learns of the stream from its first byte.
        client_send.write_all(&[0]).await.unwrap();
        let (server_send, mut server_recv) = self.accepted.accept_bi().await.unwrap();
        receive(&mut server_recv).await;
        self.activity = activity.clone();
        self.bulk = Some([
            Bulk::start(
                Role::Client,
                self.connected.clone(),
                client_send,
                server_recv,
                activity.clone(),
            ),
            Bulk::start(
                Role::Server,
                self.accepted.clone(),
                server_send,
                client_recv,
                activity,
            ),
        ]);
    }

    fn bulk(&self) -> &[Bulk; 2] {
        self.bulk.as_ref().expect("no bulk data was started")
    }

    fn states(&self) -> [SenderState; 2] {
        self.bulk().each_ref().map(Bulk::state)
    }

    /// The path returns, possibly for a client at a new address.
    fn restore(&mut self, address: Address) {
        self.proxy.change_address(address);
        self.proxy.restore(self.setup.seed.unwrap_or(0));
    }

    /// Ends a cut and times the first new byte of bulk data in each direction. With `single`
    /// it also times a byte that each side writes when the path returns.
    async fn recover(
        &mut self,
        address: Address,
        clock: Clock,
        limit: Duration,
        single: bool,
    ) -> (Times, Option<Times>) {
        let [to_server, to_client] = self.bulk().each_ref().map(Bulk::next_byte);
        self.restore(address);
        let _ticker = (clock == Clock::Paused).then(ticker);
        let start = time::Instant::now();
        let (to_server, to_client, single) = tokio::join!(
            elapsed(start, limit, to_server),
            elapsed(start, limit, to_client),
            async {
                if single {
                    Some(self.single.exchange(limit).await)
                } else {
                    None
                }
            },
        );
        let bulk = Times {
            to_server,
            to_client,
        };
        (bulk, single)
    }

    /// Both streams end, and every byte has arrived once and in order.
    async fn complete(mut self) {
        let [from_client, from_server] = self.bulk.take().unwrap();
        // Generous, because nothing here is timed and the slowest link needs minutes.
        timeout(Duration::from_secs(7200), async {
            tokio::join!(from_client.complete(), from_server.complete());
        })
        .await
        .expect("the streams did not finish");
        self.close().await;
    }

    /// Leaves nothing behind that would keep a paused runtime busy.
    async fn close(mut self) {
        if let Some(bulk) = self.bulk.take() {
            for direction in bulk {
                direction.writer.abort();
                direction.reader.abort();
            }
        }
        self.client.close(0u32.into(), b"");
        self.server.close(0u32.into(), b"");
        drop(self.proxy);
        tokio::join!(self.client.wait_idle(), self.server.wait_idle());
    }
}

/// Waits until the congestion window blocks both senders of every pair in the same pass, and runs
/// `event` in that pass. A pair that was ready earlier and no longer is only means a longer wait.
async fn when_blocked(pairs: &mut [Pair], activity: &watch::Sender<()>, event: impl Fn(&mut Pair)) {
    let mut activity = activity.subscribe();
    let ready = timeout(START_LIMIT, async {
        loop {
            activity.borrow_and_update();
            // No await between the first check and the last event.
            if pairs
                .iter()
                .flat_map(Pair::states)
                .all(|state| state.blocked_by_congestion())
            {
                pairs.iter_mut().for_each(&event);
                break;
            }
            activity.changed().await.unwrap();
        }
    })
    .await;
    if ready.is_err() {
        let states: Vec<_> = pairs
            .iter()
            .map(|pair| (pair.setup.shape, pair.states()))
            .collect();
        panic!("congestion did not block every sender at once: {states:#?}");
    }
}

/// Cuts every path in the state that `when_blocked` waits for. Both sides then write more if they
/// have credit.
async fn cut_when_blocked(pairs: &mut [Pair], activity: &watch::Sender<()>) {
    when_blocked(pairs, activity, |pair| pair.proxy.cut()).await;
    for direction in pairs.iter().flat_map(Pair::bulk) {
        direction
            .demand
            .send_modify(|demand| demand.backlog += EXTRA);
    }
}

/// One outage on a paused clock.
#[derive(Clone, Copy, Debug)]
struct Outage {
    setup: Setup,
    /// How long traffic runs before the cut is considered.
    warm_up: Duration,
    cut: Duration,
    address: Address,
    /// The largest payload the path carries once it returns.
    max_payload: usize,
    /// How much each side tries to keep written but not yet received. If this is more than the
    /// peer's credit can cover, `run` requires that at least one writer has no credit left at the
    /// cut, which means that it writes nothing until the path returns.
    backlog: u64,
}

impl Outage {
    fn new(setup: Setup, address: Address, cut: Duration) -> Self {
        Self {
            setup,
            warm_up: Duration::ZERO,
            cut,
            address,
            max_payload: usize::MAX,
            backlog: BACKLOG,
        }
    }

    /// A lossy link needs time to reach its usual window. The end of the cut moves through one
    /// probe cycle with the seed.
    fn lossy(setup: Setup, address: Address, seed: u64) -> Self {
        Self {
            warm_up: Duration::from_secs(20),
            ..Self::new(
                setup.seeded(seed),
                address,
                CUT + Duration::from_millis(seed * 61 % 500),
            )
        }
    }

    async fn run(self, limit: Duration, single: bool) -> (Pair, Times, Option<Times>) {
        let mut pair = self.setup.connect().await;
        let activity = pair.activity.clone();
        pair.start_bulk(activity.clone()).await;
        for direction in pair.bulk() {
            direction
                .demand
                .send_modify(|demand| demand.backlog = self.backlog);
        }
        // Not a wait for a condition: the traffic itself has to last this long.
        sleep(self.warm_up).await;
        cut_when_blocked(std::slice::from_mut(&mut pair), &activity).await;
        let written = pair.bulk().each_ref().map(Bulk::written);
        sleep(self.cut).await;
        if self.backlog > STREAM_WINDOW {
            let after = pair.bulk().each_ref().map(Bulk::written);
            assert!(
                written.iter().zip(&after).any(|(before, after)| before == after),
                "both writers still had credit during the cut: {written:?}, then {after:?}, {self:?}"
            );
        }
        pair.proxy.limit_payload(self.max_payload);
        let (bulk, single) = pair
            .recover(self.address, Clock::Paused, limit, single)
            .await;
        println!("{bulk:?} {single:?} after {self:?}");
        (pair, bulk, single)
    }

    /// Both directions must move within `limit`, and then everything must arrive.
    async fn recovers_within(self, limit: Duration) {
        let (pair, times, _) = self.run(OBSERVED, false).await;
        assert!(times.both_within(limit), "{times:?} after {self:?}");
        pair.complete().await;
    }

    async fn misses(self, limit: Duration) -> bool {
        let (pair, times, _) = self.run(limit, false).await;
        pair.close().await;
        !times.both_within(limit)
    }
}

const RTTS_MS: [u64; 2] = [10, 100];

/// The cut lengths end at different points of one 500 ms probe cycle.
async fn full_cuts_recover(address: Address) {
    for rtt in RTTS_MS {
        for phase in [0, 100, 200, 300, 400] {
            let setup = Setup::shipped(Shape::lossless(rtt));
            Outage::new(setup, address, CUT + Duration::from_millis(phase))
                .recovers_within(LIMIT)
                .await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn five_minute_cut_recovers_at_the_same_address() {
    full_cuts_recover(Address::Same).await;
}

#[tokio::test(start_paused = true)]
async fn five_minute_cut_recovers_at_a_new_port() {
    full_cuts_recover(Address::NewPort).await;
}

#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn five_minute_cut_recovers_at_a_new_ip_address() {
    full_cuts_recover(Address::NewIp).await;
}

/// The backlog is more than the peer's credit covers, so at least one writer is waiting for credit
/// when the path is cut and stays blocked throughout. `Outage::run` checks that. Usually both are,
/// but credit that arrived just before the cut can let one write a little more. With the usual
/// backlog a writer is blocked like this only when the peer's credit arrives late.
#[tokio::test(start_paused = true)]
async fn five_minute_cut_recovers_when_the_writers_have_no_credit_left() {
    for rtt in RTTS_MS {
        for &address in ADDRESSES {
            let setup = Setup::shipped(Shape::lossless(rtt));
            Outage {
                backlog: 2 * STREAM_WINDOW,
                ..Outage::new(setup, address, CUT)
            }
            .recovers_within(LIMIT)
            .await;
        }
    }
}

/// Shows that the cuts above prove something, with either backlog. Quinn's own controller sometimes
/// probes just as the path returns, so a cut may recover by luck. Up to one in 20 did, depending on
/// the configuration and the length of the cut. One miss is enough, so each configuration gets up to
/// eight cuts, with different lengths and separate connections, and stops at the first miss.
#[tokio::test(start_paused = true)]
async fn five_minute_cut_stalls_quinns_own_controller() {
    for rtt in RTTS_MS {
        for &address in ADDRESSES {
            for backlog in [BACKLOG, 2 * STREAM_WINDOW] {
                let setup = Setup::shipped(Shape::lossless(rtt)).stock_controller();
                let mut missed = false;
                for extra in (0..80).step_by(10) {
                    let cut = CUT + Duration::from_secs(extra);
                    missed = Outage {
                        backlog,
                        ..Outage::new(setup, address, cut)
                    }
                    .misses(LIMIT)
                    .await;
                    if missed {
                        break;
                    }
                }
                assert!(
                    missed,
                    "every cut recovered: {rtt} ms, {address:?}, backlog {backlog}"
                );
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn five_minute_cut_recovers_on_a_path_with_a_smaller_mtu() {
    for rtt in RTTS_MS {
        for &address in ADDRESSES {
            if address != Address::Same {
                let setup = Setup::shipped(Shape::lossless(rtt));
                Outage {
                    max_payload: 1300,
                    ..Outage::new(setup, address, CUT)
                }
                .recovers_within(LIMIT)
                .await;
            }
        }
    }
}

/// Changes the client's address while bulk data flows, and times a byte that each side writes after
/// the change. The next byte of bulk data would prove nothing, because it may have been sent before.
async fn change_address_while_busy(
    setup: Setup,
    address: Address,
    limit: Duration,
) -> (Pair, Times) {
    let mut pair = setup.connect().await;
    let activity = pair.activity.clone();
    pair.start_bulk(activity.clone()).await;
    // Traffic is steady by then, so Quinn's round-trip estimate no longer includes the first
    // exchanges, which a paused clock without a ticker makes too long.
    when_blocked(std::slice::from_mut(&mut pair), &activity, |pair| {
        pair.proxy.change_address(address);
    })
    .await;
    let _ticker = ticker();
    let times = pair.single.exchange(limit).await;
    (pair, times)
}

#[tokio::test(start_paused = true)]
async fn address_change_alone_does_not_interrupt_either_direction() {
    for rtt in RTTS_MS {
        for &address in ADDRESSES {
            if address != Address::Same {
                let setup = Setup::shipped(Shape::lossless(rtt));
                let (pair, times) = change_address_while_busy(setup, address, OBSERVED).await;
                println!("{times:?} at {rtt} ms, {address:?}");
                assert!(
                    times.both_within(LIMIT),
                    "{times:?} at {rtt} ms, {address:?}"
                );
                pair.complete().await;
            }
        }
    }
}

/// Shows that the test above can fail.
#[tokio::test(start_paused = true)]
async fn address_change_without_migration_stops_both_directions() {
    for rtt in RTTS_MS {
        for &address in ADDRESSES {
            if address != Address::Same {
                let setup = Setup {
                    server_migration: false,
                    ..Setup::shipped(Shape::lossless(rtt))
                };
                let (pair, times) = change_address_while_busy(setup, address, LIMIT).await;
                assert!(times.neither(), "{times:?} at {rtt} ms, {address:?}");
                pair.close().await;
            }
        }
    }
}

/// The server cannot reach the client's new address until the client has sent something from it.
/// Here only the keep-alive does.
#[tokio::test(start_paused = true)]
async fn idle_connection_recovers_when_the_server_writes_first() {
    for rtt in RTTS_MS {
        for &address in ADDRESSES {
            if address != Address::Same {
                let mut pair = Setup::shipped(Shape::lossless(rtt)).connect().await;

                // Recorded in the crate docs. The ticker keeps the keep-alives on time.
                let idle = Duration::from_secs(10);
                let before = pair.connected.stats().udp_tx;
                {
                    let _ticker = ticker();
                    sleep(idle).await;
                }
                let after = pair.connected.stats().udp_tx;
                println!(
                    "idle client, {rtt} ms: {} datagrams, {} bytes in {idle:?}",
                    after.datagrams - before.datagrams,
                    after.bytes - before.bytes,
                );

                pair.proxy.cut();
                sleep(CUT).await;
                pair.restore(address);
                let ticker = ticker();
                let start = time::Instant::now();
                let Single { client, server } = &mut pair.single;
                let recovered = elapsed(start, OBSERVED, async {
                    server.0.write_all(&[1]).await.unwrap();
                    receive(&mut client.1).await;
                    client.0.write_all(&[1]).await.unwrap();
                    receive(&mut server.1).await;
                })
                .await;
                println!("{recovered:?} at {rtt} ms, {address:?}");
                assert!(
                    recovered.is_some_and(|time| time <= LIMIT),
                    "{recovered:?} at {rtt} ms, {address:?}"
                );
                drop(ticker);
                pair.close().await;
            }
        }
    }
}

// Lossy links.

/// The slowest of 3000 cuts in the prototype took 8.7 s, and the slowest of the cuts below 2.7 s.
const RTT500_BOUND: Duration = Duration::from_secs(10);
/// The slowest of 3000 cuts in the prototype took 2.8 s, and the slowest of the cuts below 1.4 s.
const RTT150_BOUND: Duration = Duration::from_secs(4);
/// Not chosen for their results.
const SEEDS: std::ops::RangeInclusive<u64> = 1..=8;

async fn lossy_cuts_recover(shape: Shape, bound: Duration) {
    for &address in ADDRESSES {
        for seed in SEEDS {
            Outage::lossy(Setup::shipped(shape), address, seed)
                .recovers_within(bound)
                .await;
        }
    }
}

/// Shows that the bound separates the two controllers. One cut may recover by luck.
async fn lossy_cuts_stall_quinns_own_controller(shape: Shape, bound: Duration) {
    for &address in ADDRESSES {
        let mut missed = 0;
        for seed in SEEDS {
            let setup = Setup::shipped(shape).stock_controller();
            missed += usize::from(Outage::lossy(setup, address, seed).misses(bound).await);
        }
        assert!(missed > 0, "every cut recovered: {address:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn lossy_rtt150_link_recovers_and_delivers_everything() {
    lossy_cuts_recover(Shape::rtt150(), RTT150_BOUND).await;
}

#[tokio::test(start_paused = true)]
async fn lossy_rtt500_link_recovers_and_delivers_everything() {
    lossy_cuts_recover(Shape::rtt500(), RTT500_BOUND).await;
}

#[tokio::test(start_paused = true)]
async fn lossy_rtt150_link_stalls_quinns_own_controller() {
    lossy_cuts_stall_quinns_own_controller(Shape::rtt150(), RTT150_BOUND).await;
}

#[tokio::test(start_paused = true)]
async fn lossy_rtt500_link_stalls_quinns_own_controller() {
    lossy_cuts_stall_quinns_own_controller(Shape::rtt500(), RTT500_BOUND).await;
}

/// The times of one kind of byte over many cuts.
struct Distribution(Vec<Duration>);

impl fmt::Display for Distribution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut times = self.0.clone();
        times.sort_unstable();
        let slow = times.iter().filter(|time| **time > LIMIT).count();
        write!(
            f,
            "{slow} of {} ({:.1}%) over {LIMIT:?}, median {:.2?}, maximum {:.2?}",
            times.len(),
            100.0 * slow as f64 / times.len() as f64,
            times[times.len() / 2],
            times[times.len() - 1],
        )
    }
}

/// Prints the recovery times that the crate docs quote. It sets no limit on them, and checks only
/// that everything arrives.
#[tokio::test(start_paused = true)]
#[ignore = "a measurement of 600 cuts that takes a minute or more"]
async fn lossy_profile_recovery_times() {
    // Longer than any recovery seen, so that every cut has a time.
    let observed = Duration::from_secs(120);
    for (name, shape) in [("Rtt150", Shape::rtt150()), ("Rtt500", Shape::rtt500())] {
        let (mut bulk, mut single) = (Vec::new(), Vec::new());
        for &address in ADDRESSES {
            for seed in 1..=100 {
                let outage = Outage::lossy(Setup::shipped(shape), address, seed);
                let (pair, first, written) = outage.run(observed, true).await;
                bulk.push(first.slower().unwrap());
                single.push(written.unwrap().slower().unwrap());
                pair.complete().await;
            }
        }
        println!("{name}, first new bulk byte: {}", Distribution(bulk));
        println!(
            "{name}, byte written when the path returns: {}",
            Distribution(single)
        );
    }
}

// The real clock.

/// The acceptance case without a paused clock. Its control stays in the paused tests, because in a
/// single cut Quinn's own controller could recover by luck.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "cuts the path for five minutes of real time"]
async fn real_five_minute_cut_resumes_within_two_seconds() {
    let activity = Arc::new(watch::channel(()).0);
    let mut pairs = Vec::new();
    for rtt in RTTS_MS {
        for &address in ADDRESSES {
            let pair = Setup::shipped(Shape::lossless(rtt)).connect().await;
            pairs.push((rtt, address, pair));
        }
    }
    let (labels, mut pairs): (Vec<_>, Vec<_>) = pairs
        .into_iter()
        .map(|(rtt, address, pair)| ((rtt, address), pair))
        .unzip();
    for pair in &mut pairs {
        pair.start_bulk(activity.clone()).await;
    }
    cut_when_blocked(&mut pairs, &activity).await;
    sleep(CUT).await;

    let mut recoveries = JoinSet::new();
    for ((rtt, address), mut pair) in labels.into_iter().zip(pairs) {
        recoveries.spawn(async move {
            let (times, _) = pair.recover(address, Clock::Real, OBSERVED, false).await;
            println!("{rtt} ms, {address:?}: {times:.3?}");
            assert!(
                times.both_within(LIMIT),
                "{times:?} at {rtt} ms, {address:?}"
            );
            pair.complete().await;
        });
    }
    while let Some(result) = recoveries.join_next().await {
        result.unwrap();
    }
}

// The controller by itself.

const MTU: u16 = 1200;

fn controller() -> Box<dyn Controller> {
    Arc::new(ProbingCubicConfig::default()).build(TokioRuntime.now(), MTU)
}

fn cubic_window() -> u64 {
    Arc::new(CubicConfig::default())
        .build(TokioRuntime.now(), MTU)
        .window()
}

#[tokio::test(start_paused = true)]
async fn window_opens_only_after_acks_have_been_missing() {
    let mut controller = controller();
    for packet in 0..10 {
        time::advance(STALLED - Duration::from_millis(1)).await;
        assert_eq!(controller.window(), cubic_window());
        controller.on_end_acks(TokioRuntime.now(), 0, false, Some(packet));
    }
    time::advance(STALLED - Duration::from_millis(1)).await;
    assert_eq!(controller.window(), cubic_window());
    time::advance(Duration::from_millis(1)).await;
    assert_eq!(controller.window(), u64::MAX);
    controller.on_end_acks(TokioRuntime.now(), 0, false, Some(10));
    assert_eq!(controller.window(), cubic_window());
}

#[tokio::test(start_paused = true)]
async fn each_datagram_closes_the_window_for_the_probe_spacing() {
    let mut controller = controller();
    time::advance(STALLED).await;
    for packet in 0..3 {
        assert_eq!(controller.window(), u64::MAX);
        controller.on_sent(TokioRuntime.now(), MTU.into(), packet);
        assert_eq!(controller.window(), cubic_window());
        time::advance(PROBE_SPACING - Duration::from_millis(1)).await;
        assert_eq!(controller.window(), cubic_window());
        time::advance(Duration::from_millis(1)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_clone_keeps_the_stall_state() {
    let mut controller = controller();
    time::advance(STALLED).await;
    assert_eq!(controller.clone_box().window(), u64::MAX);
    controller.on_sent(TokioRuntime.now(), MTU.into(), 0);
    let clone = controller.clone_box();
    assert_eq!(clone.window(), cubic_window());
    time::advance(PROBE_SPACING).await;
    assert_eq!(clone.window(), u64::MAX);
}
