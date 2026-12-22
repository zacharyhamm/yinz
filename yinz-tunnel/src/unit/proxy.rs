//! A UDP proxy that shapes and cuts the path between two endpoints and can change the client's
//! address, and a ticker that keeps a paused clock accurate.

use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    net::UdpSocket,
    sync::mpsc,
    task::{JoinHandle, JoinSet},
    time::{self, sleep, sleep_until},
};

/// A link's behavior in each direction.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Shape {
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
    pub(crate) fn lossless(rtt_ms: u64) -> Self {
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
    pub(crate) fn rtt150() -> Self {
        Self {
            one_way_delay: Duration::from_millis(75),
            loss_per_mille: 10,
            bytes_per_second: 512_000 / 8,
            header: 42,
            queue: Queue::Datagrams(100),
        }
    }

    /// `Rtt500` in docs/REMOTE_SESSIONS.md.
    pub(crate) fn rtt500() -> Self {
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
pub(crate) struct Rng(pub(crate) u64);

impl Rng {
    pub(crate) fn next(&mut self) -> u64 {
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
pub(crate) enum Address {
    Same,
    /// Quinn treats this as a NAT rebinding and clones the congestion controller.
    NewPort,
    /// Quinn starts again with a new controller, window and round-trip estimate. Only Linux accepts
    /// any 127.0.0.0/8 address without setup; macOS needs an alias.
    #[cfg(target_os = "linux")]
    NewIp,
}

pub(crate) const ADDRESSES: &[Address] = &[
    Address::Same,
    Address::NewPort,
    #[cfg(target_os = "linux")]
    Address::NewIp,
];

pub(crate) struct Proxy {
    path: Arc<Mutex<Path>>,
    front: Arc<UdpSocket>,
    _tasks: JoinSet<()>,
    upstream_reader: AbortOnDrop,
}

pub(crate) struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(crate) fn bind(ip: Ipv4Addr) -> std::net::UdpSocket {
    let socket = std::net::UdpSocket::bind((ip, 0)).unwrap();
    socket.set_nonblocking(true).unwrap();
    socket
}

fn proxy_socket(ip: Ipv4Addr) -> Arc<UdpSocket> {
    Arc::new(UdpSocket::from_std(bind(ip)).unwrap())
}

impl Proxy {
    pub(crate) fn new(server: SocketAddr, shape: Shape, seed: u64) -> Self {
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

    pub(crate) fn address(&self) -> SocketAddr {
        self.front.local_addr().unwrap()
    }

    /// Drops everything in both directions, including what is already on the link.
    pub(crate) fn cut(&self) {
        self.path.lock().unwrap().cut = true;
    }

    pub(crate) fn restore(&self, seed: u64) {
        let mut path = self.path.lock().unwrap();
        path.cut = false;
        path.seed_loss(seed);
    }

    /// Moves the client to a new address. The old one stops working.
    pub(crate) fn change_address(&mut self, address: Address) {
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

    pub(crate) fn limit_payload(&self, max: usize) {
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
pub(crate) fn ticker() -> AbortOnDrop {
    AbortOnDrop(tokio::spawn(async {
        loop {
            sleep(Duration::from_millis(1)).await;
        }
    }))
}
