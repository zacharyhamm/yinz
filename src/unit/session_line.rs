//! A stand-in for the connections between a session and everyone who comes to it, also the far end
//! of a tunnel. It writes down what the session gets to hear of the keyboard, and can become slow.
use prost::Message;
use std::{
    fs,
    io::{Read, Write},
    net::Shutdown,
    os::unix::net::{UnixListener, UnixStream},
    path::Path,
    sync::mpsc,
    time::{Duration, Instant},
};
use yinz_ipc::{
    client_server_contract::client_server_contract::ClientToServerMsg as Envelope,
    ipc::ClientToServerMsg,
};
use yinz_test_support::Watched;

/// What the user typed, as far as the session knows: the names of keys, and text.
#[derive(Clone)]
pub(super) struct SessionLine {
    typed: Watched<Vec<String>>,
    /// How long everything takes in each direction.
    latency: Watched<Duration>,
}

impl SessionLine {
    /// Take the place of the session's socket.
    pub(super) fn before(socket: &Path, hidden: &Path) -> Self {
        fs::rename(socket, hidden).unwrap();
        let listener = UnixListener::bind(socket).unwrap();
        let line = Self {
            typed: Watched::new(Vec::new()),
            latency: Watched::new(Duration::ZERO),
        };
        let (this, hidden) = (line.clone(), hidden.to_owned());
        // It ends with the test's process, after the session.
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let (client, session) = (client.unwrap(), UnixStream::connect(&hidden));
                let Ok(session) = session else {
                    // The session is gone.
                    continue;
                };
                let ends = (client.try_clone().unwrap(), session.try_clone().unwrap());
                let mut packets = Packets::default();
                let typed = this.clone();
                this.carry(client, session, move |bytes| {
                    packets.feed(bytes, |message| typed.take(message));
                });
                this.carry(ends.1, ends.0, |_| {});
            }
        });
        line
    }

    fn take(&self, message: ClientToServerMsg) {
        let typed = match message {
            ClientToServerMsg::Key { key, .. } => key.to_string(),
            ClientToServerMsg::Text(text) => format!("text {text}"),
            ClientToServerMsg::Paste(text) => format!("paste {text}"),
            _ => return,
        };
        self.typed.lock().push(typed);
    }

    /// What was typed since the last call.
    pub(super) fn typed(&self) -> Vec<String> {
        std::mem::take(&mut *self.typed.lock())
    }

    /// Everything takes this long in each direction from now on. A new connection would time out.
    pub(super) fn slow_down(&self, latency: Duration) {
        *self.latency.lock() = latency;
    }

    /// Bring every byte from one end to the other, in order.
    fn carry(
        &self,
        mut from: UnixStream,
        mut to: UnixStream,
        mut look: impl FnMut(&[u8]) + Send + 'static,
    ) {
        let (sender, queue) = mpsc::channel::<(Instant, Vec<u8>)>();
        let latency = self.latency.clone();
        std::thread::spawn(move || {
            let mut bytes = vec![0; 64 * 1024];
            while let Ok(length @ 1..) = from.read(&mut bytes) {
                look(&bytes[..length]);
                let due = Instant::now() + *latency.lock();
                if sender.send((due, bytes[..length].to_vec())).is_err() {
                    return;
                }
            }
        });
        std::thread::spawn(move || {
            for (due, bytes) in queue {
                // The time on the way is what this connection is for.
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                if to.write_all(&bytes).is_err() {
                    break;
                }
            }
            let _ = to.shutdown(Shutdown::Write);
        });
    }
}

/// The packets in a stream, each after its length.
#[derive(Default)]
struct Packets(Vec<u8>);

impl Packets {
    fn feed(&mut self, bytes: &[u8], mut take: impl FnMut(ClientToServerMsg)) {
        self.0.extend(bytes);
        while let Some((length, rest)) = self.0.split_first_chunk() {
            let length = u32::from_le_bytes(*length) as usize;
            let Some(packet) = rest.get(..length) else {
                return;
            };
            let message = Envelope::decode(packet).expect("a packet for the session");
            if let Ok(message) = message.try_into() {
                take(message);
            }
            self.0.drain(..4 + length);
        }
    }
}
