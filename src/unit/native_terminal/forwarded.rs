//! Forwarded native attachments end to end, from `run_forwarded` and the display-free window
//! over a relay that stands in for the established forward.
use super::negotiation::{
    advertised_attachment_in, advertisement_with_generation, bounded, client_message, placed,
    placed_shade, read_packet, send, server_in, server_message, shows, start_images, text_viewer,
    trigger, write_packet, Carried, Placed, ATTACH_SIZE, BUDGET, SESSION,
};
use super::*;
use interprocess::os::unix::uds_local_socket::Stream;
use prost::Message;
use std::io::Read;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use yinz_ipc::{
    client_server_contract::client_server_contract as wire,
    ipc::{ClientToServerMsg as Client, PixelDimensions, ServerToClientMsg as Server},
};
use yinz_native_terminal::ForwardedWindow;
use yinz_runtime::native_media::PORTABLE_FRAME_MEDIA_MAX_BYTES;
use yinz_test_support::Watched;
use yinz_types::{
    input::{actions::Action, cli_assets::CliAssets},
    pane_size::{Size, SizeInPixels},
    render_negotiation as caps,
    structured_render::{
        FrameBuilder, GraphicsMedium, GraphicsRecord, PaneRect, GRAPHICS_FORMAT_RGBA8,
    },
};

/// One relayed message, in the order the relay forwarded it.
#[derive(Debug, Clone)]
enum Event {
    Up(Client),
    Down(Server),
    /// A render frame: its seq, the bells its sideband rang, its chunk bytes, its inline
    /// residencies and the screen text it left.
    Frame {
        seq: u64,
        bells: usize,
        media: usize,
        inline: usize,
        text: String,
    },
}

/// What the relay saw. Pump threads record a failed invariant in `error` and stop.
#[derive(Default)]
struct Log {
    events: Vec<Event>,
    /// From the attachment advertisement.
    generation: Option<Vec<u8>>,
    opening: Option<Client>,
    offer: Option<caps::Offer>,
    agreement: Option<caps::Agreement>,
    /// Every client message from the offer on, and every server message from the decision
    /// on, carries the advertised generation.
    client_tagged: bool,
    server_tagged: bool,
    highest_frame: u64,
    last_ack: u64,
    /// What the relay's own copy of the frames shows, applied as the consumer applies them.
    view: Option<View>,
    error: Option<String>,
    closed: usize,
}

/// A snapshot of the relay's terminal state, which stays on its pump thread.
#[derive(Default, Clone, Debug)]
struct View {
    text: String,
    placed: Vec<Placed>,
    placed_shade: Vec<u8>,
    /// Each placed image's size, first pixel and whether every pixel equals it.
    images: Vec<(u32, u32, [u8; 4], bool)>,
    sixels: bool,
    /// Each pane's rectangle in the presentation.
    panes: Vec<PaneRect>,
}

impl View {
    fn of(state: &TerminalState, previous: Option<&View>, images_changed: bool) -> Self {
        let images = match previous {
            Some(previous) if !images_changed => previous.images.clone(),
            _ => state
                .graphics()
                .placements()
                .filter_map(|p| state.graphics().image(p.image_id))
                .map(|image| {
                    let first: [u8; 4] = image.pixels[..4].try_into().unwrap();
                    let uniform = image
                        .pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .all(|px| *px == first);
                    (image.width, image.height, first, uniform)
                })
                .collect(),
        };
        Self {
            text: screen_text(state),
            placed: placed(state),
            placed_shade: placed_shade(state),
            images,
            sixels: state.sixels().chunks().next().is_some(),
            panes: state.geometry().panes.clone(),
        }
    }

    /// Whether a placed image is `width`x`height` pixels of `[shade, 72, 13, 255]`.
    fn has_image(&self, shade: u8, width: u32, height: u32) -> bool {
        self.images
            .contains(&(width, height, [shade, 72, 13, 255], true))
    }
}

impl Log {
    fn describe(&self) -> String {
        let recent: Vec<String> = self
            .events
            .iter()
            .rev()
            .take(24)
            .rev()
            .map(|event| match event {
                Event::Frame {
                    seq, bells, media, ..
                } => format!("Frame(seq={seq}, bells={bells}, media={media})"),
                Event::Up(message) => format!("Up({})", short(&format!("{message:?}"))),
                Event::Down(message) => format!("Down({})", short(&format!("{message:?}"))),
            })
            .collect();
        format!(
            "error={:?} frames<={} acked={} closed={} events={}\n{}",
            self.error,
            self.highest_frame,
            self.last_ack,
            self.closed,
            self.events.len(),
            recent.join("\n")
        )
    }

    fn position(&self, from: usize, found: impl Fn(&Event) -> bool) -> Option<usize> {
        self.events[from..]
            .iter()
            .position(found)
            .map(|index| index + from)
    }

    /// The first frame at or after `from` whose screen shows `marker`.
    fn showing(&self, from: usize, marker: &str) -> Option<usize> {
        self.position(
            from,
            |event| matches!(event, Event::Frame { text, .. } if text.contains(marker)),
        )
    }

    fn view(&self) -> &View {
        self.view.as_ref().expect("relayed selection")
    }

    fn shows(&self, marker: &str) -> bool {
        self.view
            .as_ref()
            .is_some_and(|view| view.text.contains(marker))
    }

    /// Whether the consumer acknowledged everything relayed so far.
    fn caught_up(&self) -> bool {
        self.highest_frame > 0 && self.last_ack == self.highest_frame
    }

    fn mouse_actions(&self) -> usize {
        self.events
            .iter()
            .filter(|event| match event {
                Event::Up(Client::PaneMouse(_)) => true,
                Event::Up(
                    Client::Mouse { .. }
                    | Client::Action {
                        action: Action::MouseEvent { .. },
                        ..
                    },
                ) => panic!("negotiated window sent a legacy mouse action"),
                _ => false,
            })
            .count()
    }
}

fn short(text: &str) -> String {
    text.chars().take(160).collect()
}

pub(super) fn screen_text(state: &TerminalState) -> String {
    let size = state.size();
    (0..size.rows)
        .map(|row| {
            (0..size.cols)
                .map(|col| state.screen().cell(row, col).character())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A packet, or `None` once the peer closed the stream.
fn try_read_packet(stream: &mut UnixStream) -> Option<Vec<u8>> {
    let mut prefix = [0; 4];
    stream.read_exact(&mut prefix).ok()?;
    let length = u32::from_le_bytes(prefix) as usize;
    assert!(length <= yinz_ipc::MAX_IPC_FRAME_LEN);
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

fn try_write_packet(stream: &mut UnixStream, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    stream.write_all(&(bytes.len() as u32).to_le_bytes())?;
    stream.write_all(bytes)
}

/// Passes the original packet bytes between a forwarded consumer and a real session, one
/// thread per direction, decoding and checking each one on the way.
struct Relay {
    log: Watched<Log>,
    gate: Watched<Gate>,
    /// The consumer's side, shared with the downstream pump so injected packets stay whole.
    client: Arc<Mutex<UnixStream>>,
    pumps: Vec<JoinHandle<()>>,
}

impl Relay {
    fn start(client: UnixStream, upstream: UnixStream) -> Self {
        let log = Watched::new(Log::default());
        let gate = Watched::new(Gate::default());
        let streams = |stream: &UnixStream| {
            // Pumps block until a peer closes; writes stay bounded.
            stream.set_read_timeout(None).unwrap();
            stream.set_write_timeout(Some(BUDGET)).unwrap();
            (stream.try_clone().unwrap(), stream.try_clone().unwrap())
        };
        let (mut client_reader, client_writer) = streams(&client);
        let client_writer = Arc::new(Mutex::new(client_writer));
        let (mut upstream_reader, mut upstream_writer) = streams(&upstream);
        let up = {
            let log = log.clone();
            std::thread::spawn(move || {
                while let Some(packet) = try_read_packet(&mut client_reader) {
                    if !record(&log, |log| log.up(&packet))
                        || try_write_packet(&mut upstream_writer, &packet).is_err()
                    {
                        break;
                    }
                }
                let _ = upstream_writer.shutdown(Shutdown::Write);
                log.lock().closed += 1;
            })
        };
        let down = {
            let (log, gate, client_writer) = (log.clone(), gate.clone(), client_writer.clone());
            std::thread::spawn(move || {
                let mut state = None;
                Gate::pump(
                    &gate,
                    || try_read_packet(&mut upstream_reader),
                    |packet| {
                        // Record before forwarding, so an ack never precedes its frame here.
                        record(&log, |log| log.down(packet, &mut state))
                            && try_write_packet(&mut client_writer.lock().unwrap(), packet).is_ok()
                    },
                );
                let _ = client_writer.lock().unwrap().shutdown(Shutdown::Write);
                log.lock().closed += 1;
            })
        };
        Self {
            log,
            gate,
            client: client_writer,
            pumps: vec![up, down],
        }
    }

    /// Relay between `client` and a new connection to the fixture's session.
    fn to_session(fixture: &NativeFixture, session: &str, client: UnixStream) -> Self {
        Self::start(client, server_in(fixture, session))
    }

    fn wait<R>(&self, what: &str, found: impl Fn(&Log) -> Option<R>) -> R {
        self.log.wait_until_described(
            what,
            BUDGET,
            |log| {
                if let Some(error) = &log.error {
                    panic!("relay invariant failed: {error}");
                }
                found(log)
            },
            Log::describe,
        )
    }

    fn check(&self) {
        let log = self.log.lock();
        if let Some(error) = &log.error {
            panic!("relay invariant failed: {error}\n{}", log.describe());
        }
    }

    /// End a headless consumer as a session detach does: an Exit with its generation. The
    /// consumer answers ClientExited upstream and closes the forward.
    fn exit_client(&self) {
        let mut exit = wire::ServerToClientMsg::from(Server::Exit {
            exit_reason: yinz_ipc::ipc::ExitReason::NormalDetached,
        });
        exit.attachment_generation = self.log.lock().generation.clone();
        try_write_packet(&mut self.client.lock().unwrap(), &exit.encode_to_vec()).unwrap();
    }

    /// Pausing returns once no packet is being recorded or forwarded; every packet read
    /// after that is held, unrecorded and unforwarded, until the relay resumes.
    fn pause(&self, paused: bool) {
        self.gate.lock().paused = paused;
        if paused {
            self.gate
                .wait_until("the relay to hold its next packet", BUDGET, |gate| {
                    (!gate.forwarding).then_some(())
                });
        }
    }

    /// Wait for both directions to close, then return the final log.
    fn finish(self) -> Log {
        for pump in self.pumps {
            pump.join().unwrap();
        }
        let log = std::mem::take(&mut *self.log.lock());
        if let Some(error) = &log.error {
            panic!("relay invariant failed: {error}\n{}", log.describe());
        }
        log
    }
}

/// The downstream pump's pause gate. Both fields change under one lock, so a pause either
/// precedes the pump's claim on a packet or waits for that packet to finish forwarding.
#[derive(Default)]
struct Gate {
    paused: bool,
    /// The pump has claimed a packet and is recording or forwarding it.
    forwarding: bool,
}

impl Gate {
    fn pump(
        gate: &Watched<Self>,
        mut read: impl FnMut() -> Option<Vec<u8>>,
        mut forward: impl FnMut(&[u8]) -> bool,
    ) {
        while let Some(packet) = read() {
            // A pause during a blocked read must also hold the packet it returns.
            Self::admit(gate);
            let forwarded = forward(&packet);
            gate.lock().forwarding = false;
            if !forwarded {
                break;
            }
        }
    }

    /// Wait while the relay is paused, then claim the gate for one packet.
    fn admit(gate: &Watched<Self>) {
        loop {
            gate.wait_until("the relay to resume", BUDGET * 4, |gate| {
                (!gate.paused).then_some(())
            });
            let mut claim = gate.lock();
            if !claim.paused {
                claim.forwarding = true;
                return;
            }
        }
    }
}

/// Apply `inspect` under the lock; a failure is recorded and stops the pump.
fn record(log: &Watched<Log>, inspect: impl FnOnce(&mut Log) -> Result<(), String>) -> bool {
    let mut log = log.lock();
    if log.error.is_some() {
        return false;
    }
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inspect(&mut log))) {
        Ok(Ok(())) => true,
        Ok(Err(error)) => {
            log.error = Some(error);
            false
        },
        Err(panic) => {
            log.error = Some(
                panic
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| panic.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "relay inspection panicked".into()),
            );
            false
        },
    }
}

impl Log {
    fn up(&mut self, packet: &[u8]) -> Result<(), String> {
        let envelope = wire::ClientToServerMsg::decode(packet).map_err(|e| e.to_string())?;
        let tag = envelope.attachment_generation.clone();
        let message: Client = envelope.try_into().map_err(|e| format!("{e:?}"))?;
        if self.opening.is_none() {
            if !matches!(message, Client::AttachClient { .. }) {
                return Err(format!("forwarded opening was {message:?}"));
            }
            self.opening = Some(message.clone());
        }
        if let Client::NativeRenderRequest(caps::Request::Offer(offer)) = &message {
            self.client_tagged = true;
            self.offer = Some(offer.clone());
        }
        if self.client_tagged && (tag.is_none() || tag != self.generation) {
            return Err(format!(
                "client message without its generation: {message:?}"
            ));
        }
        if let Client::RenderFrameAck { seq } = message {
            // Acks are tagged, strictly increasing and never name a frame not yet relayed.
            if seq <= self.last_ack || seq > self.highest_frame {
                return Err(format!(
                    "ack {seq} after ack {} with frames up to {}",
                    self.last_ack, self.highest_frame
                ));
            }
            self.last_ack = seq;
        }
        self.events.push(Event::Up(message));
        Ok(())
    }

    fn down(&mut self, packet: &[u8], state: &mut Option<TerminalState>) -> Result<(), String> {
        use wire::server_to_client_msg::Message as Wire;
        let envelope = wire::ServerToClientMsg::decode(packet).map_err(|e| e.to_string())?;
        let tag = envelope.attachment_generation.clone();
        if let Some(Wire::Connected(connected)) = &envelope.message
            && connected.native_render_revision == Some(caps::REVISION)
        {
            let generation = connected.attachment_generation.clone();
            if generation.as_ref().is_none_or(|g| g.len() != 16) {
                return Err(format!("advertised generation {generation:?}"));
            }
            self.generation = generation;
        }
        let message: Server = envelope.try_into().map_err(|e| format!("{e:?}"))?;
        if matches!(message, Server::NativeRenderResult(_)) {
            self.server_tagged = true;
        }
        if self.server_tagged && (tag.is_none() || tag != self.generation) {
            return Err(format!(
                "server message without the generation: {}",
                short(&format!("{message:?}"))
            ));
        }
        match message {
            Server::NativeRenderResult(caps::Decision::Selected(agreement)) => {
                if agreement.media & caps::SHARED != 0 {
                    return Err("a forwarded agreement selected shared media".into());
                }
                let Some(Client::AttachClient { cli_assets, .. }) = &self.opening else {
                    return Err("selection before the opening".into());
                };
                let size = cli_assets.terminal_window_size;
                let mut selected = TerminalState::new(size.rows, size.cols);
                selected.negotiate(agreement.clone(), None);
                self.view = Some(View::of(&selected, None, true));
                *state = Some(selected);
                self.agreement = Some(agreement.clone());
                self.events.push(Event::Down(Server::NativeRenderResult(
                    caps::Decision::Selected(agreement),
                )));
            },
            Server::RenderFrame { frame } => {
                // Panics on any residency naming a server-local file.
                let carried = Carried::of(&frame);
                let media = carried.chunk_bytes();
                if media > PORTABLE_FRAME_MEDIA_MAX_BYTES {
                    return Err(format!("frame {} carried {media} chunk bytes", carried.seq));
                }
                if carried.seq <= self.highest_frame {
                    return Err(format!(
                        "frame {} after {}",
                        carried.seq, self.highest_frame
                    ));
                }
                let state = state.as_mut().ok_or("frame before selection")?;
                let stamp = state.graphics_stamp();
                state
                    .apply_frame(&frame)
                    .map_err(|e| format!("relay apply frame {}: {e:#}", carried.seq))?;
                self.highest_frame = carried.seq;
                let view = View::of(state, self.view.as_ref(), stamp != state.graphics_stamp());
                let text = view.text.clone();
                self.view = Some(view);
                self.events.push(Event::Frame {
                    seq: carried.seq,
                    bells: state.take_bells(),
                    media,
                    inline: carried.inline,
                    text,
                });
            },
            message => self.events.push(Event::Down(message)),
        }
        Ok(())
    }
}

/// Paths for a consumer in this test process.
fn paths() -> Arc<yinz_runtime::RuntimePaths> {
    Arc::new(yinz_runtime::RuntimePaths::from_process().unwrap())
}

/// Start a headless `run_forwarded` consumer on one end of a new pair; the other end is
/// the forward's far side.
fn headless_consumer(
    args: yinz_cli::args::TerminalArgs,
) -> (JoinHandle<anyhow::Result<()>>, UnixStream) {
    let (local, far) = UnixStream::pair().unwrap();
    let consumer = std::thread::spawn(move || {
        yinz_native_terminal::run_forwarded(
            paths(),
            yinz_cli::args::TerminalArgs {
                headless: true,
                ..args
            },
            yinz_cli::args::CliArgs {
                config: Some("/missing/local-config".into()),
                layout: Some("/missing/local-layout".into()),
                ..Default::default()
            },
            Stream::from(local).into(),
            Some("test-forward".into()),
            SESSION.into(),
            &yinz_types::data::SessionConnection {
                tab_position: Some(yinz_types::internal_ids::TabNumber::new(1)),
                ..Default::default()
            },
        )
    });
    (consumer, far)
}

/// The opening a forwarded consumer sends: terminal assets only, with no local config,
/// layout or working directory. Only a `window` keeps its source on a switch and answers session
/// requests. A headless consumer does neither.
fn assert_forwarded_opening(opening: &Client, size: Size, window: bool) {
    let Client::AttachClient {
        cli_assets,
        tab_number_to_focus,
        ..
    } = opening
    else {
        panic!("unexpected opening {opening:?}")
    };
    assert_eq!(
        *tab_number_to_focus,
        Some(yinz_types::internal_ids::TabNumber::new(1))
    );
    let expected = CliAssets {
        supports_open_url: true,
        supports_pixel_motion: true,
        over_ssh: Some(true),
        terminal_window_size: size,
        host_terminal_env: yinz_runtime::host_terminal_env::host_terminal_env_with_overrides(
            &Default::default(),
        ),
        timezone: yinz_runtime::client_time::capture_timezone(),
        retains_source_on_switch: window,
        defer_cli_switch: !window,
        supports_session_requests: window,
        supports_session_management: window,
        supports_bookmark_manager: window,
        supports_remote_session_listing: window,
        supports_reserved_local_bookmark: window,
        ..Default::default()
    };
    assert_eq!(*cli_assets, expected);
}

/// A revision 1 portable offer: chunked and inline media, no proof and no shared media.
fn assert_portable_offer(offer: &caps::Offer, extra_features: u32) {
    assert!(offer.proof.is_none(), "{offer:?}");
    assert_eq!(offer.media & caps::SHARED, 0, "{offer:?}");
    assert_eq!(
        offer.media & (caps::INLINE | caps::CHUNKED),
        caps::INLINE | caps::CHUNKED
    );
    let mut expected = caps::Offer::reader(None);
    expected.features |= extra_features;
    assert_eq!(offer, &expected);
}

// A1/A2: a scripted forwarded server negotiates portable rendering, then sends frames the
// consumer must refuse.

const GENERATION: [u8; 16] = *b"forward-hostile!";

fn tagged(message: Server) -> Vec<u8> {
    let mut envelope = wire::ServerToClientMsg::from(message);
    envelope.attachment_generation = Some(GENERATION.to_vec());
    envelope.encode_to_vec()
}

/// A full repaint whose only image names `path` as a server-local shared file.
fn shared_file_frame(path: &Path, rgba: &[u8]) -> Vec<u8> {
    let mut frame = FrameBuilder::new(80, 24, 1);
    frame.set_full_repaint(true);
    frame.extend_graphics(&[GraphicsRecord::Residency {
        id: 7,
        width: 2,
        height: 2,
        format: GRAPHICS_FORMAT_RGBA8,
        medium: GraphicsMedium::SharedFile,
        byte_len: rgba.len() as u32,
        data: path.as_os_str().as_encoded_bytes().to_vec(),
    }]);
    frame.finish()
}

/// Open a headless forwarded consumer against a scripted server and take its offer.
fn scripted_forward(record: &Path) -> (JoinHandle<anyhow::Result<()>>, UnixStream, caps::Offer) {
    let (consumer, far) = headless_consumer(yinz_cli::args::TerminalArgs {
        session_name: Some(SESSION.into()),
        working_directory: Some("/missing/remote-cwd".into()),
        record: Some(record.to_owned()),
        rows: Some(24),
        cols: Some(80),
        ..Default::default()
    });
    let mut far = bounded(far);
    assert_forwarded_opening(
        &client_message(&read_packet(&mut far)),
        Size { rows: 24, cols: 80 },
        false,
    );
    write_packet(
        &mut far,
        &advertisement_with_generation(Some(caps::REVISION), Some(GENERATION.to_vec())),
    );
    let request = read_packet(&mut far);
    assert_eq!(
        wire::ClientToServerMsg::decode(request.as_slice())
            .unwrap()
            .attachment_generation
            .as_deref(),
        Some(GENERATION.as_slice())
    );
    let Client::NativeRenderRequest(caps::Request::Offer(offer)) = client_message(&request) else {
        panic!("expected a revision 1 offer")
    };
    assert_portable_offer(&offer, 0);
    (consumer, far, offer)
}

/// Writes a packet that follows one the consumer may already have refused. A refusing
/// consumer closes the forward, possibly before this write, so a closed peer is expected
/// here; `refused` still checks that nothing was acknowledged.
fn write_after_refusal(stream: &mut UnixStream, bytes: &[u8]) {
    if let Err(error) = try_write_packet(stream, bytes) {
        assert!(
            matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
            ),
            "writing after a refusable packet: {error}"
        );
    }
}

/// The consumer's error, after it closed the forward without acknowledging any frame.
fn refused(consumer: JoinHandle<anyhow::Result<()>>, mut far: UnixStream) -> String {
    let error = consumer.join().unwrap().unwrap_err();
    while let Some(packet) = try_read_packet(&mut far) {
        let message = client_message(&packet);
        assert!(
            !matches!(message, Client::RenderFrameAck { .. }),
            "acknowledged a refused frame"
        );
    }
    format!("{error:#}")
}

#[test]
fn a_forward_can_close_before_the_follow_up_frame_arrives() {
    let (mut writer, reader) = UnixStream::pair().unwrap();
    drop(reader);
    write_after_refusal(&mut writer, b"late frame");
}

#[test]
fn a_blocked_read_leaves_the_relay_free_to_pause() {
    let gate = Watched::new(Gate::default());
    let mut packets = [vec![1], vec![2]].into_iter();
    let mut sent = Vec::new();
    Gate::pump(
        &gate,
        || {
            assert!(
                !gate.lock().forwarding,
                "a pause would block on an idle reader"
            );
            packets.next()
        },
        |packet| {
            assert!(
                gate.lock().forwarding,
                "a pause could return before the write"
            );
            sent.extend_from_slice(packet);
            false // Simulate a closed downstream socket.
        },
    );
    assert_eq!(sent, [1]);
    assert!(!gate.lock().forwarding);
}

#[test]
fn forwarded_portable_negotiation_refuses_hostile_frames() {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("hostile.frames");
    // A regular file the legacy shared-media reader accepts: inside the temp directory,
    // with exactly the RGBA bytes the residency declares.
    let rgba = [200, 100, 50, 255].repeat(4);
    let local = tempfile::NamedTempFile::new_in(std::env::temp_dir()).unwrap();
    fs::write(local.path(), &rgba).unwrap();
    let frame = shared_file_frame(local.path(), &rgba);
    // The oracle is sensitive: outside a live agreement the same frame reads the file.
    let mut legacy = TerminalState::new(24, 80);
    legacy.apply_frame(&frame).unwrap();
    assert_eq!(legacy.graphics().image(7).unwrap().pixels, rgba);

    // (a) A portable agreement, then a frame naming the client-local file.
    let (consumer, mut far, offer) = scripted_forward(&record);
    let agreement = offer.select(None).unwrap();
    assert_eq!(agreement.media & caps::SHARED, 0);
    write_packet(
        &mut far,
        &tagged(Server::NativeRenderResult(caps::Decision::Selected(
            agreement,
        ))),
    );
    write_packet(
        &mut far,
        &tagged(Server::RenderFrame {
            frame: frame.clone(),
        }),
    );
    let error = refused(consumer, far);
    assert!(error.contains("shared media was not agreed"), "{error}");
    assert!(!record.try_exists().unwrap(), "recorded a refused frame");
    assert_eq!(fs::read(local.path()).unwrap(), rgba);

    // (b) An agreement claiming shared media with a fabricated proof the offer never made.
    let (consumer, mut far, offer) = scripted_forward(&record);
    let mut claimed = offer.select(None).unwrap();
    claimed.media |= caps::SHARED;
    claimed.proof_response = vec![7; 32];
    write_packet(
        &mut far,
        &tagged(Server::NativeRenderResult(caps::Decision::Selected(
            claimed,
        ))),
    );
    // The consumer refuses the agreement itself and may close the forward before the
    // frame arrives.
    write_after_refusal(
        &mut far,
        &tagged(Server::RenderFrame {
            frame: frame.clone(),
        }),
    );
    let error = refused(consumer, far);
    assert!(
        error.contains("selected unoffered native capabilities"),
        "{error}"
    );
    assert!(!record.try_exists().unwrap());

    // (c) A frame before any selection.
    let (consumer, mut far, _) = scripted_forward(&record);
    write_packet(&mut far, &tagged(Server::RenderFrame { frame }));
    let error = refused(consumer, far);
    assert!(
        error.contains("native frame arrived before selection"),
        "{error}"
    );
    assert!(!record.try_exists().unwrap());
}

// A3 (headless), A5 and A6: run_forwarded through the relay to a real session.

#[test]
fn forwarded_headless_renders_kitty_and_sixel_with_portable_media() {
    let fixture = start_images("scene");
    let _text = text_viewer(&fixture);
    let capture = fixture.fixture.path().join("forwarded-scene.frames");
    let (consumer, far) = headless_consumer(yinz_cli::args::TerminalArgs {
        session_name: Some(SESSION.into()),
        record: Some(capture.clone()),
        ..Default::default()
    });
    let relay = Relay::to_session(&fixture, SESSION, far);
    relay.wait("the first forwarded frame", |log| {
        (log.highest_frame > 0).then_some(())
    });
    {
        let log = relay.log.lock();
        assert_forwarded_opening(log.opening.as_ref().unwrap(), ATTACH_SIZE, false);
        assert_portable_offer(log.offer.as_ref().unwrap(), 0);
    }
    trigger(&fixture, "scene-1");
    relay.wait("the Kitty image and Sixel", |log| {
        (log.caught_up() && log.shows("SCENE-SENT")).then_some(())
    });
    assert_eq!(relay.log.lock().view().placed.len(), 1);
    trigger(&fixture, "scene-2");
    let (placement, count) = relay.wait("the replaced Kitty raster", |log| {
        let view = log.view();
        (log.caught_up() && log.shows("SCENE-REPLACED")).then(|| {
            assert_eq!(view.placed_shade, [2], "one placement, the new raster");
            assert!(view.sixels);
            assert!(view.has_image(2, 32, 32));
            (view.placed.clone(), view.placed.len())
        })
    });
    relay.exit_client();
    consumer.join().unwrap().unwrap();
    let log = relay.finish();
    assert!(log.events.iter().any(|event| matches!(
        event,
        Event::Frame { inline, .. } if *inline > 0
    )));
    // The consumer's own recording replays the same scene with shared media disabled.
    let mut replay = Recording {
        state: Some(TerminalState::new(ATTACH_SIZE.rows, ATTACH_SIZE.cols)),
        ..Default::default()
    };
    replay.state.as_mut().unwrap().set_shared_media(false);
    replay.read(&capture);
    let state = replay.state.unwrap();
    assert!(shows(&state, "SCENE-REPLACED"));
    assert_eq!(placed_shade(&state), [2]);
    assert_eq!(placed(&state), placement);
    assert_eq!(state.graphics().placements().count(), count);
    assert!(state.sixels().chunks().next().is_some());
}

/// A session running forward.py, with notification and clipboard-read policy pinned.
const FORWARD: &str = "forwarded";

fn start_forward() -> NativeFixture {
    let fixture = NativeFixture::new();
    let path = fixture.fixture.path();
    let script = path.join("forward.py");
    fs::write(&script, include_str!("forward.py")).unwrap();
    fs::write(
        &fixture.config,
        format!(
            "{}pane_frames false\nhost_notification_protocol \"osc9\"\n\
             dangerously_enable_paste_buffer_read true\n",
            native_config(NATIVE_PADDING)
        ),
    )
    .unwrap();
    fs::write(
        &fixture.layout,
        format!(
            "layout {{ pane command={:?} {{ args \"{}\"; }}; }}",
            yinz_test_support::python_executable(),
            script.display()
        ),
    )
    .unwrap();
    let capture = path.join("create.frames");
    fixture.capture_until(
        FORWARD,
        &mut fixture.headless_terminal(FORWARD, true, &capture),
        &capture,
        "the forward fixture",
        |recording| recording.grid_and_marker("READY").is_some(),
    );
    fixture
}

/// Hand forward.py its `n`th command.
fn command(fixture: &NativeFixture, n: usize, command: &str) {
    let dir = fixture.fixture.path();
    let staged = dir.join(format!(".cmd-{n}"));
    fs::write(&staged, command).unwrap();
    fs::rename(staged, dir.join(format!("cmd-{n}"))).unwrap();
}

/// The index of the first event at or after `from` matching `found`, or a panic naming it.
fn index(log: &Log, from: usize, what: &str, found: impl Fn(&Event) -> bool) -> usize {
    log.position(from, found)
        .unwrap_or_else(|| panic!("no {what} after event {from}\n{}", log.describe()))
}

/// Whether the notification the effects command emits has been relayed since event `from`.
fn notified(log: &Log, from: usize) -> bool {
    log.position(from, |event| {
        matches!(event, Event::Down(Server::DesktopNotification { .. }))
    })
    .is_some()
}

/// Bell, notification and clipboard write each arrive exactly once after event `from`. The
/// bell rides in a frame and the clipboard write is sent while the screen processes the
/// pane's output, so each arrives no later than the frame showing the marker the pane
/// printed after it. A notification first passes the screen's notification policy, which
/// can hold it for a policy decision, so it can trail later output: only its single, exact
/// arrival is asserted.
fn assert_ordered_effects(log: &Log, from: usize, n: usize) {
    let bell = index(
        log,
        from,
        "bell",
        |event| matches!(event, Event::Frame { bells, .. } if *bells > 0),
    );
    let note = index(
        log,
        from,
        "notification",
        |event| matches!(event, Event::Down(Server::DesktopNotification { content }) if content == "\x1b]9;forwarded-note\x07"),
    );
    let copied = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        b"forwarded-copy",
    );
    let copy = index(
        log,
        from,
        "clipboard update",
        |event| matches!(event, Event::Down(Server::ClipboardUpdate { content }) if content.contains(&copied)),
    );
    let marker = |name: &str| {
        log.showing(from, &format!("{name}-{n}"))
            .unwrap_or_else(|| panic!("no {name}-{n} frame\n{}", log.describe()))
    };
    let (bell_marker, note_marker, copy_marker) = (marker("BELL"), marker("NOTE"), marker("COPY"));
    // `from` is the event count before the command, so the notification can be event `from`
    // itself when the screen relays it before anything else.
    assert!(
        bell <= bell_marker
            && note >= from
            && copy <= copy_marker
            && bell_marker <= note_marker
            && note_marker <= copy_marker,
        "{bell} {bell_marker} {note} {note_marker} {copy} {copy_marker}\n{}",
        log.describe()
    );
    // Exactly one of each.
    let count =
        |found: &dyn Fn(&Event) -> bool| log.events[from..].iter().filter(|e| found(e)).count();
    assert_eq!(
        count(&|e| matches!(e, Event::Down(Server::DesktopNotification { .. }))),
        1
    );
    assert_eq!(
        count(&|e| matches!(e, Event::Down(Server::ClipboardUpdate { .. }))),
        1
    );
    let bells: usize = log.events[from..]
        .iter()
        .map(|e| match e {
            Event::Frame { bells, .. } => *bells,
            _ => 0,
        })
        .sum();
    assert_eq!(bells, 1);
}

#[test]
fn forwarded_headless_receives_effects_in_order() {
    let fixture = start_forward();
    let capture = fixture.fixture.path().join("effects.frames");
    let (consumer, far) = headless_consumer(yinz_cli::args::TerminalArgs {
        session_name: Some(FORWARD.into()),
        record: Some(capture),
        ..Default::default()
    });
    let relay = Relay::to_session(&fixture, FORWARD, far);
    let from = relay.wait("the fixture through the forward", |log| {
        log.shows("READY").then_some(log.events.len())
    });
    command(&fixture, 1, "effects");
    relay.wait("the effects and their markers", |log| {
        (log.caught_up() && log.shows("COPY-1") && notified(log, from)).then_some(())
    });
    relay.exit_client();
    consumer.join().unwrap().unwrap();
    let log = relay.finish();
    assert_ordered_effects(&log, from, 1);
}

// A3 (resize), A4 and A5 through the display-free window.

/// A native text-profile reader that never sends input, so it never becomes the session's
/// host-query target. Its pixel reports make the server's cached host geometry differ from
/// the window's own, so a pane reply that matches the window can only be its forwarded
/// answer, never the server's fallback after a dropped or late reply.
struct Decoy {
    writer: Arc<Mutex<UnixStream>>,
    reader: JoinHandle<()>,
}

impl Decoy {
    fn attach(fixture: &NativeFixture, session: &str) -> Self {
        let (mut stream, _) = advertised_attachment_in(fixture, session, ATTACH_SIZE);
        let mut text = caps::Offer::reader(None);
        text.features = 0;
        send(
            &mut stream,
            Client::NativeRenderRequest(caps::Request::Offer(text)),
        );
        stream.set_read_timeout(None).unwrap();
        let writer = Arc::new(Mutex::new(stream.try_clone().unwrap()));
        let reader = {
            let writer = writer.clone();
            std::thread::spawn(move || {
                while let Some(packet) = try_read_packet(&mut stream) {
                    if let Server::RenderFrame { frame } = server_message(&packet) {
                        let seq = decode(&frame).unwrap().header().seq;
                        if try_write_packet(
                            &mut writer.lock().unwrap(),
                            &wire::ClientToServerMsg::try_from(Client::RenderFrameAck { seq })
                                .unwrap()
                                .encode_to_vec(),
                        )
                        .is_err()
                        {
                            break;
                        }
                    }
                }
            })
        };
        Self { writer, reader }
    }

    fn report(&self, cell: (usize, usize), area: (usize, usize)) {
        send(
            &mut self.writer.lock().unwrap(),
            Client::TerminalPixelDimensions {
                pixel_dimensions: PixelDimensions {
                    character_cell_size: Some(SizeInPixels {
                        width: cell.0,
                        height: cell.1,
                    }),
                    text_area_size: Some(SizeInPixels {
                        width: area.0,
                        height: area.1,
                    }),
                    text_area_grid_size: None,
                },
            },
        );
    }

    fn finish(self) {
        let _ = self.writer.lock().unwrap().shutdown(Shutdown::Both);
        self.reader.join().unwrap();
    }
}

/// Pump the window until `done` holds for the relay log and the window, failing early on a
/// broken relay invariant. The window keeps answering host queries while it waits.
fn until(
    window: &mut ForwardedWindow,
    relay: &Relay,
    what: &str,
    done: impl Fn(&Log, &ForwardedWindow) -> bool,
) {
    window
        .pump_until(what, BUDGET, |window| {
            relay.check();
            done(&relay.log.lock(), window)
        })
        .unwrap_or_else(|error| {
            panic!(
                "{error:#}\nrelay: {}\nscreen:\n{}",
                relay.log.lock().describe(),
                screen_text(window.state())
            )
        });
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The forwarded query for `query` at or after event `from` and the window's reply to it,
/// with the same token.
fn forwarded_reply(log: &Log, from: usize, query: &[u8]) -> (usize, Vec<u8>) {
    let (at, token) = log.events[from..]
        .iter()
        .enumerate()
        .find_map(|(i, event)| match event {
            Event::Down(Server::ForwardQueryToHost {
                token, query_bytes, ..
            }) if query_bytes.as_slice() == query => Some((i + from, *token)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no forwarded {query:?}\n{}", log.describe()));
    log.events[at..]
        .iter()
        .enumerate()
        .find_map(|(i, event)| match event {
            Event::Up(Client::ForwardedReplyFromHost {
                token: replied,
                reply_bytes,
            }) if *replied == token => Some((i + at, reply_bytes.clone())),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no reply for token {token}\n{}", log.describe()))
}

/// forward.py's numbered markers on screen, as (sequence, text).
fn markers(window: &ForwardedWindow) -> Vec<(u32, String)> {
    screen_text(window.state())
        .lines()
        .filter_map(|line| {
            let (sequence, text) = line.trim().split_once(':')?;
            (sequence.len() == 4).then_some(())?;
            Some((sequence.parse().ok()?, text.trim_end().to_owned()))
        })
        .collect()
}

fn latest(window: &ForwardedWindow) -> u32 {
    markers(window)
        .iter()
        .map(|(sequence, _)| *sequence)
        .max()
        .unwrap_or(0)
}

/// Wait for a marker `text` numbered after `seen`, then remember its number.
fn fresh(window: &mut ForwardedWindow, relay: &Relay, seen: &mut u32, text: &str) {
    let after = *seen;
    until(window, relay, text, |_, w| {
        markers(w)
            .iter()
            .any(|(sequence, shown)| *sequence > after && shown == text)
    });
    *seen = markers(window)
        .iter()
        .filter(|(sequence, shown)| *sequence > after && shown == text)
        .map(|(sequence, _)| *sequence)
        .min()
        .unwrap();
}

#[test]
fn forwarded_window_round_trips_input_host_replies_resize_and_effects() {
    let fixture = start_forward();
    let (local, far) = UnixStream::pair().unwrap();
    let relay = Relay::to_session(&fixture, FORWARD, far);
    let opening = Size { rows: 24, cols: 80 };
    let mut window = ForwardedWindow::start(
        yinz_cli::args::CliArgs {
            config: Some(fixture.config.clone()),
            config_dir: Some(fixture.config_dir.clone()),
            data_dir: Some(fixture.fixture.path().join("data")),
            ..Default::default()
        },
        yinz_cli::args::TerminalArgs {
            session_name: Some(FORWARD.into()),
            rows: Some(opening.rows as u16),
            cols: Some(opening.cols as u16),
            ..Default::default()
        },
        Stream::from(local).into(),
        Some("test-forward".into()),
        FORWARD.into(),
        &yinz_types::data::SessionConnection {
            tab_position: Some(yinz_types::internal_ids::TabNumber::new(1)),
            ..Default::default()
        },
    )
    .unwrap();
    let (cell_w, cell_h) = window.cell();
    let size_marker = |grid: Size, cell: (usize, usize)| {
        format!(
            "SIZE-{}x{}-{}x{}",
            grid.rows,
            grid.cols,
            grid.cols * cell.0,
            grid.rows * cell.1
        )
    };

    // The first frame publishes the window's geometry, as a measured window does, before
    // any input, and the pane takes the window's grid and cell.
    until(
        &mut window,
        &relay,
        "the window's first geometry",
        |log, w| {
            w.shows(&size_marker(opening, (cell_w, cell_h)))
                && w.reported_grid() == Some(opening)
                && log.caught_up()
        },
    );
    // A remote session can have panes for the apps of this computer.
    let apps = if cfg!(target_os = "linux") {
        caps::PANE_HEADERS | caps::APP_PANES | caps::LOCKED_MODE | caps::APP_KEYS
    } else {
        0
    };
    {
        let log = relay.log.lock();
        assert_forwarded_opening(log.opening.as_ref().unwrap(), opening, true);
        assert_portable_offer(
            log.offer.as_ref().unwrap(),
            apps | caps::CTRL_WHEEL_TEXT_SIZE
                | caps::PANE_GRIDS
                | caps::COMPACT_TAB_BAR
                | caps::PANE_TEXT_SCALES
                | caps::PANE_TITLES
                | caps::TALL_TABS
                | caps::NAVIGATION
                | caps::INPUT_ACKS,
        );
        let first = log
            .position(0, |e| matches!(e, Event::Frame { .. }))
            .unwrap();
        let reported = index(&log, first, "pixel dimensions", |e| {
            matches!(
                e,
                Event::Up(Client::TerminalPixelDimensions { pixel_dimensions })
                    if pixel_dimensions.character_cell_size
                        == Some(SizeInPixels { width: cell_w, height: cell_h })
                        && pixel_dimensions.text_area_grid_size == Some(opening)
            )
        });
        assert!(
            log.events[..reported].iter().all(|e| !matches!(
                e,
                Event::Up(
                    Client::Key { .. }
                        | Client::Text(_)
                        | Client::Paste(_)
                        | Client::HostTerminalFocusChanged { .. }
                        | Client::PaneMouse(_)
                        | Client::Mouse { .. }
                        | Client::Action { .. }
                )
            )),
            "input before the window's geometry\n{}",
            log.describe()
        );
    }

    // Each input must produce a marker numbered after everything already on screen.
    let mut seen = latest(&window);
    // Keyboard first: the window becomes the session's last active client, the target of
    // every forwarded host query.
    window.key("a").unwrap();
    fresh(&mut window, &relay, &mut seen, "KEY-61");
    for focused in [false, true] {
        let from = relay.log.lock().events.len();
        window.focus(focused).unwrap();
        fresh(
            &mut window,
            &relay,
            &mut seen,
            if focused { "FOCUS-IN" } else { "FOCUS-OUT" },
        );
        let log = relay.log.lock();
        index(
            &log,
            from,
            "focus change",
            |e| matches!(e, Event::Up(Client::HostTerminalFocusChanged { focused: f }) if *f == focused),
        );
    }
    window.paste("clip").unwrap();
    fresh(&mut window, &relay, &mut seen, "PASTE-clip");
    {
        let log = relay.log.lock();
        let paste = index(
            &log,
            0,
            "paste",
            |e| matches!(e, Event::Up(Client::Paste(text)) if text == "clip"),
        );
        let frame = index(&log, 0, "frame", |e| matches!(e, Event::Frame { .. }));
        assert!(frame < paste);
    }

    // Mouse reporting through the forward reaches the pane.
    let reported = relay.log.lock().mouse_actions();
    window.pointer(18, 40).unwrap();
    window.left_button(true).unwrap();
    window.left_button(false).unwrap();
    fresh(&mut window, &relay, &mut seen, "MOUSE-0-19-41");
    // The press can be painted before the release crosses the relay.
    fresh(&mut window, &relay, &mut seen, "MOUSE-UP-0-19-41");
    assert!(relay.log.lock().mouse_actions() >= reported + 2);

    // A client mouse_mode change toggles mouse reporting off: a drag selects locally.
    fixture.action(FORWARD, &["reconfigure", "--kdl", "mouse_mode false"]);
    until(&mut window, &relay, "mouse mode off", |log, w| {
        !w.mouse_mode()
            && log
                .events
                .iter()
                .any(|e| matches!(e, Event::Down(Server::SetMouseMode { enabled: false })))
    });
    let reported = relay.log.lock().mouse_actions();
    let (row, col) = window.find("KEY-61").unwrap();
    window.pointer(row, col).unwrap();
    window.left_button(true).unwrap();
    window.pointer(row, col + 5).unwrap();
    window.left_button(false).unwrap();
    assert_eq!(window.selection_text().as_deref(), Some("KEY-61"));
    fixture.action(FORWARD, &["reconfigure", "--kdl", "mouse_mode true"]);
    until(&mut window, &relay, "mouse mode on", |log, w| {
        w.mouse_mode()
            && log
                .events
                .iter()
                .any(|e| matches!(e, Event::Down(Server::SetMouseMode { enabled: true })))
    });
    assert_eq!(
        relay.log.lock().mouse_actions(),
        reported,
        "a local selection reached the pane"
    );
    window.pointer(19, 42).unwrap();
    window.left_button(true).unwrap();
    window.left_button(false).unwrap();
    fresh(&mut window, &relay, &mut seen, "MOUSE-0-20-43");
    fresh(&mut window, &relay, &mut seen, "MOUSE-UP-0-20-43");
    let mouse: Vec<_> = markers(&window)
        .into_iter()
        .map(|(_, text)| text)
        .filter(|text| text.starts_with("MOUSE-"))
        .collect();
    assert_eq!(
        mouse,
        [
            "MOUSE-0-19-41",
            "MOUSE-UP-0-19-41",
            "MOUSE-0-20-43",
            "MOUSE-UP-0-20-43"
        ],
        "only the two clicks should reach the pane"
    );

    // The decoy makes the server's cached cell and text area differ from the window's.
    let decoy = Decoy::attach(&fixture, FORWARD);
    let decoy_cell = (cell_w + 3, cell_h + 5);
    let decoy_area = (opening.cols * cell_w + 7, opening.rows * cell_h + 11);
    decoy.report(decoy_cell, decoy_area);
    let mut n = 0;
    let mut next = |fixture: &NativeFixture, what: &str| {
        n += 1;
        command(fixture, n, what);
        n
    };
    // The pane's winsize shows the decoy's cell: the cache now holds it.
    let decoy_size = size_marker(opening, decoy_cell);
    let cached_from = {
        until(
            &mut window,
            &relay,
            "the decoy's cell in the pane",
            |_, w| w.shows(&decoy_size),
        );
        relay.log.lock().events.len()
    };
    // Each probe follows the decoy's latest report, observed in the pane at `cached_from`.
    let probe = |window: &mut ForwardedWindow,
                 n: usize,
                 cached_from: usize,
                 cache: ((usize, usize), (usize, usize))| {
        let from = relay.log.lock().events.len();
        until(window, &relay, "the host replies", |_, w| {
            w.shows(&format!("REPLY14-{n}-"))
        });
        let log = relay.log.lock();
        // No window geometry report replaced the decoy's cached values meanwhile.
        assert!(
            log.events[cached_from..]
                .iter()
                .all(|e| !matches!(e, Event::Up(Client::TerminalPixelDimensions { .. }))),
            "the window reported geometry after the decoy\n{}",
            log.describe()
        );
        for (query, label, cached) in [
            (
                &b"\x1b[16t"[..],
                "REPLY16",
                format!("\x1b[6;{};{}t", cache.0 .1, cache.0 .0),
            ),
            (
                &b"\x1b[14t"[..],
                "REPLY14",
                format!("\x1b[4;{};{}t", cache.1 .1, cache.1 .0),
            ),
        ] {
            let expected = window.host_reply(query);
            assert!(!expected.is_empty());
            assert_ne!(expected, cached.as_bytes(), "the oracle cannot tell");
            let (_, reply) = forwarded_reply(&log, from, query);
            assert_eq!(reply, expected);
            assert!(
                window.shows(&format!("{label}-{n}-{}", hex(&expected))),
                "{label}: the pane did not get the window's reply {expected:?}"
            );
        }
    };
    let reply = next(&fixture, "reply");
    probe(&mut window, reply, cached_from, (decoy_cell, decoy_area));
    assert_eq!(
        window.host_reply(b"\x1b[14t"),
        format!(
            "\x1b[4;{};{}t",
            opening.rows * cell_h,
            opening.cols * cell_w
        )
        .into_bytes()
    );

    // A forwarded clipboard read gets no local clipboard contents.
    let secret = "forward-secret";
    window.set_clipboard(secret);
    let clip = next(&fixture, "clip");
    until(&mut window, &relay, "the clipboard read", |_, w| {
        w.shows(&format!("CLIP-{clip}"))
    });
    {
        let log = relay.log.lock();
        let at = index(&log, 0, "clipboard query", |e| {
            matches!(e, Event::Down(Server::ForwardQueryToHost { query_bytes, .. })
                if query_bytes.windows(4).any(|w| w == b"]52;"))
        });
        let Event::Down(Server::ForwardQueryToHost { query_bytes, .. }) = &log.events[at] else {
            unreachable!()
        };
        let (_, reply) = forwarded_reply(&log, at, &query_bytes.clone());
        assert!(reply.is_empty(), "{reply:?}");
        let shown = window.row_with(&format!("CLIP-{clip}")).unwrap();
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, secret);
        for leaked in [hex(secret.as_bytes()), hex(encoded.as_bytes())] {
            assert!(!shown.contains(&leaked[..16]), "{shown}");
        }
    }

    // Kitty and Sixel through the forward, with scrolling markers reset below the scene.
    let parked = next(&fixture, "park");
    until(&mut window, &relay, "the parked markers", |_, w| {
        w.shows(&format!("PARKED-{parked}"))
    });
    let scene = next(&fixture, "scene");
    let scene_marker = format!("SCENE-{scene}");
    until(&mut window, &relay, "the scene", |_, w| {
        w.shows(&scene_marker)
            && w.state().graphics().placements().count() == 1
            && w.state().sixels().chunks().next().is_some()
    });

    // Pixel dimensions can reach the PTY before the grid resize. Exercise that
    // SIGWINCH at the old grid explicitly, while the scene is already visible.
    let pixel_only_cell = (decoy_cell.0 + 1, decoy_cell.1 + 1);
    decoy.report(pixel_only_cell, decoy_area);
    let pixel_only_size = size_marker(opening, pixel_only_cell);
    until(&mut window, &relay, "a pixel-only resize", |_, w| {
        w.shows(&pixel_only_size)
    });
    let (scene_row, _) = window.find(&scene_marker).unwrap_or_else(|| {
        panic!(
            "{scene_marker} disappeared after {pixel_only_size}\n{}",
            screen_text(window.state())
        )
    });
    let anchored = placed(window.state());
    assert_eq!(anchored.len(), 1, "{anchored:?}");

    // A smaller surface: new geometry, then fresh content at the new grid.
    let resized = Size { rows: 20, cols: 70 };
    let from = relay.log.lock().events.len();
    window.resize(resized).unwrap();
    let resized_marker = size_marker(resized, (cell_w, cell_h));
    until(
        &mut window,
        &relay,
        "the scene in the resized pane",
        |_, w| {
            let grid = w.state().size();
            grid.rows == resized.rows
                && grid.cols == resized.cols
                && w.shows(&resized_marker)
                && w.shows(&scene_marker)
        },
    );
    {
        let log = relay.log.lock();
        let pixels = index(&log, from, "resized pixel dimensions", |e| {
            matches!(e, Event::Up(Client::TerminalPixelDimensions { pixel_dimensions })
                if pixel_dimensions.text_area_grid_size == Some(resized))
        });
        let resize = index(
            &log,
            from,
            "terminal resize",
            |e| matches!(e, Event::Up(Client::TerminalResize { new_size }) if *new_size == resized),
        );
        assert!(pixels < resize);
    }
    assert_eq!(window.reported_grid(), Some(resized));
    // The fixture fills the last row, so the shrink moves rows from the top into scrollback. The image
    // moves with the text beside it and stays owned by its pane, and frames after the resize
    // still apply.
    let shift = opening.rows - resized.rows;
    assert_eq!(window.find(&scene_marker).unwrap().0 + shift, scene_row);
    let ((x, y), source, pane) = anchored[0];
    let anchored = vec![((x, y - shift as u16), source, pane)];
    assert_eq!(placed(window.state()), anchored);
    assert!(window.state().sixels().chunks().next().is_some());
    let decoy_area = (resized.cols * cell_w + 5, resized.rows * cell_h + 9);
    decoy.report(decoy_cell, decoy_area);
    let decoy_size = size_marker(resized, decoy_cell);
    until(
        &mut window,
        &relay,
        "the decoy's cell after resize",
        |_, w| w.shows(&decoy_size),
    );
    let cached_from = relay.log.lock().events.len();
    let reply = next(&fixture, "reply");
    probe(&mut window, reply, cached_from, (decoy_cell, decoy_area));
    assert_eq!(
        window.host_reply(b"\x1b[14t"),
        format!(
            "\x1b[4;{};{}t",
            resized.rows * cell_h,
            resized.cols * cell_w
        )
        .into_bytes()
    );

    // Effects: the bell frame and the notification apply, and the clipboard write lands.
    let from = relay.log.lock().events.len();
    let effects = next(&fixture, "effects");
    until(&mut window, &relay, "the effects", |log, w| {
        w.shows(&format!("COPY-{effects}"))
            && w.clipboard().as_deref() == Some("forwarded-copy")
            && notified(log, from)
    });
    // Fresh output after the notification shows the window applied everything before it.
    let after = next(&fixture, "park");
    until(&mut window, &relay, "output after the effects", |log, w| {
        w.shows(&format!("PARKED-{after}")) && log.caught_up()
    });
    assert_ordered_effects(&relay.log.lock(), from, effects);
    assert_eq!(placed(window.state()), anchored);

    decoy.finish();
    drop(window);
    let log = relay.finish();
    assert!(log
        .events
        .iter()
        .any(|e| matches!(e, Event::Up(Client::ClientExited))));
}

// A7: two forwarded clients are independent.

#[test]
fn forwarded_clients_keep_geometry_acks_and_media_apart_while_one_stalls() {
    let fixture = start_images("ordered");
    let _text = text_viewer(&fixture);
    let consumer = |rows: u16, cols: u16| {
        let (consumer, far) = headless_consumer(yinz_cli::args::TerminalArgs {
            session_name: Some(SESSION.into()),
            rows: Some(rows),
            cols: Some(cols),
            ..Default::default()
        });
        (consumer, Relay::to_session(&fixture, SESSION, far))
    };
    let (small, a) = consumer(30, 100);
    let (large, b) = consumer(50, 140);
    // The larger viewer can attach first. Its first frames then show the session at the text
    // viewer's size, until the smaller viewer shrinks it, so wait for that size on both.
    for relay in [&a, &b] {
        relay.wait("the pane at the smaller viewer's size", |log| {
            (log.caught_up()
                && matches!(log.view().panes[..], [pane] if pane.cols <= 100 && pane.rows <= 30))
            .then_some(())
        });
    }
    let generation = |relay: &Relay| relay.log.lock().generation.clone().unwrap();
    assert_ne!(generation(&a), generation(&b));
    let pane = |relay: &Relay| {
        let log = relay.log.lock();
        let pane = log.view().panes[0];
        (pane.x, pane.y)
    };
    let (ax, ay) = pane(&a);
    assert_eq!(pane(&b), (ax + 20, ay + 10), "the larger view is centered");

    b.pause(true);
    // A frame forwarded just before the pause may still be awaiting its ack; once caught
    // up, nothing more reaches B until it resumes.
    let (stalled, acked) = b.wait("the paused consumer to ack what it was sent", |log| {
        log.caught_up().then_some((log.highest_frame, log.last_ack))
    });
    let images = |log: &Log| {
        let view = log.view();
        view.has_image(1, 256, 256)
            && view.has_image(2, 2048, 2048)
            && view.has_image(3, 2048, 2048)
    };
    for n in 1..=3 {
        trigger(&fixture, &format!("image-{n}"));
        a.wait("the unstalled consumer's image", |log| {
            (log.caught_up() && log.shows(&format!("SENT-{n:03}"))).then_some(())
        });
    }
    // Text is not held behind chunks: the images can complete after their markers.
    a.wait("the unstalled consumer's images", |log| {
        (log.caught_up() && images(log)).then_some(())
    });
    assert_eq!(b.log.lock().highest_frame, stalled);
    assert_eq!(b.log.lock().last_ack, acked);
    b.pause(false);
    b.wait("the stalled consumer's images", |log| {
        (log.caught_up() && log.shows("SENT-003") && images(log)).then_some(())
    });
    for relay in [&a, &b] {
        let log = relay.log.lock();
        let shown: Vec<_> = (1..=3)
            .filter_map(|n| log.showing(0, &format!("SENT-{n:03}")))
            .collect();
        assert!(shown.is_sorted(), "{shown:?}");
        // The first image fills the stalled consumer's window, so what the pane showed between
        // that frame and the resume reaches it only as the final content.
        if std::ptr::eq(relay, &a) {
            assert_eq!(shown.len(), 3, "the unstalled consumer missed a marker");
        }
    }
    a.exit_client();
    b.exit_client();
    small.join().unwrap().unwrap();
    large.join().unwrap().unwrap();
    a.finish();
    b.finish();
}
