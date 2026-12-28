use super::*;
use prost::Message;
use std::{
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    sync::Arc,
};
use yinz_ipc::{
    client_server_contract::client_server_contract as wire,
    ipc::{ClientToServerMsg as Client, ExitReason, PixelDimensions, ServerToClientMsg as Server},
};
use yinz_runtime::native_media::{
    MediaRoot, PORTABLE_FRAME_MEDIA_MAX_BYTES, PORTABLE_FRAME_MEDIA_START_BYTES,
};
use yinz_types::{
    input::cli_assets::CliAssets,
    pane_size::{Size, SizeInPixels},
    render_negotiation as caps,
    structured_render::{GraphicsMedium, GraphicsRecord},
};

pub(super) const SESSION: &str = "native-media";
pub(super) const BUDGET: Duration = Duration::from_secs(25);

pub(super) fn bounded(stream: UnixStream) -> UnixStream {
    stream.set_read_timeout(Some(BUDGET)).unwrap();
    stream.set_write_timeout(Some(BUDGET)).unwrap();
    stream
}

pub(super) fn read_packet(stream: &mut UnixStream) -> Vec<u8> {
    let mut prefix = [0; 4];
    stream
        .read_exact(&mut prefix)
        .expect("read IPC packet length");
    let length = u32::from_le_bytes(prefix) as usize;
    assert!(length <= yinz_ipc::MAX_IPC_FRAME_LEN);
    let mut bytes = vec![0; length];
    stream
        .read_exact(&mut bytes)
        .expect("read complete IPC packet");
    bytes
}

pub(super) fn write_packet(stream: &mut UnixStream, bytes: &[u8]) {
    stream
        .write_all(&(bytes.len() as u32).to_le_bytes())
        .unwrap();
    stream.write_all(bytes).unwrap();
}

pub(super) fn client_message(bytes: &[u8]) -> Client {
    wire::ClientToServerMsg::decode(bytes)
        .unwrap()
        .try_into()
        .unwrap()
}
pub(super) fn server_message(bytes: &[u8]) -> Server {
    wire::ServerToClientMsg::decode(bytes)
        .unwrap()
        .try_into()
        .unwrap()
}
pub(super) fn send(stream: &mut UnixStream, msg: Client) {
    write_packet(
        stream,
        &wire::ClientToServerMsg::try_from(msg)
            .unwrap()
            .encode_to_vec(),
    );
}

fn start_server(image_count: u8) -> NativeFixture {
    start_images(&image_count.to_string())
}

pub(super) fn start_images(mode: &str) -> NativeFixture {
    start_images_in(mode, |pane| format!("layout {{ {pane}; }}"))
}

/// Start the fixture with `count` images of `side` pixels square, for `show` to place. A pane
/// that shows images is redrawn whole, so it is small here: several such frames fit in a
/// viewer's frame window.
fn start_pool(count: usize, side: u32) -> NativeFixture {
    start_images_in(&format!("pool:{count}x{side}"), |pane| {
        format!(
            "layout {{ pane size=8 split_direction=\"vertical\" {{ {}; pane command=\"cat\"; }}; \
             pane command=\"cat\"; }}",
            pane.replacen("pane", "pane size=40", 1)
        )
    })
}

/// Start a session whose layout is `layout` of the pane that runs `images.py` in `mode`.
fn start_images_in(mode: &str, layout: impl FnOnce(&str) -> String) -> NativeFixture {
    let fixture = NativeFixture::new();
    let path = fixture.fixture.path();
    let script = path.join("images.py");
    fs::write(&script, include_str!("images.py")).unwrap();
    fs::write(
        &fixture.layout,
        layout(&format!(
            "pane command={:?} {{ args \"{}\" \"{mode}\"; }}",
            yinz_test_support::python_executable(),
            script.display()
        )),
    )
    .unwrap();
    let capture = path.join("create.frames");
    fixture.capture_until(
        SESSION,
        &mut fixture.headless_terminal(SESSION, true, &capture),
        &capture,
        "initial native repaint",
        |recording| {
            recording
                .frames
                .first()
                .is_some_and(FrameHeader::full_repaint)
        },
    );
    fixture
}

pub(super) fn server(fixture: &NativeFixture) -> UnixStream {
    server_in(fixture, SESSION)
}

pub(super) fn server_in(fixture: &NativeFixture, session: &str) -> UnixStream {
    bounded(
        UnixStream::connect(
            fixture
                .fixture
                .socket_dir()
                .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
                .join(session),
        )
        .unwrap(),
    )
}

fn attach(fixture: &NativeFixture) -> UnixStream {
    advertised_attachment(fixture).0
}

/// The terminal size every attachment here reports unless a test sizes it.
pub(super) const ATTACH_SIZE: Size = Size {
    rows: 40,
    cols: 120,
};

fn advertised_attachment(fixture: &NativeFixture) -> (UnixStream, Vec<u8>) {
    advertised_attachment_in(fixture, SESSION, ATTACH_SIZE)
}

pub(super) fn advertised_attachment_in(
    fixture: &NativeFixture,
    session: &str,
    size: Size,
) -> (UnixStream, Vec<u8>) {
    advertised_attachment_over(server_in(fixture, session), size)
}

/// `advertised_attachment_in` on a connection to the server that is already open.
fn advertised_attachment_over(stream: UnixStream, size: Size) -> (UnixStream, Vec<u8>) {
    advertised_attachment_with_assets(
        stream,
        CliAssets {
            terminal_window_size: size,
            ..Default::default()
        },
    )
}

fn advertised_attachment_with_assets(
    mut stream: UnixStream,
    cli_assets: CliAssets,
) -> (UnixStream, Vec<u8>) {
    send(
        &mut stream,
        Client::AttachClient {
            cli_assets,
            tab_number_to_focus: None,
            pane_to_focus: None,
        },
    );
    loop {
        let packet = read_packet(&mut stream);
        match server_message(&packet) {
            Server::Connected {
                native_render_revision,
                ..
            } => {
                assert_eq!(native_render_revision, Some(1));
                let envelope = wire::ServerToClientMsg::decode(packet.as_slice()).unwrap();
                let Some(wire::server_to_client_msg::Message::Connected(connected)) =
                    envelope.message
                else {
                    unreachable!()
                };
                let owner = connected.attachment_generation.unwrap();
                assert_eq!(owner.len(), 16);
                return (stream, owner);
            },
            Server::RenderFrame { .. } | Server::NativeRenderResult(_) => {
                panic!("native output before attachment advertisement")
            },
            _ => {},
        }
    }
}

pub(super) fn text_viewer(fixture: &NativeFixture) -> UnixStream {
    text_viewer_in(fixture, SESSION)
}

/// A native text-profile reader (no graphics) that reports an 8x16 cell, which becomes the
/// session's cell size, and waits for the pane fixture to see it. It is not an ANSI client.
pub(super) fn text_viewer_in(fixture: &NativeFixture, session: &str) -> UnixStream {
    let mut stream = advertised_attachment_in(fixture, session, ATTACH_SIZE).0;
    let mut text = caps::Offer::reader(None);
    text.features = 0;
    send(
        &mut stream,
        Client::NativeRenderRequest(caps::Request::Offer(text)),
    );
    send(
        &mut stream,
        Client::TerminalPixelDimensions {
            pixel_dimensions: PixelDimensions {
                character_cell_size: Some(SizeInPixels {
                    width: 8,
                    height: 16,
                }),
                ..Default::default()
            },
        },
    );
    wait_text(&mut stream, "PIXELS-READY");
    stream
}

fn wait_text(stream: &mut UnixStream, marker: &str) {
    let deadline = Instant::now() + BUDGET;
    let mut state = TerminalState::new(40, 120);
    loop {
        assert!(
            Instant::now() < deadline,
            "text viewer did not receive {marker}"
        );
        if let Server::RenderFrame { frame } = server_message(&read_packet(stream)) {
            assert!(decode(&frame).unwrap().graphics().is_empty());
            let seq = state.apply_frame(&frame).unwrap().seq;
            send(stream, Client::RenderFrameAck { seq });
            if (0..state.size().rows).any(|r| {
                (0..state.size().cols)
                    .map(|c| state.screen().cell(r, c).character())
                    .collect::<String>()
                    .contains(marker)
            }) {
                return;
            }
        }
    }
}

// Inspect and pass the original packet bytes in both directions. The first full frame is
// consumed independently of the prefix that the barrier will hold.
fn exchange(
    client: &mut UnixStream,
    server: &mut UnixStream,
    shared: bool,
) -> (TerminalState, Vec<u8>) {
    let opening = read_packet(client);
    let Client::AttachClient {
        cli_assets,
        tab_number_to_focus,
        pane_to_focus,
    } = client_message(&opening)
    else {
        panic!("unexpected opening")
    };
    if !shared {
        assert_eq!(
            tab_number_to_focus,
            Some(yinz_types::internal_ids::TabNumber::new(1))
        );
        assert_eq!(pane_to_focus, None);
        let expected = CliAssets {
            defer_cli_switch: true,
            supports_open_url: true,
            over_ssh: Some(true),
            terminal_window_size: Size {
                rows: 40,
                cols: 120,
            },
            host_terminal_env: yinz_runtime::host_terminal_env::host_terminal_env_with_overrides(
                &Default::default(),
            ),
            timezone: yinz_runtime::client_time::capture_timezone(),
            ..Default::default()
        };
        assert_eq!(cli_assets, expected);
    }
    write_packet(server, &opening);
    loop {
        let packet = read_packet(server);
        write_packet(client, &packet);
        if matches!(
            server_message(&packet),
            Server::Connected {
                native_render_revision: Some(1),
                ..
            }
        ) {
            break;
        }
    }
    let request = read_packet(client);
    let generation = wire::ClientToServerMsg::decode(request.as_slice())
        .unwrap()
        .attachment_generation
        .unwrap();
    assert_eq!(generation.len(), 16);
    let Client::NativeRenderRequest(caps::Request::Offer(offer)) = client_message(&request) else {
        panic!("expected revision 1 offer")
    };
    assert_eq!(offer.proof.is_some(), shared);
    assert_eq!(offer.media & caps::SHARED != 0, shared);
    assert_eq!(
        offer.features & (caps::SHIFTS | caps::SCROLL),
        caps::SHIFTS | caps::SCROLL
    );
    write_packet(server, &request);
    let mut state = TerminalState::new(40, 120);
    let mut selected = false;
    loop {
        let packet = read_packet(server);
        let message = server_message(&packet);
        if matches!(
            message,
            Server::NativeRenderResult(_) | Server::RenderFrame { .. }
        ) {
            assert_eq!(
                wire::ServerToClientMsg::decode(packet.as_slice())
                    .unwrap()
                    .attachment_generation
                    .as_ref(),
                Some(&generation)
            );
        }
        write_packet(client, &packet);
        match message {
            Server::NativeRenderResult(caps::Decision::Selected(a)) => {
                assert_eq!(a.media & caps::SHARED != 0, shared);
                let root = offer.proof.as_ref().map(|proof| {
                    let root = MediaRoot::open(Path::new(&proof.root)).unwrap();
                    // The live client may unlink the probe as soon as it gets this decision.
                    Arc::new(root)
                });
                state.negotiate(a, root);
                selected = true;
            },
            Server::RenderFrame { frame } => {
                assert!(selected);
                assert!(decode(&frame).unwrap().header().full_repaint());
                let seq = state.apply_frame(&frame).unwrap().seq;
                forward_ack(client, server, seq, &generation);
                return (state, generation);
            },
            _ => {},
        }
    }
}

fn forward_ack(client: &mut UnixStream, server: &mut UnixStream, expected: u64, generation: &[u8]) {
    let packet = read_packet(client);
    assert_eq!(
        wire::ClientToServerMsg::decode(packet.as_slice())
            .unwrap()
            .attachment_generation
            .as_deref(),
        Some(generation)
    );
    assert_eq!(
        client_message(&packet),
        Client::RenderFrameAck { seq: expected }
    );
    write_packet(server, &packet);
}

pub(super) fn trigger(fixture: &NativeFixture, name: &str) {
    fs::write(fixture.fixture.path().join(name), []).unwrap();
}

/// Ask the pool fixture for update `n`: place `images` instead of those it shows, then print
/// `shown(n)`. The rename makes the request appear whole.
fn show(fixture: &NativeFixture, n: usize, images: impl IntoIterator<Item = usize>) {
    let path = fixture.fixture.path();
    let staging = path.join("show.tmp");
    let images: Vec<_> = images.into_iter().map(|image| image.to_string()).collect();
    fs::write(&staging, images.join(" ")).unwrap();
    fs::rename(staging, path.join(format!("show-{n}"))).unwrap();
}

fn shown(n: usize) -> String {
    format!("SHOWN-{n:03}")
}

/// `show`, then wait for the text viewer to see it.
fn show_and_wait(
    fixture: &NativeFixture,
    text: &mut UnixStream,
    n: usize,
    images: impl IntoIterator<Item = usize>,
) {
    show(fixture, n, images);
    wait_text(text, &shown(n));
}

/// Places nothing.
const NO_IMAGES: [usize; 0] = [];

pub(super) fn refusal() {
    const IMAGES: usize = 8;
    let fixture = start_pool(2 * IMAGES, 256);
    let mut text = text_viewer(&fixture);
    // Keeps the tab rendering while native viewers, this text one included, are behind.
    let ansi = AnsiViewer::attach(&fixture);
    let proxy = tempfile::tempdir_in("/tmp").unwrap();
    let dir = proxy
        .path()
        .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR);
    fs::create_dir(&dir).unwrap();
    let listener = UnixListener::bind(dir.join(SESSION)).unwrap();
    let record = fixture.fixture.path().join("held.frames");
    let (mut child, mut client) = attach_probed(
        fixture
            .terminal(SESSION, false, &record)
            .env("YINZ_SOCKET_DIR", proxy.path())
            .arg("--headless"),
        &listener,
        |request| {
            let mut upstream = server(&fixture);
            write_packet(&mut upstream, request);
            let mut reply = Vec::new();
            loop {
                let packet = read_packet(&mut upstream);
                let answered = matches!(server_message(&packet), Server::Connected { .. });
                reply.push(packet);
                if answered {
                    return reply;
                }
            }
        },
    );
    let mut upstream = server(&fixture);
    let (mut state, generation) = exchange(&mut client, &mut upstream, true);
    // Forward and acknowledge the work that follows the attachment, so the held frames start
    // from an open window.
    show(&fixture, 1, NO_IMAGES);
    while !shows(&state, &shown(1)) {
        let packet = read_packet(&mut upstream);
        write_packet(&mut client, &packet);
        if let Server::RenderFrame { frame } = server_message(&packet) {
            let seq = state.apply_frame(&frame).unwrap().seq;
            forward_ack(&mut client, &mut upstream, seq, &generation);
        }
    }
    let mut held = Vec::new();
    let mut leases = std::collections::BTreeMap::new();
    let mut colors = std::collections::HashMap::new();
    // Two small frames, each holding several leases, leave the window open.
    for (n, images) in [(2, 1..=IMAGES), (3, IMAGES + 1..=2 * IMAGES)] {
        let held_images = *images.end();
        show(&fixture, n, images);
        while leases.len() < held_images {
            let packet = read_packet(&mut upstream);
            if let Server::RenderFrame { frame } = server_message(&packet) {
                let view = decode(&frame).unwrap();
                for record in view.graphics() {
                    if let GraphicsRecord::Residency {
                        id,
                        medium,
                        data,
                        byte_len,
                        ..
                    } = record
                    {
                        assert_eq!(medium, GraphicsMedium::SharedFile);
                        assert_eq!(byte_len, 256 * 1024);
                        let path = PathBuf::from(String::from_utf8(data).unwrap());
                        colors.insert(id, fs::read(&path).unwrap()[0]);
                        leases.insert(id, (view.header().seq, path));
                    }
                }
            }
            held.push(packet);
        }
    }
    let mut shades: Vec<_> = colors.values().copied().collect();
    shades.sort_unstable();
    assert!(
        shades.iter().copied().eq(1..=2 * IMAGES as u8),
        "{shades:?}"
    );
    // Seal with a frame that is too large on its own.
    seal_with_oversized_presentation(&mut upstream, &generation);
    let (terminal, reason) = loop {
        let packet = read_packet(&mut upstream);
        if let Server::Exit {
            exit_reason: ExitReason::Error(reason),
        } = server_message(&packet)
        {
            break (packet, reason);
        }
        held.push(packet);
    };
    assert!(
        reason.contains("send queue limit of 67108864 bytes"),
        "{reason}"
    );
    assert_eq!(upstream.read(&mut [0]).unwrap(), 0, "expected writer EOF");
    assert!(leases.values().all(|(_, path)| path.is_file()));
    show_and_wait(&fixture, &mut text, 4, NO_IMAGES);
    for packet in held {
        write_packet(&mut client, &packet);
        if let Server::RenderFrame { frame } = server_message(&packet) {
            let applied = state.apply_frame(&frame).unwrap();
            let covered: Vec<_> = leases
                .iter()
                .filter(|(_, (seq, _))| *seq == applied.seq)
                .collect();
            let ack = read_packet(&mut client);
            assert_eq!(
                client_message(&ack),
                Client::RenderFrameAck { seq: applied.seq }
            );
            for (&id, (_, path)) in covered.iter().copied() {
                assert!(
                    path.exists(),
                    "file disappeared before forwarding consuming ACK"
                );
                let image = state.graphics().image(id).unwrap();
                assert_eq!((image.width, image.height), (256, 256));
                assert_eq!(&image.pixels[..4], &[colors[&id], 72, 13, 255]);
                assert!(state.graphics().placements().any(|p| p.image_id == id));
            }
            write_packet(&mut upstream, &ack);
            for (&id, (_, path)) in covered {
                while_running(child.child(), "consuming ACK unlink", BUDGET, || {
                    (!path.exists()).then_some(())
                });
                assert_eq!(
                    &state.graphics().image(id).unwrap().pixels[..4],
                    &[colors[&id], 72, 13, 255]
                );
            }
        }
    }
    write_packet(&mut client, &terminal);
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains(&reason));
    assert_eq!(
        client.read(&mut [0]).unwrap(),
        0,
        "unexpected ACK beyond admitted prefix"
    );
    let capture = fs::read(&record).unwrap();
    let mut bytes = capture.as_slice();
    let mut recorded_paths = std::collections::BTreeMap::new();
    while !bytes.is_empty() {
        let len = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
        let (frame, next) = bytes[4..].split_at(len);
        let view = decode(frame).unwrap();
        for record in view.graphics() {
            if let GraphicsRecord::Residency {
                id, medium, data, ..
            } = record
            {
                assert_eq!(medium, GraphicsMedium::SharedFile);
                recorded_paths.insert(
                    id,
                    (
                        view.header().seq,
                        PathBuf::from(String::from_utf8(data).unwrap()),
                    ),
                );
            }
        }
        bytes = next;
    }
    assert_eq!(recorded_paths, leases);
    drop(upstream);
    show_and_wait(&fixture, &mut text, 5, NO_IMAGES);
    ansi.finish();
}

/// A terminal far larger than the session gets a centered presentation whose explicit
/// margin cells alone exceed the writer's 64 MiB frame limit, sealing the stream on that
/// one frame without relying on any timing.
fn seal_with_oversized_presentation(stream: &mut UnixStream, tag: &[u8]) {
    send_tagged(
        stream,
        tag,
        Client::TerminalResize {
            new_size: Size {
                rows: 2000,
                cols: 2000,
            },
        },
    );
}

#[test]
fn render_negotiation_established_forward_uses_portable_pixels_and_terminal_assets() {
    use interprocess::os::unix::uds_local_socket::Stream;
    let fixture = start_server(1);
    let _text = text_viewer(&fixture);
    let (local, client) = UnixStream::pair().unwrap();
    let mut client = bounded(client);
    let capture = fixture.fixture.path().join("forwarded.frames");
    let args = yinz_cli::args::TerminalArgs {
        headless: true,
        session_name: Some(SESSION.into()),
        working_directory: Some("/missing/remote-cwd".into()),
        record: Some(capture.clone()),
        ..Default::default()
    };
    let opts = yinz_cli::args::CliArgs {
        debug: true,
        config: Some("/missing/local-config".into()),
        layout: Some("/missing/local-layout".into()),
        max_panes: Some(1),
        ..Default::default()
    };
    let consumer = std::thread::spawn(move || {
        yinz_native_terminal::run_forwarded(
            std::sync::Arc::new(yinz_runtime::RuntimePaths::from_process().unwrap()),
            args,
            opts,
            Stream::from(local).into(),
            Some("test-forward".into()),
            SESSION.into(),
            &yinz_types::data::SessionConnection {
                tab_position: Some(yinz_types::internal_ids::TabNumber::new(1)),
                ..Default::default()
            },
        )
    });
    let mut upstream = server(&fixture);
    let (mut state, generation) = exchange(&mut client, &mut upstream, false);
    trigger(&fixture, "image-1");
    let image_id = loop {
        let packet = read_packet(&mut upstream);
        let message = server_message(&packet);
        write_packet(&mut client, &packet);
        if let Server::RenderFrame { frame } = message {
            let applied = state.apply_frame(&frame).unwrap();
            forward_ack(&mut client, &mut upstream, applied.seq, &generation);
            let carried = Carried::of(&frame);
            if let Some((id, wire_id)) =
                decode(&frame)
                    .unwrap()
                    .graphics()
                    .into_iter()
                    .find_map(|r| match r {
                        // A threshold-sized image is chunked for a forwarded viewer: the
                        // residency names a transfer whose chunks this frame carried.
                        GraphicsRecord::Residency {
                            id,
                            medium,
                            data,
                            byte_len,
                            ..
                        } => {
                            assert_eq!(medium, GraphicsMedium::Transfer);
                            assert_eq!(byte_len, 256 * 256 * 4);
                            Some((id, u64::from_le_bytes(data.try_into().unwrap())))
                        },
                        _ => None,
                    })
            {
                assert_eq!(carried.data[&wire_id], [1, 72, 13, 255].repeat(256 * 256));
                break id;
            }
        }
    };
    assert!(state
        .graphics()
        .placements()
        .any(|p| p.image_id == image_id));
    let mut exit = wire::ServerToClientMsg::from(Server::Exit {
        exit_reason: ExitReason::NormalDetached,
    });
    exit.attachment_generation = Some(generation);
    write_packet(&mut client, &exit.encode_to_vec());
    let closed = read_packet(&mut client);
    assert_eq!(client_message(&closed), Client::ClientExited);
    write_packet(&mut upstream, &closed);
    consumer.join().unwrap().unwrap();
    let mut replay = Recording {
        state: Some(TerminalState::new(40, 120)),
        ..Default::default()
    };
    replay.state.as_mut().unwrap().set_shared_media(false);
    replay.read(&capture);
    let state = replay.state.unwrap();
    assert_eq!(
        state.graphics().image(image_id).unwrap().pixels,
        [1, 72, 13, 255].repeat(256 * 256)
    );
    assert!(state
        .graphics()
        .placements()
        .any(|p| p.image_id == image_id));
}

pub(super) fn advertisement(revision: Option<u32>) -> Vec<u8> {
    advertisement_with_generation(revision, None)
}

pub(super) fn advertisement_with_generation(
    revision: Option<u32>,
    generation: Option<Vec<u8>>,
) -> Vec<u8> {
    wire::ServerToClientMsg {
        attachment_generation: None,
        message: Some(wire::server_to_client_msg::Message::Connected(
            wire::ConnectedMsg {
                native_render_revision: revision,
                attachment_generation: generation,
                ..Default::default()
            },
        )),
    }
    .encode_to_vec()
}

fn scripted_listener(session: &str) -> (tempfile::TempDir, UnixListener) {
    let proxy = tempfile::tempdir_in("/tmp").unwrap();
    let dir = proxy
        .path()
        .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR);
    fs::create_dir(&dir).unwrap();
    let listener = UnixListener::bind(dir.join(session)).unwrap();
    (proxy, listener)
}

pub(super) fn accept_scripted(listener: &UnixListener) -> UnixStream {
    use nix::poll::{poll, PollFd, PollFlags};
    use std::os::fd::AsFd;
    let mut fds = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
    assert_ne!(
        poll(&mut fds, 25_000u16).unwrap(),
        0,
        "client did not connect"
    );
    bounded(listener.accept().unwrap().0)
}

fn scripted_attachment(
    fixture: &NativeFixture,
    proxy: &Path,
    listener: &UnixListener,
    session: &str,
    capture: &Path,
    duration: &str,
) -> (GuardedChild, UnixStream) {
    attach_scripted(
        fixture
            .terminal(session, false, capture)
            .env("YINZ_SOCKET_DIR", proxy)
            .args(["--headless", "--duration-secs", duration]),
        listener,
    )
}

/// Start a client of a session that `listener` plays, up to its attach request.
pub(super) fn attach_scripted(
    command: &mut Command,
    listener: &UnixListener,
) -> (GuardedChild, UnixStream) {
    let (child, mut peer) = attach_probed(command, listener, |_| vec![advertisement(Some(1))]);
    assert!(matches!(
        client_message(&read_packet(&mut peer)),
        Client::AttachClient { .. }
    ));
    (child, peer)
}

/// Start a client, answer the separate probe it discovers its session with, and accept its
/// attachment. A client whose answer came after its liveness deadline is started again.
fn attach_probed(
    command: &mut Command,
    listener: &UnixListener,
    mut answer: impl FnMut(&[u8]) -> Vec<Vec<u8>>,
) -> (GuardedChild, UnixStream) {
    let deadline = wait_deadline();
    with_every_server_responding(deadline, || {
        let mut child = GuardedChild::spawn(command);
        let mut probe = accept_scripted(listener);
        let request = read_packet(&mut probe);
        assert_eq!(client_message(&request), Client::ConnStatus);
        for packet in answer(&request) {
            // The client closes a probe it gave up on. Its exit below says so.
            let _ = probe.write_all(&(packet.len() as u32).to_le_bytes());
            let _ = probe.write_all(&packet);
        }
        drop(probe);
        listener.set_nonblocking(true).unwrap();
        let attached = try_while_running(
            child.child(),
            "the client's attachment",
            deadline.saturating_duration_since(Instant::now()),
            || match listener.accept() {
                Ok((stream, _)) => Some(stream),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => None,
                Err(error) => panic!("accept the client's attachment: {error}"),
            },
        );
        listener.set_nonblocking(false).unwrap();
        match attached {
            Ok(stream) => {
                // macOS passes the listener's mode on.
                stream.set_nonblocking(false).unwrap();
                Ok((child, bounded(stream)))
            },
            Err(status) => {
                let output = child.wait_with_output().unwrap();
                let stderr = String::from_utf8(output.stderr).unwrap();
                assert!(
                    missed_server(&stderr),
                    "native client exited with {status} before attaching: {stderr}"
                );
                Err(stderr)
            },
        }
    })
}

/// What one native frame carried for chunked portable delivery. Construction asserts
/// that it names no server-local file.
#[derive(Debug, Default)]
pub(super) struct Carried {
    pub(super) seq: u64,
    /// The frame's encoded length.
    pub(super) len: usize,
    /// (transfer id, offset, length) of each chunk.
    pub(super) chunks: Vec<(u64, u32, usize)>,
    pub(super) cancels: Vec<u64>,
    /// Wire ids named by transfer residencies.
    pub(super) transfers: Vec<u64>,
    pub(super) inline: usize,
    pub(super) placements: usize,
    /// Each transfer's chunk bytes in this frame.
    pub(super) data: std::collections::HashMap<u64, Vec<u8>>,
}

impl Carried {
    pub(super) fn of(frame: &[u8]) -> Self {
        let view = decode(frame).unwrap();
        let mut carried = Self {
            seq: view.header().seq,
            len: frame.len(),
            ..Default::default()
        };
        for record in view.graphics() {
            match record {
                GraphicsRecord::TransferChunk {
                    transfer_id,
                    offset,
                    data,
                    ..
                } => {
                    carried.chunks.push((transfer_id, offset, data.len()));
                    carried.data.entry(transfer_id).or_default().extend(data);
                },
                GraphicsRecord::TransferCancel { transfer_id } => carried.cancels.push(transfer_id),
                GraphicsRecord::Residency {
                    medium: GraphicsMedium::Transfer,
                    data,
                    ..
                } => carried
                    .transfers
                    .push(u64::from_le_bytes(data.try_into().unwrap())),
                GraphicsRecord::Residency {
                    medium: GraphicsMedium::SharedFile,
                    ..
                } => panic!("a portable frame named a server-local file"),
                GraphicsRecord::Residency { .. } => carried.inline += 1,
                GraphicsRecord::Placement { .. } => carried.placements += 1,
                _ => {},
            }
        }
        carried
    }

    pub(super) fn chunk_bytes(&self) -> usize {
        self.chunks.iter().map(|(_, _, len)| len).sum()
    }

    fn first_chunks(&self) -> Vec<u64> {
        self.chunks
            .iter()
            .filter(|(_, offset, _)| *offset == 0)
            .map(|(id, _, _)| *id)
            .collect()
    }
}

pub(super) fn shows(state: &TerminalState, marker: &str) -> bool {
    let size = state.size();
    (0..size.rows).any(|r| {
        (0..size.cols)
            .map(|c| state.screen().cell(r, c).character())
            .collect::<String>()
            .contains(marker)
    })
}

#[test]
fn render_negotiation_headless_accepts_an_older_server_inline_agreement() {
    let fixture = NativeFixture::new();
    let (proxy, listener) = scripted_listener(SESSION);
    let capture = proxy.path().join("older.frames");
    let (child, mut peer) =
        scripted_attachment(&fixture, proxy.path(), &listener, SESSION, &capture, "30");
    write_packet(&mut peer, &advertisement(Some(1)));
    let Client::NativeRenderRequest(caps::Request::Offer(offer)) =
        client_message(&read_packet(&mut peer))
    else {
        panic!("expected native offer")
    };
    assert_ne!(offer.media & caps::CHUNKED, 0);
    let send_server = |peer: &mut UnixStream, msg: Server| {
        write_packet(peer, &wire::ServerToClientMsg::from(msg).encode_to_vec())
    };
    // Exactly what a server from before chunked media selects for this offer.
    let older = caps::Agreement {
        version: 4,
        features: caps::GEOMETRY | caps::LINKS | caps::KITTY | caps::SIXEL,
        media: caps::INLINE,
        proof_response: Vec::new(),
    };
    send_server(
        &mut peer,
        Server::NativeRenderResult(caps::Decision::Selected(older)),
    );
    let mut frame = yinz_types::structured_render::FrameBuilder::new(80, 24, 1);
    frame.set_full_repaint(true);
    frame.extend_graphics(&[GraphicsRecord::Residency {
        id: 5,
        width: 2,
        height: 2,
        format: yinz_types::structured_render::GRAPHICS_FORMAT_RGBA8,
        medium: GraphicsMedium::Inline,
        byte_len: 16,
        data: [9, 8, 7, 255].repeat(4),
    }]);
    let frame = frame.finish();
    let mut expected = (frame.len() as u32).to_le_bytes().to_vec();
    expected.extend_from_slice(&frame);
    send_server(&mut peer, Server::RenderFrame { frame });
    assert_eq!(
        client_message(&read_packet(&mut peer)),
        Client::RenderFrameAck { seq: 1 }
    );
    send_server(
        &mut peer,
        Server::Exit {
            exit_reason: ExitReason::NormalDetached,
        },
    );
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&capture).unwrap(), expected);
}

#[test]
fn render_negotiation_established_forward_assembles_a_chunked_100_mib_image() {
    use interprocess::os::unix::uds_local_socket::Stream;
    use yinz_runtime::native_media::MAX_SHARED_IMAGE_BYTES;
    let fixture = start_images("large");
    let _text = text_viewer(&fixture);
    let (local, client) = UnixStream::pair().unwrap();
    let mut client = bounded(client);
    let capture = fixture.fixture.path().join("large.frames");
    let args = yinz_cli::args::TerminalArgs {
        headless: true,
        session_name: Some(SESSION.into()),
        record: Some(capture.clone()),
        ..Default::default()
    };
    let consumer = std::thread::spawn(move || {
        yinz_native_terminal::run_forwarded(
            std::sync::Arc::new(yinz_runtime::RuntimePaths::from_process().unwrap()),
            args,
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
    let mut upstream = server(&fixture);
    let (mut state, generation) = exchange(&mut client, &mut upstream, false);
    trigger(&fixture, "image-1");
    // Relay every packet unchanged. `read_packet` bounds each by MAX_IPC_FRAME_LEN, and
    // the relay's own client validates every frame as the consumer does.
    let mut frames = 0;
    let mut first_chunk = None;
    let mut marker = None;
    let mut received = 0;
    let (image_id, wire_id) = loop {
        let packet = read_packet(&mut upstream);
        let message = server_message(&packet);
        write_packet(&mut client, &packet);
        let Server::RenderFrame { frame } = message else {
            assert!(
                !matches!(message, Server::Exit { .. }),
                "native output ended"
            );
            continue;
        };
        frames += 1;
        let carried = Carried::of(&frame);
        let media = carried.chunk_bytes();
        assert!(media <= PORTABLE_FRAME_MEDIA_MAX_BYTES);
        received += media;
        if !carried.chunks.is_empty() {
            first_chunk.get_or_insert(frames);
        }
        let applied = state.apply_frame(&frame).unwrap();
        forward_ack(&mut client, &mut upstream, applied.seq, &generation);
        if marker.is_none() && shows(&state, "LARGE-SENT") {
            marker = Some(frames);
        }
        if let [wire_id] = carried.transfers[..] {
            let id = decode(&frame)
                .unwrap()
                .graphics()
                .into_iter()
                .find_map(|record| match record {
                    GraphicsRecord::Residency { id, .. } => Some(id),
                    _ => None,
                })
                .unwrap();
            break (id, wire_id);
        }
    };
    assert_eq!(received, MAX_SHARED_IMAGE_BYTES);
    assert_eq!(wire_id, 1);
    // Text printed after the image is not held behind its chunks.
    let (first_chunk, marker) = (first_chunk.unwrap(), marker.unwrap());
    assert!(
        first_chunk <= marker && marker < frames,
        "{first_chunk} {marker} {frames}"
    );
    let expected = [1, 72, 13, 255].repeat(5120 * 5120);
    assert!(state.graphics().image(image_id).unwrap().pixels == expected);
    assert!(state
        .graphics()
        .placements()
        .any(|p| p.image_id == image_id));
    let mut exit = wire::ServerToClientMsg::from(Server::Exit {
        exit_reason: ExitReason::NormalDetached,
    });
    exit.attachment_generation = Some(generation);
    write_packet(&mut client, &exit.encode_to_vec());
    let closed = read_packet(&mut client);
    assert_eq!(client_message(&closed), Client::ClientExited);
    write_packet(&mut upstream, &closed);
    consumer.join().unwrap().unwrap();
    // The consumer's recording replays the chunked image exactly.
    let mut replay = Recording {
        state: Some(TerminalState::new(40, 120)),
        ..Default::default()
    };
    replay.state.as_mut().unwrap().set_shared_media(false);
    replay.read(&capture);
    let state = replay.state.unwrap();
    assert!(state.graphics().image(image_id).unwrap().pixels == expected);
    assert!(shows(&state, "LARGE-SENT"));
}

#[test]
fn render_negotiation_headless_distinguishes_missing_unsupported_and_unanswered() {
    let fixture = NativeFixture::new();
    let session = "team demo";
    let (proxy, listener) = scripted_listener(session);
    let capture = proxy.path().join("opening.frames");
    fs::write(&capture, b"previous recording").unwrap();
    for (advertised, reason) in [
        (Some(Some(0)), "revision 0, supported 1"),
        (Some(Some(7)), "revision 7, supported 1"),
        (Some(None), "did not advertise native negotiation"),
        (None, "did not answer its native attachment"),
        (Some(Some(1)), "did not answer"),
    ] {
        let (child, mut peer) =
            scripted_attachment(&fixture, proxy.path(), &listener, session, &capture, "30");
        if let Some(revision) = advertised {
            write_packet(&mut peer, &advertisement(revision));
        }
        if advertised == Some(Some(1)) {
            assert!(matches!(
                client_message(&read_packet(&mut peer)),
                Client::NativeRenderRequest(caps::Request::Offer(_))
            ));
        }
        let output = child.wait_with_output().unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(reason), "{stderr}");
        if advertised != Some(Some(1)) {
            assert!(stderr.contains("yinz attach -- 'team demo'"), "{stderr}");
        }
        // An explicit incompatible peer and a server that never answered are distinct classes.
        match advertised {
            Some(None) => assert!(
                !stderr.contains("did not answer its native attachment"),
                "{stderr}"
            ),
            None => assert!(!stderr.contains("did not advertise"), "{stderr}"),
            _ => {},
        }
        assert_eq!(fs::read(&capture).unwrap(), b"previous recording");
        assert_eq!(peer.read(&mut [0]).unwrap(), 0, "unexpected native message");
    }
}

#[test]
fn render_negotiation_headless_reports_why_capture_ended_before_repaint() {
    let fixture = NativeFixture::new();
    let (proxy, listener) = scripted_listener(SESSION);
    let capture = proxy.path().join("kept.frames");
    fs::write(&capture, b"previous recording").unwrap();

    for (exit, expected) in [
        (Some(ExitReason::NormalDetached), "Session detached"),
        (Some(ExitReason::KickedByHost), "Disconnected by host"),
        (None, "Capture duration elapsed"),
    ] {
        let duration = if exit.is_some() { "30" } else { "1" };
        let (child, mut peer) = scripted_attachment(
            &fixture,
            proxy.path(),
            &listener,
            SESSION,
            &capture,
            duration,
        );
        write_packet(&mut peer, &advertisement(Some(1)));
        assert!(matches!(
            client_message(&read_packet(&mut peer)),
            Client::NativeRenderRequest(caps::Request::Offer(_))
        ));
        if let Some(exit_reason) = exit {
            write_packet(
                &mut peer,
                &wire::ServerToClientMsg::from(Server::Exit { exit_reason }).encode_to_vec(),
            );
        }
        let output = child.wait_with_output().unwrap();
        let message = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{message}");
        for part in [
            expected,
            "before the first repaint",
            capture.to_str().unwrap(),
        ] {
            assert!(message.contains(part), "{message}");
        }
        assert_eq!(fs::read(&capture).unwrap(), b"previous recording");
        assert_eq!(peer.read(&mut [0]).unwrap(), 0, "unexpected frame ACK");
    }
}

#[test]
fn headless_frame_ack_failure_waits_for_the_attachments_exit() {
    enum Ending {
        Exit(ExitReason),
        Eof,
        Silent,
    }

    let fixture = NativeFixture::new();
    let (proxy, listener) = scripted_listener(SESSION);
    let owner = [0x22; 16];
    for (index, (ending, last_saved, queued_frames)) in [
        (Ending::Exit(ExitReason::Normal), 1, 0),
        (Ending::Exit(ExitReason::Normal), 1, 1),
        (Ending::Exit(ExitReason::NormalDetached), 9, 2),
        (
            Ending::Exit(ExitReason::Error("session failed during shutdown".into())),
            1,
            1,
        ),
        (Ending::Eof, 1, 1),
        (Ending::Silent, 1, 1),
    ]
    .into_iter()
    .enumerate()
    {
        let capture = proxy.path().join(format!("shutdown-{index}.frames"));
        let (child, mut peer) =
            scripted_attachment(&fixture, proxy.path(), &listener, SESSION, &capture, "60");
        write_packet(
            &mut peer,
            &advertisement_with_generation(Some(caps::REVISION), Some(owner.to_vec())),
        );
        let Client::NativeRenderRequest(caps::Request::Offer(offer)) =
            client_message(&read_packet(&mut peer))
        else {
            panic!("expected native offer")
        };
        // As in remove_client, retire the router while the writer still has
        // output to drain. The offer succeeded and the next ACK must fail.
        peer.shutdown(std::net::Shutdown::Read).unwrap();
        let mut send = |tag: &[u8], message: Server| {
            let mut packet = wire::ServerToClientMsg::from(message);
            packet.attachment_generation = Some(tag.to_vec());
            write_packet(&mut peer, &packet.encode_to_vec());
        };
        send(
            &owner,
            Server::NativeRenderResult(caps::Decision::Selected(offer.select(None).unwrap())),
        );

        let mut frame = yinz_types::structured_render::FrameBuilder::new(80, 24, last_saved);
        frame.set_full_repaint(true);
        let frame = frame.finish();
        let mut expected = (frame.len() as u32).to_le_bytes().to_vec();
        expected.extend_from_slice(&frame);
        send(&owner, Server::RenderFrame { frame });
        // Drain queued frames without resuming capture or retrying the failed ACK.
        for seq in last_saved + 1..=last_saved + queued_frames {
            send(
                &owner,
                Server::RenderFrame {
                    frame: yinz_types::structured_render::FrameBuilder::new(80, 24, seq).finish(),
                },
            );
        }
        // A stale exit cannot settle the failed write on this attachment.
        send(
            &[0x11; 16],
            Server::Exit {
                exit_reason: ExitReason::Normal,
            },
        );
        match &ending {
            Ending::Exit(reason) => send(
                &owner,
                Server::Exit {
                    exit_reason: reason.clone(),
                },
            ),
            Ending::Eof => peer.shutdown(std::net::Shutdown::Write).unwrap(),
            Ending::Silent => {},
        }
        let output = child.wait_with_output().unwrap();
        assert_eq!(fs::read(&capture).unwrap(), expected);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if queued_frames == 0 {
            assert!(stderr.is_empty(), "{stderr}");
        } else {
            let warning = format!(
                "warning: recording {} ends at frame {last_saved}.",
                capture.display()
            );
            assert_eq!(stderr.matches("warning: recording").count(), 1, "{stderr}");
            assert!(stderr.contains(&warning), "{stderr}");
            assert!(stderr.contains("Later frames were skipped"), "{stderr}");
        }
        match ending {
            Ending::Exit(ExitReason::Error(reason)) => {
                assert!(!output.status.success());
                assert!(stderr.contains(&reason), "{stderr}");
            },
            Ending::Exit(_) => assert_success(output),
            Ending::Eof | Ending::Silent => {
                assert!(!output.status.success());
                assert!(stderr.contains("send native client message"), "{stderr}");
                assert!(!stderr.contains("IPC sender is closed"), "{stderr}");
            },
        }
    }
}

#[test]
fn render_negotiation_headless_switch_reports_capture_boundary() {
    let fixture = NativeFixture::new();
    let (proxy, listener) = scripted_listener(SESSION);
    let capture = proxy.path().join("switch.frames");
    for (destination, boundary) in [
        (Some("next session"), "after frame 9"),
        (None, "before the first repaint"),
    ] {
        fs::write(&capture, b"previous recording").unwrap();
        let (child, mut peer) =
            scripted_attachment(&fixture, proxy.path(), &listener, SESSION, &capture, "10");
        write_packet(&mut peer, &advertisement(Some(1)));
        let Client::NativeRenderRequest(caps::Request::Offer(offer)) =
            client_message(&read_packet(&mut peer))
        else {
            panic!("expected native offer")
        };
        let send_server = |peer: &mut UnixStream, msg: Server| {
            write_packet(peer, &wire::ServerToClientMsg::from(msg).encode_to_vec())
        };
        send_server(
            &mut peer,
            Server::NativeRenderResult(caps::Decision::Selected(offer.select(None).unwrap())),
        );
        let mut expected = b"previous recording".to_vec();
        if destination.is_some() {
            let mut frame = yinz_types::structured_render::FrameBuilder::new(80, 24, 9);
            frame.set_full_repaint(true);
            let frame = frame.finish();
            expected = (frame.len() as u32).to_le_bytes().to_vec();
            expected.extend_from_slice(&frame);
            send_server(&mut peer, Server::RenderFrame { frame });
            assert_eq!(
                client_message(&read_packet(&mut peer)),
                Client::RenderFrameAck { seq: 9 }
            );
        }
        send_server(
            &mut peer,
            Server::SwitchSession {
                connect_to_session: yinz_types::data::SessionConnection {
                    name: destination.map(Into::into),
                    ..Default::default()
                },
            },
        );
        peer.shutdown(std::net::Shutdown::Write).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        for part in [
            SESSION,
            "requested a switch",
            destination.unwrap_or("a new session"),
            boundary,
        ] {
            assert!(stderr.contains(part), "{stderr}");
        }
        assert_eq!(fs::read(&capture).unwrap(), expected);
    }
}

#[test]
fn render_negotiation_withdrawal_keeps_the_last_shared_residency_until_consumed() {
    use yinz_runtime::native_media::Probe;
    let fixture = start_server(1);
    let mut text = text_viewer(&fixture);
    let probe = Probe::create(&fixture.fixture.path().join("tmp")).unwrap();
    let offer = caps::Offer::reader(Some(probe.offer.clone()));
    let mut local = attach(&fixture);
    send(
        &mut local,
        Client::NativeRenderRequest(caps::Request::Offer(offer.clone())),
    );
    let mut state = TerminalState::new(40, 120);
    loop {
        match server_message(&read_packet(&mut local)) {
            Server::NativeRenderResult(caps::Decision::Selected(a)) => {
                assert!(offer.accepts(&a, Some(&probe.expected)));
                assert_ne!(a.media & caps::SHARED, 0);
                state.negotiate(
                    a,
                    Some(Arc::new(
                        MediaRoot::open(Path::new(&probe.offer.root)).unwrap(),
                    )),
                );
            },
            Server::RenderFrame { frame } => {
                let seq = state.apply_frame(&frame).unwrap().seq;
                send(&mut local, Client::RenderFrameAck { seq });
                break;
            },
            _ => {},
        }
    }
    trigger(&fixture, "image-1");
    let (path, id, r) = loop {
        let Server::RenderFrame { frame } = server_message(&read_packet(&mut local)) else {
            continue;
        };
        let seq = state.apply_frame(&frame).unwrap().seq;
        if let Some((id, path)) =
            decode(&frame)
                .unwrap()
                .graphics()
                .into_iter()
                .find_map(|record| match record {
                    GraphicsRecord::Residency {
                        id,
                        medium: GraphicsMedium::SharedFile,
                        data,
                        ..
                    } => Some((id, PathBuf::from(String::from_utf8(data).unwrap()))),
                    _ => None,
                })
        {
            break (path, id, seq);
        }
        send(&mut local, Client::RenderFrameAck { seq });
    };
    send(
        &mut local,
        Client::NativeRenderRequest(caps::Request::Withdraw),
    );
    let mut last = r;
    let high = loop {
        match server_message(&read_packet(&mut local)) {
            Server::NativeRenderResult(caps::Decision::Withdrawn(h)) => break h,
            Server::RenderFrame { frame } => last = state.apply_frame(&frame).unwrap().seq,
            _ => {},
        }
    };
    assert_eq!(last, high);
    // While the shared file is outstanding, a legacy viewer gets the retained
    // image inline. Hold its ACK across the attempted upgrade on that socket.
    let mut legacy = attach(&fixture);
    send(
        &mut legacy,
        Client::StructuredRenderSupport { supported: true },
    );
    let mut legacy_state = TerminalState::new(40, 120);
    let legacy_seq = loop {
        if let Server::RenderFrame { frame } = server_message(&read_packet(&mut legacy)) {
            let seq = legacy_state.apply_frame(&frame).unwrap().seq;
            if let Some(image) = legacy_state.graphics().image(id) {
                assert_eq!(image.pixels, [1, 72, 13, 255].repeat(256 * 256));
                break seq;
            }
        }
    };
    send(
        &mut legacy,
        Client::StructuredRenderSupport { supported: false },
    );
    for delayed_ack in [false, true] {
        if delayed_ack {
            send(&mut legacy, Client::RenderFrameAck { seq: legacy_seq });
        }
        send(
            &mut legacy,
            Client::NativeRenderRequest(caps::Request::Offer(offer.clone())),
        );
        loop {
            if let Server::NativeRenderResult(decision) = server_message(&read_packet(&mut legacy))
            {
                assert!(
                    matches!(decision, caps::Decision::Rejected(reason) if reason.contains("reattach"))
                );
                break;
            }
        }
        assert!(
            path.exists(),
            "legacy attachment released another viewer's media"
        );
    }
    // The following rejected offer is an ordered screen roundtrip after each ACK.
    for (seq, retained) in [
        (r - 1, true),
        (high + 1, true),
        (high, false),
        (high, false),
    ] {
        send(&mut local, Client::RenderFrameAck { seq });
        send(
            &mut local,
            Client::NativeRenderRequest(caps::Request::Offer(offer.clone())),
        );
        loop {
            match server_message(&read_packet(&mut local)) {
                Server::NativeRenderResult(caps::Decision::Rejected(_)) => break,
                Server::RenderFrame { .. } => panic!("native output resumed after withdrawal"),
                _ => {},
            }
        }
        assert_eq!(path.exists(), retained);
    }
    assert_eq!(
        state.graphics().image(id).unwrap().pixels,
        [1, 72, 13, 255].repeat(256 * 256)
    );
    trigger(&fixture, "during");
    wait_text(&mut text, "DURING-DRAIN");
    loop {
        match server_message(&read_packet(&mut local)) {
            Server::Render { content } if content.contains("DURING-DRAIN") => break,
            Server::RenderFrame { .. } => panic!("native output resumed after withdrawal"),
            _ => {},
        }
    }
}

#[test]
fn render_negotiation_legacy_and_incompatible_first_offer_on_live_attachments() {
    let fixture = start_server(1);
    let mut text = text_viewer(&fixture);
    let mut legacy = attach(&fixture);
    send(
        &mut legacy,
        Client::StructuredRenderSupport { supported: true },
    );
    let mut state = TerminalState::new(40, 120);
    let mut first = true;
    loop {
        match server_message(&read_packet(&mut legacy)) {
            Server::NativeRenderResult(result) => panic!("legacy client received {result:?}"),
            Server::RenderFrame { frame } => {
                let view = decode(&frame).unwrap();
                assert_eq!(view.header().version, 4);
                if first {
                    assert!(view.header().full_repaint());
                }
                let seq = state.apply_frame(&frame).unwrap().seq;
                send(&mut legacy, Client::RenderFrameAck { seq });
                if first {
                    trigger(&fixture, "image-1");
                    first = false;
                }
                if let Some((id, medium)) = view.graphics().into_iter().find_map(|r| match r {
                    GraphicsRecord::Residency { id, medium, .. } => Some((id, medium)),
                    _ => None,
                }) {
                    assert_eq!(medium, GraphicsMedium::Inline);
                    assert_eq!(
                        state.graphics().image(id).unwrap().pixels,
                        [1, 72, 13, 255].repeat(256 * 256)
                    );
                    break;
                }
            },
            _ => {},
        }
    }
    send(
        &mut legacy,
        Client::StructuredRenderSupport { supported: false },
    );
    trigger(&fixture, "during");
    wait_ansi_after_legacy(&mut legacy, &mut state, "DURING-DRAIN");
    wait_text(&mut text, "DURING-DRAIN");

    let mut incompatible = attach(&fixture);
    let mut offer = caps::Offer::reader(None);
    offer.versions = vec![3, 2];
    send(
        &mut incompatible,
        Client::NativeRenderRequest(caps::Request::Offer(offer)),
    );
    loop {
        match server_message(&read_packet(&mut incompatible)) {
            Server::NativeRenderResult(caps::Decision::Rejected(reason)) => {
                assert!(
                    reason.contains("no common native frame version"),
                    "{reason}"
                );
                assert!(reason.contains("offered [3, 2]"), "{reason}");
                assert!(reason.contains("writable [4]"), "{reason}");
                break;
            },
            Server::RenderFrame { .. } | Server::NativeRenderResult(_) => {
                panic!("incompatible offer enabled native output")
            },
            _ => {},
        }
    }
    trigger(&fixture, "after");
    loop {
        match server_message(&read_packet(&mut incompatible)) {
            Server::Render { content } if content.contains("AFTER-DRAIN") => break,
            Server::RenderFrame { .. } | Server::NativeRenderResult(_) => {
                panic!("unexpected native output after rejection")
            },
            _ => {},
        }
    }
    wait_text(&mut text, "AFTER-DRAIN");
}

fn wait_ansi_after_legacy(stream: &mut UnixStream, state: &mut TerminalState, marker: &str) {
    loop {
        match server_message(&read_packet(stream)) {
            Server::Render { content } if content.contains(marker) => return,
            Server::NativeRenderResult(result) => panic!("legacy client received {result:?}"),
            Server::RenderFrame { frame } => {
                // Frames queued before the boolean withdrawal may still arrive.
                let seq = state.apply_frame(&frame).unwrap().seq;
                send(stream, Client::RenderFrameAck { seq });
            },
            _ => {},
        }
    }
}

#[test]
fn attachment_generation_headless_reconnect_keeps_its_own_recording_and_ack() {
    let fixture = NativeFixture::new();
    let (proxy, listener) = scripted_listener(SESSION);
    let capture = proxy.path().join("reconnect.frames");
    let original = advertisement_with_generation(Some(1), Some(vec![0x11; 16]));
    let previous_capture = proxy.path().join("original.frames");
    let (old_child, mut old_peer) = scripted_attachment(
        &fixture,
        proxy.path(),
        &listener,
        SESSION,
        &previous_capture,
        "30",
    );
    write_packet(&mut old_peer, &original);
    let tagged = |owner: &[u8], message: Server| {
        let mut wire = wire::ServerToClientMsg::from(message);
        wire.attachment_generation = Some(owner.to_vec());
        wire.encode_to_vec()
    };
    let render = |seq, clear| {
        let mut frame = yinz_types::structured_render::FrameBuilder::new(80, 24, seq);
        frame.set_full_repaint(seq == 1);
        frame.set_clear(clear);
        frame.finish()
    };
    let ack = |peer: &mut UnixStream, owner: &[u8], seq| {
        let ack = wire::ClientToServerMsg::decode(read_packet(peer).as_slice()).unwrap();
        assert_eq!(ack.attachment_generation.as_deref(), Some(owner));
        assert_eq!(
            Client::try_from(ack).unwrap(),
            Client::RenderFrameAck { seq }
        );
    };
    let a = [0x11; 16];
    let request = wire::ClientToServerMsg::decode(read_packet(&mut old_peer).as_slice()).unwrap();
    assert_eq!(request.attachment_generation.as_deref(), Some(a.as_slice()));
    let Client::NativeRenderRequest(caps::Request::Offer(old_offer)) = request.try_into().unwrap()
    else {
        panic!("expected offer on original connection");
    };
    write_packet(
        &mut old_peer,
        &tagged(
            &a,
            Server::NativeRenderResult(caps::Decision::Selected(old_offer.select(None).unwrap())),
        ),
    );
    let old_first = render(1, true);
    let old_second = render(2, true);
    let replay = tagged(
        &a,
        Server::RenderFrame {
            frame: old_second.clone(),
        },
    );
    write_packet(
        &mut old_peer,
        &tagged(
            &a,
            Server::RenderFrame {
                frame: old_first.clone(),
            },
        ),
    );
    ack(&mut old_peer, &a, 1);
    write_packet(&mut old_peer, &replay);
    ack(&mut old_peer, &a, 2);
    let (child, mut peer) =
        scripted_attachment(&fixture, proxy.path(), &listener, SESSION, &capture, "30");
    let owner = vec![0x22; 16];
    write_packet(
        &mut peer,
        &advertisement_with_generation(Some(1), Some(owner.clone())),
    );
    let request = wire::ClientToServerMsg::decode(read_packet(&mut peer).as_slice()).unwrap();
    assert_eq!(request.attachment_generation.as_ref(), Some(&owner));
    let Client::NativeRenderRequest(caps::Request::Offer(offer)) = request.try_into().unwrap()
    else {
        panic!("expected one offer on the replacement connection");
    };
    // The same damaged LogError fails on its owner and is skipped on the replacement.
    let bad_log = [vec![0x32, 3, 0x0a, 1, 0xff, 0xb2, 2, 16], vec![0x11; 16]].concat();
    write_packet(&mut old_peer, &bad_log);
    let failed = old_child.wait_with_output().unwrap();
    let reason = String::from_utf8_lossy(&failed.stderr);
    assert!(
        !failed.status.success()
            && reason.contains("invalid IPC message")
            && reason.contains(SESSION),
        "{reason}"
    );
    write_packet(&mut peer, &original);
    // Foreign packets have intact top-level extents but undecodable message bodies.
    for mut packet in [vec![0x32, 3, 0x0a, 1, 0xff], vec![0xa2, 2, 0]] {
        packet.extend_from_slice(&[0xb2, 2, 16]);
        packet.extend_from_slice(&[0x11; 16]);
        write_packet(&mut peer, &packet);
    }
    let send_current = |peer: &mut UnixStream, msg: Server| {
        let mut wire = wire::ServerToClientMsg::from(msg);
        wire.attachment_generation = Some(owner.clone());
        write_packet(peer, &wire.encode_to_vec());
    };
    send_current(
        &mut peer,
        Server::NativeRenderResult(caps::Decision::Selected(offer.select(None).unwrap())),
    );
    let frame = render(1, false);
    send_current(
        &mut peer,
        Server::RenderFrame {
            frame: frame.clone(),
        },
    );
    ack(&mut peer, &owner, 1);
    write_packet(&mut peer, &replay);
    let second = render(2, false);
    send_current(
        &mut peer,
        Server::RenderFrame {
            frame: second.clone(),
        },
    );
    ack(&mut peer, &owner, 2);
    send_current(
        &mut peer,
        Server::Exit {
            exit_reason: ExitReason::NormalDetached,
        },
    );
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Any extra ACK for the replay precedes this orderly exit on B's socket.
    let exit = wire::ClientToServerMsg::decode(read_packet(&mut peer).as_slice()).unwrap();
    assert_eq!(exit.attachment_generation.as_ref(), Some(&owner));
    assert_eq!(Client::try_from(exit).unwrap(), Client::ClientExited);
    let recording = |frames: &[Vec<u8>]| {
        frames
            .iter()
            .flat_map(|frame| {
                (frame.len() as u32)
                    .to_le_bytes()
                    .into_iter()
                    .chain(frame.iter().copied())
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        fs::read(previous_capture).unwrap(),
        recording(&[old_first, old_second])
    );
    assert_eq!(fs::read(capture).unwrap(), recording(&[frame, second]));
}

fn send_tagged(stream: &mut UnixStream, tag: &[u8], message: Client) {
    let mut envelope = wire::ClientToServerMsg::try_from(message).unwrap();
    envelope.attachment_generation = Some(tag.to_vec());
    write_packet(stream, &envelope.encode_to_vec());
}

fn select_tagged(
    stream: &mut UnixStream,
    tag: &[u8],
    offer: caps::Offer,
    root: Option<Arc<MediaRoot>>,
) -> TerminalState {
    send_tagged(
        stream,
        tag,
        Client::NativeRenderRequest(caps::Request::Offer(offer)),
    );
    let mut state = TerminalState::new(40, 120);
    let mut selected = false;
    loop {
        let packet = wire::ServerToClientMsg::decode(read_packet(stream).as_slice()).unwrap();
        let matching = packet.attachment_generation.as_deref() == Some(tag);
        match Server::try_from(packet).unwrap() {
            Server::NativeRenderResult(caps::Decision::Selected(agreement)) => {
                assert!(matching && !selected);
                state.negotiate(agreement, root.clone());
                selected = true;
            },
            Server::RenderFrame { frame } => {
                assert!(selected && matching && decode(&frame).unwrap().header().full_repaint());
                let seq = state.apply_frame(&frame).unwrap().seq;
                send_tagged(stream, tag, Client::RenderFrameAck { seq });
                return state;
            },
            Server::NativeRenderResult(other) => panic!("unexpected opening decision {other:?}"),
            Server::Exit { exit_reason } => panic!("unexpected exit {exit_reason:?}"),
            _ => {},
        }
    }
}

#[test]
fn attachment_generation_invalid_offer_and_withdraw_diverge() {
    use yinz_runtime::native_media::Probe;
    let fixture = start_server(1);
    let mut second = text_viewer(&fixture);
    let (mut healthy, owner) = advertised_attachment(&fixture);
    let probe = Probe::create(&fixture.fixture.path().join("tmp")).unwrap();
    let root = Arc::new(MediaRoot::open(Path::new(&probe.offer.root)).unwrap());
    let mut state = select_tagged(
        &mut healthy,
        &owner,
        caps::Offer::reader(Some(probe.offer.clone())),
        Some(root),
    );

    for bytes in [0, 15] {
        let (mut offender, _) = advertised_attachment(&fixture);
        send_tagged(
            &mut offender,
            &vec![0; bytes],
            Client::NativeRenderRequest(caps::Request::Offer(caps::Offer::reader(None))),
        );
        loop {
            match server_message(&read_packet(&mut offender)) {
                Server::Exit {
                    exit_reason: ExitReason::Error(error),
                } => {
                    assert!(error.contains("attachment generation"));
                    break;
                },
                Server::NativeRenderResult(_) | Server::RenderFrame { .. } => {
                    panic!("invalid offer was admitted")
                },
                _ => {},
            }
        }
        let (mut replacement, tag) = advertised_attachment(&fixture);
        send_tagged(
            &mut replacement,
            &vec![0; bytes],
            Client::NativeRenderRequest(caps::Request::Withdraw),
        );
        send_tagged(
            &mut replacement,
            &owner,
            Client::NativeRenderRequest(caps::Request::Withdraw),
        );
        select_tagged(&mut replacement, &tag, caps::Offer::reader(None), None);
    }

    trigger(&fixture, "image-1");
    let path = loop {
        let packet = wire::ServerToClientMsg::decode(read_packet(&mut healthy).as_slice()).unwrap();
        assert_eq!(packet.attachment_generation.as_ref(), Some(&owner));
        if let Server::RenderFrame { frame } = Server::try_from(packet).unwrap() {
            let seq = state.apply_frame(&frame).unwrap().seq;
            let path =
                decode(&frame)
                    .unwrap()
                    .graphics()
                    .into_iter()
                    .find_map(|record| match record {
                        GraphicsRecord::Residency {
                            medium: GraphicsMedium::SharedFile,
                            data,
                            ..
                        } => Some(PathBuf::from(String::from_utf8(data).unwrap())),
                        _ => None,
                    });
            if let Some(ref path) = path {
                assert!(path.exists());
            }
            send_tagged(&mut healthy, &owner, Client::RenderFrameAck { seq });
            if let Some(path) = path {
                break path;
            }
        }
    };
    send_tagged(
        &mut healthy,
        &owner,
        Client::NativeRenderRequest(caps::Request::Withdraw),
    );
    while !matches!(
        server_message(&read_packet(&mut healthy)),
        Server::NativeRenderResult(caps::Decision::Withdrawn(_))
    ) {}
    assert!(
        !path.exists(),
        "healthy viewer's cumulative ACK was consumed"
    );
    trigger(&fixture, "during");
    wait_text(&mut second, "DURING-DRAIN");
}

// A reply on this connection fences the report before the separate CLI connects.
fn report_before_switch(stream: &mut UnixStream, message: Client) {
    send(stream, message);
    send(stream, Client::QuerySessionRun);
    loop {
        match server_message(&read_packet(stream)) {
            Server::SessionRun(_) => return,
            Server::SwitchSession { .. } => panic!("a hidden attachment received the switch"),
            _ => {},
        }
    }
}

fn expect_session_retry(fixture: &NativeFixture, action: &[&str]) {
    let output = fixture
        .command()
        .args(["--session", SESSION, "action"])
        .args(action)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("bookmark") && error.contains("attach") && error.contains("retry"),
        "{error}"
    );
}

fn expect_switch_retry(fixture: &NativeFixture) {
    expect_session_retry(fixture, &["switch-session", "destination"]);
}

fn expect_switch(stream: &mut UnixStream) {
    loop {
        if let Server::SwitchSession { connect_to_session } = server_message(&read_packet(stream)) {
            assert_eq!(connect_to_session.name, Some("destination".into()));
            return;
        }
    }
}

#[test]
fn cli_switch_skips_parked_bookmarks_but_accepts_unfocused_windows() {
    let fixture = start_server(0);
    let mut first = text_viewer(&fixture);
    let capture = fixture.fixture.path().join("headless.frames");
    let mut recorder = attach_by(
        wait_deadline(),
        &mut fixture.headless_terminal(SESSION, false, &capture),
        &capture,
    );
    let mut second = text_viewer(&fixture);
    send(&mut first, Client::Text("x".into()));
    report_before_switch(&mut first, Client::HostTerminalParked);
    report_before_switch(&mut second, Client::HostTerminalParked);
    expect_switch_retry(&fixture);

    report_before_switch(
        &mut second,
        Client::HostTerminalFocusChanged { focused: false },
    );
    expect_switch_retry(&fixture);
    // The last typist is still draining hidden messages after reporting focus.
    report_before_switch(
        &mut first,
        Client::HostTerminalFocusChanged { focused: true },
    );
    expect_switch_retry(&fixture);
    report_before_switch(&mut second, Client::HostTerminalShown { focused: false });
    fixture.action(SESSION, &["switch-session", "destination"]);
    expect_switch(&mut second);
    report_before_switch(&mut first, Client::HostTerminalShown { focused: true });
    fixture.action(SESSION, &["switch-session", "destination"]);
    expect_switch(&mut first);
    trigger(&fixture, "during");
    let mut recording = Recording::default();
    while_running(
        recorder.child(),
        "output recorded after the switch",
        BUDGET,
        || {
            recording.read(&capture);
            recording.grid_and_marker("DURING-DRAIN")
        },
    );
}

#[test]
fn cli_open_sessions_skips_the_parked_last_typist() {
    let fixture = start_server(0);
    let mut first = text_viewer(&fixture);
    send(&mut first, Client::Text("x".into()));
    report_before_switch(&mut first, Client::HostTerminalParked);
    expect_session_retry(&fixture, &["open-sessions"]);

    let mut viewer = text_viewer(&fixture);
    report_before_switch(
        &mut viewer,
        Client::HostTerminalFocusChanged { focused: false },
    );
    fixture.action(SESSION, &["open-sessions"]);
    wait_text(&mut viewer, "Switch session");
}

#[test]
fn cli_switch_waits_for_fresh_window_adoption() {
    let fixture = start_server(1);
    let mut first = text_viewer(&fixture);
    send(&mut first, Client::Text("x".into()));
    report_before_switch(&mut first, Client::HostTerminalParked);
    let (mut staged, _) = advertised_attachment_with_assets(
        server(&fixture),
        CliAssets {
            terminal_window_size: ATTACH_SIZE,
            retains_source_on_switch: true,
            supports_session_requests: true,
            supports_session_management: true,
            supports_bookmark_manager: true,
            defer_cli_switch: true,
            ..Default::default()
        },
    );
    send(
        &mut staged,
        Client::NativeRenderRequest(caps::Request::Offer(caps::Offer::reader(None))),
    );
    let seq = loop {
        if let Server::RenderFrame { frame } = server_message(&read_packet(&mut staged)) {
            let header = *decode(&frame).unwrap().header();
            assert!(header.full_repaint());
            break header.seq;
        }
    };
    expect_switch_retry(&fixture);
    send(
        &mut staged,
        Client::HostTerminalFocusChanged { focused: false },
    );
    report_before_switch(&mut staged, Client::RenderFrameAck { seq });
    expect_switch_retry(&fixture);
    expect_session_retry(&fixture, &["open-sessions"]);
    report_before_switch(&mut staged, Client::HostTerminalShown { focused: false });
    fixture.action(SESSION, &["switch-session", "destination"]);
    expect_switch(&mut staged);
}

#[test]
fn attachment_generation_graphical_keybinding_keeps_source_until_promotion() {
    let fixture = NativeFixture::new();
    let root = fixture.fixture.path();
    let config = fs::read_to_string(&fixture.config).unwrap();
    fs::write(&fixture.config, format!("{config}\nkeybinds {{ normal {{ bind \"Ctrl Alt y\" {{ SwitchSession name=\"destination\"; }}; }}; }}\n")).unwrap();
    let script = root.join("probe.py");
    fs::write(&script, "import os, sys, tty\ntty.setraw(0)\nname = sys.argv[1]\nprint(name+'-ready', flush=True)\nwhile True:\n c=os.read(0,1)\n if not c: break\n print('\\r'+name+'-'+c.decode('ascii','replace'),flush=True)\n").unwrap();
    for name in ["source", "destination"] {
        fs::write(
            &fixture.layout,
            format!(
                "layout {{ pane command={:?} {{ args \"{}\" \"{name}\"; }}; }}",
                yinz_test_support::python_executable(),
                script.display()
            ),
        )
        .unwrap();
        let capture = root.join(format!("{name}.frames"));
        fixture.capture_until(
            name,
            &mut fixture.headless_terminal(name, true, &capture),
            &capture,
            "pane ready",
            |recording| {
                recording
                    .grid_and_marker(&format!("{name}-ready"))
                    .is_some()
            },
        );
    }
    let mut driver = Command::new(std::env::current_exe().unwrap());
    fixture.fixture.inherit(&mut driver);
    let output = driver
        .args([
            "--exact",
            "negotiation::live_graphical_driver",
            "--ignored",
            "--nocapture",
        ])
        .env("YINZ_SWITCH_FIXTURE", root)
        .env("YINZ_SOCKET_DIR", fixture.fixture.socket_dir())
        .env("HOME", root.join("home"))
        .env("TMPDIR", root.join("tmp"))
        .env("YINZ_TEST_CACHE_DIR", &fixture.cache)
        .output()
        .unwrap();
    let ran_driver = String::from_utf8_lossy(&output.stdout).contains("1 passed");
    assert_success(output);
    assert!(ran_driver, "the graphical switch driver must run");

    let mut ordinary = bounded(
        UnixStream::connect(
            fixture
                .fixture
                .socket_dir()
                .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
                .join("source"),
        )
        .unwrap(),
    );
    send(
        &mut ordinary,
        Client::AttachClient {
            cli_assets: CliAssets {
                terminal_window_size: Size { rows: 24, cols: 80 },
                ..Default::default()
            },
            tab_number_to_focus: None,
            pane_to_focus: None,
        },
    );
    while !matches!(
        server_message(&read_packet(&mut ordinary)),
        Server::Render { .. }
    ) {}
    fixture.action("source", &["switch-session", "destination"]);
    loop {
        if let Server::SwitchSession { connect_to_session } =
            server_message(&read_packet(&mut ordinary))
        {
            assert_eq!(connect_to_session.name, Some("destination".into()));
            break;
        }
    }
    // The ordinary source must be retired by the server after it delivers the handoff.
    ordinary.read_to_end(&mut Vec::new()).unwrap();
}

#[test]
#[ignore = "driven under the real fixture's socket namespace"]
fn live_graphical_driver() {
    let root = PathBuf::from(std::env::var_os("YINZ_SWITCH_FIXTURE").unwrap());
    let opts = yinz_cli::args::CliArgs {
        config: Some(root.join("config.kdl")),
        config_dir: Some(root.join("config-dir")),
        data_dir: Some(root.join("data")),
        ..Default::default()
    };
    yinz_native_terminal::exercise_live_switch(opts, || {
        let output = Command::new(env!("CARGO_BIN_EXE_yinz"))
            .args([
                "--session",
                "source",
                "action",
                "switch-session",
                "destination",
            ])
            .output()
            .unwrap();
        assert_success(output);
    })
    .unwrap();
}

// Shared-media budgets and cleanup through the real server, observed in the fixture's TMPDIR.

const REPLACEMENT_BYTES: u64 = 2048 * 2048 * 4;
const VIEWER_ENTRIES: usize = yinz_runtime::native_media::VIEWER_MEDIA_ENTRIES;
const VIEWER_BYTES: u64 = yinz_runtime::native_media::VIEWER_MEDIA_BYTES as u64;

/// Staged image files and their sizes. A file unlinked mid-listing is skipped.
fn staged(fixture: &NativeFixture) -> std::collections::BTreeMap<PathBuf, u64> {
    let dir = fixture.fixture.path().join("tmp").canonicalize().unwrap();
    fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            name.starts_with(yinz_runtime::native_media::IMAGE_PREFIX)
                .then_some(())?;
            Some((dir.join(name), entry.metadata().ok()?.len()))
        })
        .collect()
}

/// One shared viewer may retain at most its entry and byte budget.
fn assert_within_viewer_budget(fixture: &NativeFixture) {
    let files = staged(fixture);
    let bytes: u64 = files.values().sum();
    assert!(
        files.len() <= VIEWER_ENTRIES && bytes <= VIEWER_BYTES,
        "{} staged files, {bytes} bytes",
        files.len()
    );
}

pub(super) fn wait_until<T>(what: &str, mut observe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + BUDGET;
    loop {
        if let Some(value) = observe() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

fn replace(fixture: &NativeFixture, text: &mut UnixStream, n: usize) {
    trigger(fixture, &format!("replace-{n}"));
    wait_text(text, &format!("REPLACED-{n:03}"));
}

#[derive(Debug, Default)]
struct Seen {
    seq: u64,
    shared: Vec<PathBuf>,
    inline: usize,
    placements: usize,
}

enum Event {
    Frame(Seen),
    Exit(String),
}

/// The distinct shades of the images `state` places, in order.
fn image_shades(state: &TerminalState) -> Vec<u8> {
    let mut shades = placed_shade(state);
    shades.sort_unstable();
    shades.dedup();
    shades
}

/// A local viewer that proved a shared directory, read through the production decoder.
struct SharedViewer {
    stream: UnixStream,
    tag: Vec<u8>,
    state: TerminalState,
    root: Arc<MediaRoot>,
    _probe: yinz_runtime::native_media::Probe,
    /// Every shared file and the highest sequence this viewer has read. Follow-on renders
    /// (debounced attach, mode, plugin or removal work) may add frames at any point, so
    /// assertions about this attachment's leases use these rather than frame counts.
    received: Vec<PathBuf>,
    last: u64,
    /// The last frame that named a shared file, and the highest sequence acknowledged. While
    /// the first is above the second, this viewer holds files.
    leased: u64,
    acked: u64,
}

impl SharedViewer {
    /// Attach, negotiate shared media and return the unacknowledged first full repaint.
    fn attach(fixture: &NativeFixture) -> (Self, Seen) {
        let (stream, tag) = advertised_attachment(fixture);
        let probe =
            yinz_runtime::native_media::Probe::create(&fixture.fixture.path().join("tmp")).unwrap();
        let root = Arc::new(MediaRoot::open(Path::new(&probe.offer.root)).unwrap());
        let offer = caps::Offer::reader(Some(probe.offer.clone()));
        let mut viewer = Self {
            stream,
            tag,
            state: TerminalState::new(40, 120),
            root,
            _probe: probe,
            received: Vec::new(),
            last: 0,
            leased: 0,
            acked: 0,
        };
        viewer.send(Client::NativeRenderRequest(caps::Request::Offer(offer)));
        let first = viewer.frame();
        assert!(first.seq > 0);
        (viewer, first)
    }

    fn send(&mut self, message: Client) {
        send_tagged(&mut self.stream, &self.tag.clone(), message);
    }

    fn ack(&mut self, seq: u64) {
        self.acked = self.acked.max(seq);
        self.send(Client::RenderFrameAck { seq });
    }

    /// Acknowledge a frame, unless this viewer holds files. An ACK covers every earlier frame
    /// too, so one for a later frame without files would release them.
    fn ack_unless_leased(&mut self, seq: u64) {
        if self.leased <= self.acked {
            self.ack(seq);
        }
    }

    fn packet(&mut self) -> wire::ServerToClientMsg {
        wire::ServerToClientMsg::decode(read_packet(&mut self.stream).as_slice()).unwrap()
    }

    fn next(&mut self) -> Event {
        loop {
            let packet = self.packet();
            if let Some(event) = self.handle(packet) {
                return event;
            }
        }
    }

    fn handle(&mut self, packet: wire::ServerToClientMsg) -> Option<Event> {
        let owned = packet.attachment_generation.as_deref() == Some(self.tag.as_slice());
        match Server::try_from(packet).unwrap() {
            Server::NativeRenderResult(caps::Decision::Selected(agreement)) => {
                assert!(owned && agreement.media & caps::SHARED != 0);
                self.state.negotiate(agreement, Some(self.root.clone()));
            },
            Server::NativeRenderResult(other) => panic!("unexpected decision {other:?}"),
            Server::RenderFrame { frame } => {
                assert!(owned);
                let view = decode(&frame).unwrap();
                let mut seen = Seen {
                    seq: view.header().seq,
                    ..Default::default()
                };
                for record in view.graphics() {
                    match record {
                        GraphicsRecord::Residency {
                            medium: GraphicsMedium::SharedFile,
                            data,
                            ..
                        } => {
                            let path = PathBuf::from(String::from_utf8(data).unwrap());
                            assert!(path.is_file(), "staged before its frame");
                            seen.shared.push(path);
                        },
                        GraphicsRecord::Residency { .. } => seen.inline += 1,
                        GraphicsRecord::Placement { .. } => seen.placements += 1,
                        _ => {},
                    }
                }
                self.state.apply_frame(&frame).unwrap();
                self.received.extend(seen.shared.iter().cloned());
                self.last = self.last.max(seen.seq);
                if !seen.shared.is_empty() {
                    self.leased = seen.seq;
                }
                return Some(Event::Frame(seen));
            },
            Server::Exit {
                exit_reason: ExitReason::Error(reason),
            } => return Some(Event::Exit(reason)),
            Server::Exit { exit_reason } => return Some(Event::Exit(format!("{exit_reason:?}"))),
            _ => {},
        }
        None
    }

    fn frame(&mut self) -> Seen {
        match self.next() {
            Event::Frame(seen) => seen,
            Event::Exit(reason) => panic!("viewer ended: {reason}"),
        }
    }

    fn shows(&self, marker: &str) -> bool {
        let size = self.state.size();
        (0..size.rows).any(|r| {
            (0..size.cols)
                .map(|c| self.state.screen().cell(r, c).character())
                .collect::<String>()
                .contains(marker)
        })
    }

    /// Frames up to the one showing `marker`. Each is acknowledged until one names a shared
    /// file: that frame and those after it stay outstanding, in later calls too, so its files
    /// stay leased until the test acknowledges them.
    fn frames_until(&mut self, marker: &str) -> Vec<Seen> {
        let mut frames = Vec::new();
        while !self.shows(marker) {
            let frame = self.frame();
            self.ack_unless_leased(frame.seq);
            frames.push(frame);
        }
        frames
    }

    /// Read until the image pane is titled after its program, not its command line. The session
    /// finds the program about a second after the start, which brings a frame that no test asks
    /// for. It checks only panes that print, and reports a program once, so afterwards every
    /// frame is the test's, and those fit in the window of a viewer that holds files.
    fn settle(&mut self) {
        while self.shows("[0] /") {
            let frame = self.frame();
            self.ack_unless_leased(frame.seq);
        }
    }

    /// The files of the first frame that names any, which is left outstanding. Text written
    /// after an image can miss its frame, and that frame may fill the window, so waiting for the
    /// text without an ACK could wait forever.
    fn next_files(&mut self) -> Vec<PathBuf> {
        loop {
            let frame = self.frame();
            assert_eq!(frame.inline, 0);
            if !frame.shared.is_empty() {
                return frame.shared;
            }
            self.ack_unless_leased(frame.seq);
        }
    }

    /// A rejected duplicate offer is an ordered screen roundtrip after anything sent
    /// before it on this connection. Frames that arrive first are returned; they may
    /// include follow-on renders unrelated to what was sent.
    fn roundtrip(&mut self) -> Vec<Seen> {
        let offer = caps::Offer::reader(Some(self._probe.offer.clone()));
        self.send(Client::NativeRenderRequest(caps::Request::Offer(offer)));
        let mut frames = Vec::new();
        loop {
            let packet = self.packet();
            if let Ok(Server::NativeRenderResult(caps::Decision::Rejected(reason))) =
                Server::try_from(packet.clone())
            {
                assert!(reason.contains("reattach"), "{reason}");
                return frames;
            }
            match self.handle(packet) {
                Some(Event::Frame(seen)) => frames.push(seen),
                Some(Event::Exit(reason)) => panic!("viewer ended: {reason}"),
                None => {},
            }
        }
    }

    fn image_shades(&self) -> Vec<u8> {
        image_shades(&self.state)
    }
}

#[test]
fn native_media_budget_defers_withheld_acks_and_releases_on_resume() {
    // One image more than the budget holds.
    let per_viewer = (VIEWER_BYTES / REPLACEMENT_BYTES) as usize;
    let fixture = start_pool(per_viewer + 1, 2048);
    let mut text = text_viewer(&fixture);
    // Keeps the tab rendering while native viewers, this text one included, are behind.
    let ansi = AnsiViewer::attach(&fixture);
    let foreign = ansi.tag.clone();
    let (mut viewer, first) = SharedViewer::attach(&fixture);
    assert!(first.shared.is_empty());
    viewer.ack(first.seq);
    show(&fixture, 1, NO_IMAGES);
    viewer.frames_until(&shown(1));
    viewer.settle();
    // Two small frames hold the whole budget, and the second also has one image too many.
    let half = per_viewer / 2;
    let over = half + 1..=per_viewer + 1;
    let mut held = Vec::new();
    let mut last = 0;
    for (n, images) in [(2, 1..=half), (3, over.clone())] {
        show(&fixture, n, images);
        let frames = viewer.frames_until(&shown(n));
        for frame in &frames {
            assert_eq!(
                frame.inline, 0,
                "a budget refusal never falls back to inline"
            );
            assert_within_viewer_budget(&fixture);
            last = frame.seq;
        }
        let shared: Vec<_> = frames.iter().flat_map(|f| f.shared.clone()).collect();
        // The refused image is deferred: the frame carried the text and the other images,
        // but neither its residency nor its placement.
        assert_eq!(shared.len(), half, "update {n}");
        assert_eq!(viewer.image_shades().len(), half, "update {n}");
        held.extend(shared);
        if n == 2 {
            // A frame without files between the updates must not release those already held.
            fixture.action(SESSION, &["rename-pane", "RETITLED"]);
            let between = viewer.frames_until("RETITLED");
            assert!(between.iter().all(|f| f.shared.is_empty()), "{between:?}");
        }
    }
    // The images shown before were taken down, so no stale one remains.
    let latest: Vec<_> = over.map(|image| image as u8).collect();
    assert!(viewer.image_shades().iter().all(|s| latest.contains(s)));
    assert_eq!(staged(&fixture).len(), per_viewer);
    assert_eq!(staged(&fixture).values().sum::<u64>(), VIEWER_BYTES);
    // Queue a benign follow-on render before the first roundtrip. A frame
    // can arrive without retrying the deferred image or releasing any file.
    fixture.action(SESSION, &["rename-pane", "PENDING"]);
    ansi.wait_render("PENDING");
    // Duplicate, stale, future and foreign-generation ACKs leave every file in place.
    // The future ACK is beyond any frame the server could have written: a trailing
    // render after the marker may already sit unread in the socket, and an ACK for a
    // written frame is legitimate.
    let anomalies: [(&[u8], u64); 4] = [
        (&viewer.tag.clone(), first.seq),
        (&viewer.tag.clone(), first.seq - 1),
        (&viewer.tag.clone(), u64::MAX),
        (&foreign, last),
    ];
    for (tag, seq) in anomalies {
        send_tagged(&mut viewer.stream, tag, Client::RenderFrameAck { seq });
        // Follow-on renders may arrive, but none of them retries the deferred image.
        let frames = viewer.roundtrip();
        assert!(
            frames.iter().all(|f| f.shared.is_empty() && f.inline == 0),
            "no retry without a release: {frames:?}"
        );
        assert_eq!(viewer.image_shades().len(), half);
        assert!(held.iter().all(|path| path.is_file()), "ACK {seq} released");
    }
    assert!(fixture
        .log_text()
        .contains("native viewer media budget byte limit reached: deferring"));
    viewer.ack(last);
    wait_until("consumed files unlinked", || {
        held.iter().all(|path| !path.exists()).then_some(())
    });
    // The releasing ACK alone re-renders the deferred image as a shared file.
    let retried = loop {
        let frame = viewer.frame();
        if !frame.shared.is_empty() {
            break frame;
        }
    };
    assert_eq!((retried.shared.len(), retried.inline), (1, 0));
    assert!(retried.placements > 0);
    assert_eq!(viewer.image_shades(), latest);
    viewer.ack(retried.seq);
    wait_until("retried file unlinked", || {
        (!retried.shared[0].exists()).then_some(())
    });
    show_and_wait(&fixture, &mut text, 4, 1..=1);
    ansi.finish();
}

#[test]
fn native_media_stalled_reader_stays_within_budget() {
    // One image more than the budget holds.
    let per_viewer = (VIEWER_BYTES / REPLACEMENT_BYTES) as usize;
    let fixture = start_pool(per_viewer + 1, 2048);
    let mut text = text_viewer(&fixture);
    let (mut viewer, first) = SharedViewer::attach(&fixture);
    viewer.ack(first.seq);
    show(&fixture, 1, NO_IMAGES);
    viewer.frames_until(&shown(1));
    wait_text(&mut text, &shown(1));
    // The viewer stops reading; the text viewer keeps the session rendering. Staging stops
    // exactly at the viewer's budget.
    show_and_wait(&fixture, &mut text, 2, 1..=per_viewer + 1);
    let held = staged(&fixture);
    assert_eq!(held.values().sum::<u64>(), VIEWER_BYTES);
    // Later replacements stage nothing more, whether or not a frame is still sent.
    for n in 3..=12 {
        let image = 1 + n % per_viewer;
        show_and_wait(&fixture, &mut text, n, image..=image);
        assert_eq!(staged(&fixture), held, "update {n}");
    }
    drop(viewer);
    wait_until("stalled viewer's files unlinked", || {
        staged(&fixture).is_empty().then_some(())
    });
    show_and_wait(&fixture, &mut text, 13, 1..=1);
    assert!(staged(&fixture).is_empty());
}

#[test]
fn native_media_cleanup_on_detach_peer_loss_writer_failure_and_withdraw_close() {
    let fixture = start_pool(2, 2048);
    let mut text = text_viewer(&fixture);
    // Each update shows the other image, which no viewer holds yet.
    let image = |n: usize| 1 + n % 2..=1 + n % 2;
    let mut n = 1;
    show_and_wait(&fixture, &mut text, n, image(n));
    let mut modes = vec!["detach", "peer loss", "withdraw then close"];
    // After the peer shuts its read half, Linux fails the server's next write with EPIPE.
    if cfg!(target_os = "linux") {
        modes.push("writer failure");
    }
    for mode in modes {
        let (mut viewer, first) = SharedViewer::attach(&fixture);
        let [path] = first.shared.as_slice() else {
            panic!("{mode}: expected the visible image staged for this viewer")
        };
        let mut path = path.clone();
        match mode {
            "detach" => viewer.send(Client::ClientExited),
            "peer loss" => {},
            "withdraw then close" => {
                viewer.send(Client::NativeRenderRequest(caps::Request::Withdraw));
                loop {
                    let packet = server_message(&read_packet(&mut viewer.stream));
                    if matches!(
                        packet,
                        Server::NativeRenderResult(caps::Decision::Withdrawn(_))
                    ) {
                        break;
                    }
                }
                assert!(path.is_file(), "withdrawal released an unconsumed file");
            },
            "writer failure" => {
                // The opening repaint filled the frame window. Hold a later, small frame
                // instead, so that the server still writes the next one.
                viewer.ack(first.seq);
                wait_until("the acknowledged file unlinked", || {
                    (!path.exists()).then_some(())
                });
                n += 1;
                show(&fixture, n, image(n));
                path = loop {
                    let frame = viewer.frame();
                    if let Some(path) = frame.shared.first() {
                        break path.clone();
                    }
                    viewer.ack(frame.seq);
                };
                wait_text(&mut text, &shown(n));
                assert!(path.is_file());
                viewer.stream.shutdown(std::net::Shutdown::Read).unwrap();
                n += 1;
                show_and_wait(&fixture, &mut text, n, image(n));
            },
            _ => unreachable!(),
        }
        // A writer failure keeps the socket open, so only the failed write can end it.
        let open = (mode == "writer failure").then_some(viewer);
        wait_until(&format!("{mode} unlink"), || (!path.exists()).then_some(()));
        drop(open);
        n += 1;
        show_and_wait(&fixture, &mut text, n, image(n));
    }
    assert!(staged(&fixture).is_empty());
    assert!(!fixture.log_text().contains("remove staged native media"));
}

#[test]
fn native_media_session_exit_unlinks_staged_files() {
    let fixture = start_images("replace");
    let mut text = text_viewer(&fixture);
    replace(&fixture, &mut text, 1);
    let (mut viewer, first) = SharedViewer::attach(&fixture);
    assert_eq!(first.shared.len(), 1);
    assert_success(
        fixture
            .command()
            .args(["kill-session", SESSION])
            .output()
            .unwrap(),
    );
    // The server closes every attachment before it exits.
    loop {
        let mut prefix = [0; 4];
        match viewer.stream.read(&mut prefix) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let mut rest = [0; 4];
                viewer.stream.read_exact(&mut rest[..4 - read]).unwrap();
                prefix[read..].copy_from_slice(&rest[..4 - read]);
                let mut body = vec![0; u32::from_le_bytes(prefix) as usize];
                viewer.stream.read_exact(&mut body).unwrap();
            },
        }
    }
    let socket = fixture
        .fixture
        .socket_dir()
        .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
        .join(SESSION);
    wait_until("session exit", || {
        (!socket.exists() && staged(&fixture).is_empty()).then_some(())
    });
    assert!(!first.shared[0].exists());
}

#[test]
fn native_media_reattach_keeps_leases_apart() {
    let fixture = start_pool(3, 2048);
    let mut text = text_viewer(&fixture);
    // Keeps the tab rendering while native viewers, this text one included, are behind.
    let ansi = AnsiViewer::attach(&fixture);
    let (mut a, a_first) = SharedViewer::attach(&fixture);
    a.ack(a_first.seq);
    show(&fixture, 1, NO_IMAGES);
    a.frames_until(&shown(1));
    a.settle();
    // Two small frames hold A's leases and leave its window open for the sealing frame.
    let mut leased = |n| {
        show(&fixture, n, n..=n);
        let frames = a.frames_until(&shown(n));
        let files: Vec<_> = frames
            .iter()
            .flat_map(|f| f.shared.iter().map(|path| (f.seq, path.clone())))
            .collect();
        let [file] = files.as_slice() else {
            panic!("update {n}: expected one file, got {files:?}")
        };
        file.clone()
    };
    let (a1_seq, a1) = leased(2);
    let (a2_seq, a2) = leased(3);
    assert!(a1_seq < a2_seq);
    wait_text(&mut text, &shown(3));
    seal_with_oversized_presentation(&mut a.stream, &a.tag.clone());
    let reason = loop {
        if let Event::Exit(reason) = a.next() {
            break reason;
        }
    };
    assert!(
        reason.contains("send queue limit of 67108864 bytes"),
        "{reason}"
    );
    // The writer delivers its whole admitted prefix before Exit, so the last frame A
    // read is the sealed high mark, including any trailing render after the marker.
    let high = a.last;
    assert_eq!(a.received, [a1.clone(), a2.clone()]);
    assert!(a1.is_file() && a2.is_file());
    // B's full repaint stages its own copy of the visible image.
    let (mut b, b_first) = SharedViewer::attach(&fixture);
    let [b1] = b_first.shared.as_slice() else {
        panic!("expected B's own file")
    };
    let b1 = b1.clone();
    assert!(b1 != a1 && b1 != a2);
    // A's generation on B's connection is ignored. Follow-on renders of B's attachment
    // may arrive before the roundtrip completes; whatever B holds must survive.
    send_tagged(
        &mut b.stream,
        &a.tag.clone(),
        Client::RenderFrameAck { seq: b_first.seq },
    );
    b.roundtrip();
    let b_holds = |b: &SharedViewer| {
        !b.received.contains(&a1)
            && !b.received.contains(&a2)
            && b.received.iter().all(|path| path.is_file())
    };
    assert!(b_holds(&b), "A's ACK released B's media");
    assert!(a1.is_file() && a2.is_file());
    // Above A's sealed high mark releases nothing; inside it, exactly the covered file.
    a.ack(high + 1);
    a.ack(a1_seq);
    wait_until("A's first file unlinked", || (!a1.exists()).then_some(()));
    assert!(
        a2.is_file(),
        "an ACK above the sealed prefix released media"
    );
    assert!(b_holds(&b), "A's ACK released B's media");
    // Closing A releases the rest of its prefix and nothing of B's.
    drop(a);
    wait_until("A's prefix unlinked at removal", || {
        (!a2.exists()).then_some(())
    });
    b.roundtrip();
    assert!(b_holds(&b), "A's removal released B's media");
    // B's own ACK releases everything it consumed.
    b.ack(b.last);
    wait_until("B's files unlinked", || {
        b.received.iter().all(|path| !path.exists()).then_some(())
    });
    show_and_wait(&fixture, &mut text, 4, 1..=1);
    ansi.finish();
}

#[test]
fn native_media_disconnect_races() {
    let fixture = start_images("replace");
    let mut text = text_viewer(&fixture);
    // (1) A frame in flight at peer loss: staged, never read, then the stream drops.
    let (mut first, opening) = SharedViewer::attach(&fixture);
    assert!(opening.shared.is_empty());
    first.ack(opening.seq);
    replace(&fixture, &mut text, 1);
    let in_flight = wait_until("staged file for the unread frame", || {
        staged(&fixture).into_keys().next()
    });
    drop(first);
    wait_until("in-flight file unlinked", || {
        (!in_flight.exists()).then_some(())
    });
    let (mut second, opening) = SharedViewer::attach(&fixture);
    let [own] = opening.shared.as_slice() else {
        panic!("expected the second viewer's own file")
    };
    let own = own.clone();
    assert_eq!(
        staged(&fixture).into_keys().collect::<Vec<_>>(),
        std::slice::from_ref(&own)
    );
    // (2) An ACK racing removal: written in the same burst as the shutdown.
    second.ack(opening.seq);
    second.stream.shutdown(std::net::Shutdown::Both).unwrap();
    drop(second);
    wait_until("acknowledged file unlinked", || {
        (!own.exists()).then_some(())
    });
    // (4) A render after removal stages nothing.
    replace(&fixture, &mut text, 2);
    assert!(staged(&fixture).is_empty());
    // (3) ACKs racing a seal are covered by native_media_reattach_keeps_leases_apart.
    // Each file was removed exactly once: a second unlink would log an error.
    assert!(!fixture.log_text().contains("remove staged native media"));
}

// Chunked portable delivery through the real server and writer, read by a forwarded-style
// attachment (no shared root) that validates every frame with the production client.

enum PortableEvent {
    Frame(Carried),
    Withdrawn(u64),
    Rejected,
}

struct PortableViewer {
    stream: UnixStream,
    tag: Vec<u8>,
    state: TerminalState,
    last: u64,
}

impl PortableViewer {
    /// Attach, negotiate chunked media without a proof and return the unacknowledged
    /// first full repaint.
    fn attach(fixture: &NativeFixture) -> (Self, Carried) {
        Self::attach_sized(fixture, ATTACH_SIZE)
    }

    /// `attach` from a terminal of `size`, larger or smaller than the tab.
    fn attach_sized(fixture: &NativeFixture, size: Size) -> (Self, Carried) {
        Self::attach_over(server(fixture), size)
    }

    /// `attach_sized` on a connection to the server that is already open.
    fn attach_over(stream: UnixStream, size: Size) -> (Self, Carried) {
        let (stream, tag) = advertised_attachment_over(stream, size);
        let mut viewer = Self {
            stream,
            tag,
            state: TerminalState::new(size.rows, size.cols),
            last: 0,
        };
        viewer.send(Client::NativeRenderRequest(caps::Request::Offer(
            caps::Offer::reader(None),
        )));
        let first = viewer.frame();
        (viewer, first)
    }

    fn send(&mut self, message: Client) {
        send_tagged(&mut self.stream, &self.tag.clone(), message);
    }

    fn ack(&mut self, seq: u64) {
        self.send(Client::RenderFrameAck { seq });
    }

    fn next(&mut self) -> PortableEvent {
        loop {
            let packet =
                wire::ServerToClientMsg::decode(read_packet(&mut self.stream).as_slice()).unwrap();
            let owned = packet.attachment_generation.as_deref() == Some(self.tag.as_slice());
            let message = Server::try_from(packet).unwrap();
            if matches!(
                message,
                Server::NativeRenderResult(_) | Server::RenderFrame { .. }
            ) {
                assert!(owned, "native output without this attachment's generation");
            }
            match message {
                Server::NativeRenderResult(caps::Decision::Selected(agreement)) => {
                    assert_eq!(agreement.media, caps::INLINE | caps::CHUNKED);
                    self.state.negotiate(agreement, None);
                },
                Server::NativeRenderResult(caps::Decision::Withdrawn(high)) => {
                    return PortableEvent::Withdrawn(high)
                },
                Server::NativeRenderResult(caps::Decision::Rejected(reason)) => {
                    assert!(reason.contains("reattach"), "{reason}");
                    return PortableEvent::Rejected;
                },
                Server::RenderFrame { frame } => {
                    let carried = Carried::of(&frame);
                    let media = carried.chunk_bytes();
                    assert!(media <= PORTABLE_FRAME_MEDIA_MAX_BYTES, "{media}");
                    self.state.apply_frame(&frame).unwrap();
                    self.last = self.last.max(carried.seq);
                    return PortableEvent::Frame(carried);
                },
                Server::Exit { exit_reason } => panic!("viewer ended: {exit_reason:?}"),
                _ => {},
            }
        }
    }

    fn frame(&mut self) -> Carried {
        match self.next() {
            PortableEvent::Frame(carried) => carried,
            _ => panic!("expected a frame"),
        }
    }

    /// Frames up to the one showing `marker`, each acknowledged.
    fn frames_until(&mut self, marker: &str) -> Vec<Carried> {
        let mut frames = Vec::new();
        while !shows(&self.state, marker) {
            let frame = self.frame();
            self.ack(frame.seq);
            frames.push(frame);
        }
        frames
    }

    /// Frames up to the first that carries chunk bytes. That one is left outstanding; those
    /// before it are acknowledged. The first chunk of an attachment also fills the frame window
    /// by itself. How large a later one is depends on how long earlier ACKs took.
    fn frames_until_chunk(&mut self) -> Vec<Carried> {
        let mut frames = Vec::new();
        loop {
            let frame = self.frame();
            let chunk = !frame.chunks.is_empty();
            if !chunk {
                self.ack(frame.seq);
            }
            frames.push(frame);
            if chunk {
                return frames;
            }
        }
    }

    /// A rejected duplicate offer is an ordered screen roundtrip after anything sent
    /// before it on this connection. Returns the frames that arrived first.
    fn roundtrip(&mut self) -> Vec<Carried> {
        self.send(Client::NativeRenderRequest(caps::Request::Offer(
            caps::Offer::reader(None),
        )));
        let mut frames = Vec::new();
        loop {
            match self.next() {
                PortableEvent::Frame(frame) => frames.push(frame),
                PortableEvent::Rejected => return frames,
                PortableEvent::Withdrawn(high) => panic!("withdrawn at {high}"),
            }
        }
    }

    /// Acknowledge every frame until one completes a transfer; returns all of them.
    fn complete(&mut self) -> Vec<Carried> {
        let mut frames = Vec::new();
        loop {
            self.ack(self.last);
            let frame = self.frame();
            let done = !frame.transfers.is_empty();
            frames.push(frame);
            if done {
                return frames;
            }
        }
    }

    fn image_shades(&self) -> Vec<u8> {
        image_shades(&self.state)
    }
}

/// The first chunk of an attachment's first replacement, whose ACKs have measured nothing yet.
const FIRST_CHUNK: [(u64, u32, usize); 1] = [(1, 0, PORTABLE_FRAME_MEDIA_START_BYTES)];

/// Asserts that `frames` carry the rest of the replacement that `FIRST_CHUNK` began, in order
/// and nothing else, and complete it with the last of them.
#[track_caller]
fn assert_rest_of_first_replacement(frames: &[Carried]) {
    let mut received = PORTABLE_FRAME_MEDIA_START_BYTES;
    for (id, offset, len) in frames.iter().flat_map(|frame| &frame.chunks) {
        assert_eq!((*id, *offset as usize), (1, received));
        received += len;
    }
    assert_eq!(received as u64, REPLACEMENT_BYTES);
    assert!(frames.iter().all(|frame| frame.cancels.is_empty()));
    let (last, before) = frames.split_last().unwrap();
    assert!(before.iter().all(|frame| frame.transfers.is_empty()));
    assert_eq!(last.transfers, [1]);
}

/// Asserts that `frames`, sent without an ACK of `started`, carry no more of any image. A chunk
/// smaller than the frame window leaves room for text, and for the cancel of its replaced image.
/// Returns those cancels.
#[track_caller]
fn cancels_without_media(frames: &[Carried]) -> Vec<u64> {
    for frame in frames {
        assert!(
            frame.chunks.is_empty() && frame.transfers.is_empty() && frame.inline == 0,
            "media was sent without an ACK: {frame:?}"
        );
    }
    frames.iter().flat_map(|f| f.cancels.clone()).collect()
}

#[test]
fn native_media_portable_withheld_acks_defer_replacement_within_budget() {
    let fixture = start_images("replace");
    let mut text = text_viewer(&fixture);
    // Keeps the tab rendering while native viewers, this text one included, are behind.
    let ansi = AnsiViewer::attach(&fixture);
    let (mut viewer, first) = PortableViewer::attach(&fixture);
    viewer.ack(first.seq);
    // The first 16 MiB replacement starts; its rest waits for an ACK withheld below, and the
    // frame with its first chunk fills the frame window.
    trigger(&fixture, "replace-1");
    let frames = viewer.frames_until_chunk();
    assert_eq!(frames.last().unwrap().chunks, FIRST_CHUNK);
    wait_text(&mut text, "REPLACED-001");
    for n in 2..=5 {
        replace(&fixture, &mut text, n);
        let past = viewer.roundtrip();
        assert!(
            past.is_empty(),
            "replacement {n} was sent without an ACK: {past:?}"
        );
    }
    assert!(!fixture.log_text().contains("native viewer media budget"));
    // The releasing ACK resumes with the latest replacement under a fresh id. Only the started
    // transfer is cancelled; the replacements in between leave no record.
    let frames = viewer.complete();
    let cancels: Vec<_> = frames.iter().flat_map(|f| f.cancels.clone()).collect();
    assert_eq!(cancels, [1]);
    let started: Vec<_> = frames.iter().flat_map(Carried::first_chunks).collect();
    assert_eq!(started, [2]);
    assert_eq!(frames.last().unwrap().transfers, [2]);
    assert_eq!(viewer.image_shades(), [5]);
    assert!(shows(&viewer.state, "REPLACED-005"));
    replace(&fixture, &mut text, 6);
    ansi.finish();
}

/// The only viewer of a session reads every frame but withholds its ACKs. The session stops
/// sending once the window is full, however long the pane keeps printing, and the ACK brings
/// the final content.
///
/// How many bytes fill the window depends on how fast the earlier ACKs were, so this fills it
/// by frame count.
#[test]
fn native_window_holds_back_a_sole_viewer_until_it_acknowledges() {
    const WINDOW_FRAMES: usize = 4;
    /// No window holds fewer bytes than this.
    const MIN_WINDOW_BYTES: usize = 32 * 1024;
    let fixture = start_images("ticks");
    let (mut viewer, _) = PortableViewer::attach(&fixture);
    viewer.send(Client::TerminalPixelDimensions {
        pixel_dimensions: PixelDimensions {
            character_cell_size: Some(SizeInPixels {
                width: 8,
                height: 16,
            }),
            ..Default::default()
        },
    });
    let action = |args: &[&str]| {
        let output = fixture
            .command()
            .args(["--session", SESSION, "action"])
            .args(args)
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    // The capture that created the session has left: a header and this viewer.
    wait_until("the sole viewer", || {
        (action(&["list-clients"]).lines().count() == 2).then_some(())
    });
    while !shows(&viewer.state, "PIXELS-READY") {
        viewer.ack(viewer.last);
        viewer.frame();
    }
    let mut ticks = 0;
    // Prints one more line and waits for the session, rather than the viewer, to show it.
    let mut tick = || {
        ticks += 1;
        trigger(&fixture, &format!("tick-{ticks}"));
        let marker = format!("TICK-{ticks:03}");
        wait_until(&marker, || {
            action(&["dump-screen"]).contains(&marker).then_some(())
        });
        marker
    };

    viewer.ack(viewer.last);
    let mut unacked: Vec<Carried> = Vec::new();
    let bytes = |frames: &[Carried]| frames.iter().map(|frame| frame.len).sum::<usize>();
    while unacked.len() < WINDOW_FRAMES {
        if bytes(&unacked) >= MIN_WINDOW_BYTES {
            // The window may be full already. Start again with nothing outstanding.
            viewer.ack(viewer.last);
            unacked.clear();
        }
        tick();
        unacked.extend(viewer.roundtrip());
    }
    assert_eq!(unacked.len(), WINDOW_FRAMES, "{unacked:?}");
    let last = unacked.last().unwrap();
    let mut marker = String::new();
    for _ in 0..3 {
        marker = tick();
        let past = viewer.roundtrip();
        assert!(past.is_empty(), "sent past a full window: {past:?}");
    }
    assert!(!shows(&viewer.state, &marker));
    viewer.ack(last.seq);
    viewer.frames_until(&marker);
}

/// One viewer reads but withholds its ACKs beside one that acknowledges each frame. The
/// healthy one sees every line. The other is sent nothing past its window, then one repaint
/// with the current content, which gives the healthy one no frame.
#[test]
fn native_window_skips_a_slow_viewer_beside_a_healthy_one() {
    const WINDOW_FRAMES: usize = 4;
    let fixture = start_images("ticks");
    let _text = text_viewer(&fixture);
    let (mut healthy, _) = PortableViewer::attach(&fixture);
    let (mut slow, _) = PortableViewer::attach(&fixture);
    healthy.ack(healthy.last);
    slow.ack(slow.last);
    let mut ticks = 0;
    let mut tick = |healthy: &mut PortableViewer| {
        ticks += 1;
        trigger(&fixture, &format!("tick-{ticks}"));
        let marker = format!("TICK-{ticks:03}");
        healthy.frames_until(&marker);
        marker
    };
    // The first line also lets the slow viewer acknowledge the work that follows attaching.
    let marker = tick(&mut healthy);
    slow.frames_until(&marker);
    let mut sent = Vec::new();
    for _ in 0..WINDOW_FRAMES {
        tick(&mut healthy);
        sent.extend(slow.roundtrip());
    }
    assert!(
        (1..=WINDOW_FRAMES).contains(&sent.len()),
        "sent past the window: {sent:?}"
    );
    let mut marker = String::new();
    for _ in 0..5 {
        marker = tick(&mut healthy);
        let past = slow.roundtrip();
        assert!(past.is_empty(), "sent past a full window: {past:?}");
    }
    assert!(!shows(&slow.state, &marker));
    slow.ack(slow.last);
    slow.frame();
    assert!(shows(&slow.state, &marker), "one frame carries everything");
    slow.ack(slow.last);
    assert!(slow.roundtrip().is_empty());
    let extra = healthy.roundtrip();
    assert!(extra.is_empty(), "the repaint reached another viewer");
    assert_eq!(
        forwarded::screen_text(&slow.state),
        forwarded::screen_text(&healthy.state)
    );
}

#[test]
fn native_media_portable_waiting_transfers_apply_in_order() {
    let fixture = start_images("ordered");
    let mut text = text_viewer(&fixture);
    // Keeps the tab rendering while native viewers, this text one included, are behind.
    let ansi = AnsiViewer::attach(&fixture);
    let (mut viewer, first) = PortableViewer::attach(&fixture);
    viewer.ack(first.seq);
    trigger(&fixture, "image-1");
    let frames = viewer.frames_until_chunk();
    assert_eq!(frames.last().unwrap().transfers, [1]);
    wait_text(&mut text, "SENT-001");
    // The chunk frame stays unacknowledged while the pane shows two more images, each larger
    // than a frame's allowance.
    for n in 2..=3 {
        trigger(&fixture, &format!("image-{n}"));
        wait_text(&mut text, &format!("SENT-{n:03}"));
        let past = viewer.roundtrip();
        assert!(past.is_empty(), "sent past a full window: {past:?}");
    }
    // The third image can start in the frame that completes the second.
    let mut started = Vec::new();
    let mut completed = Vec::new();
    while completed.len() < 2 {
        for frame in viewer.complete() {
            started.extend(frame.first_chunks());
            completed.extend(frame.transfers);
        }
    }
    // Each first chunk took the next id when it reached the wire, and the client
    // accepted every frame.
    assert_eq!(started, [2, 3]);
    assert_eq!(completed, [2, 3]);
    assert_eq!(viewer.image_shades(), [1, 2, 3]);
    assert!(shows(&viewer.state, "SENT-003"));
    ansi.finish();
}

/// A link that carries a limited number of bytes a second from the server, and delays both
/// directions. It never drops or reorders anything.
struct SlowLink {
    /// Bytes a second from the server; zero for no limit.
    rate: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl SlowLink {
    const DELAY: Duration = Duration::from_millis(75);

    /// Connects to the server through a link of `rate` bytes a second. Its threads end when
    /// either side closes.
    fn connect(fixture: &NativeFixture, rate: u64) -> (Self, UnixStream) {
        let rate = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(rate));
        let server = server(fixture);
        let (near, far) = UnixStream::pair().unwrap();
        // The link waits for as long as the attachment lives.
        server.set_read_timeout(None).unwrap();
        let unlimited = std::sync::Arc::default();
        Self::carry(&server, &far, rate.clone());
        Self::carry(&far, &server, unlimited);
        (Self { rate }, bounded(near))
    }

    /// Lets everything not yet sent through at once.
    fn lift(&self) {
        self.rate.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    fn carry(
        from: &UnixStream,
        to: &UnixStream,
        rate: std::sync::Arc<std::sync::atomic::AtomicU64>,
    ) {
        let (mut from, mut to) = (from.try_clone().unwrap(), to.try_clone().unwrap());
        let (queue, queued) = std::sync::mpsc::channel::<Vec<u8>>();
        let (sent, travelling) = std::sync::mpsc::channel::<(Instant, Vec<u8>)>();
        // The sending side never waits for the link, as when buffers along it are large.
        std::thread::spawn(move || {
            let mut bytes = [0; 4096];
            while let Ok(len @ 1..) = from.read(&mut bytes) {
                if queue.send(bytes[..len].to_vec()).is_err() {
                    break;
                }
            }
        });
        // These sleeps are the link's own timing. No test waits for a condition with them.
        std::thread::spawn(move || {
            let mut idle_from = Instant::now();
            for bytes in queued {
                let rate = rate.load(std::sync::atomic::Ordering::Relaxed);
                idle_from = idle_from.max(Instant::now());
                if let Some(nanos) = (bytes.len() as u64 * 1_000_000_000).checked_div(rate) {
                    idle_from += Duration::from_nanos(nanos);
                    std::thread::sleep(idle_from.saturating_duration_since(Instant::now()));
                }
                if sent.send((Instant::now() + Self::DELAY, bytes)).is_err() {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            for (arrives, bytes) in travelling {
                std::thread::sleep(arrives.saturating_duration_since(Instant::now()));
                if to.write_all(&bytes).is_err() {
                    break;
                }
            }
            let _ = to.shutdown(std::net::Shutdown::Both);
        });
    }
}

/// On a link of 512 kbit/s with a 150 ms round trip, a 2 MiB image that does not compress takes
/// half a minute. Text printed meanwhile appears between its chunks. This asserts the order of
/// what arrives, not when, so a loaded machine cannot change the outcome.
#[test]
fn native_media_portable_text_appears_while_an_image_loads_over_a_slow_link() {
    const BYTES: usize = 1024 * 512 * 4;
    let fixture = start_images("noise");
    let _text = text_viewer(&fixture);
    let (link, stream) = SlowLink::connect(&fixture, 64_000);
    let (mut viewer, first) = PortableViewer::attach_over(stream, ATTACH_SIZE);
    viewer.ack(first.seq);
    trigger(&fixture, "image-1");
    let frames = viewer.frames_until_chunk();
    let started = frames.last().unwrap();
    assert_eq!(started.chunks, FIRST_CHUNK);
    let mut received = started.chunk_bytes();
    viewer.ack(started.seq);
    // Each line is printed once the one before it has been shown, so each takes a frame of its
    // own, and all of them arrive before the image does.
    for n in 1..=5 {
        trigger(&fixture, &format!("tick-{n}"));
        let frames = viewer.frames_until(&format!("TICK-{n:03}"));
        assert!(!frames.is_empty());
        for frame in frames {
            assert!(frame.transfers.is_empty(), "the image came before line {n}");
            received += frame.chunk_bytes();
        }
    }
    assert!(received < BYTES);
    link.lift();
    let frames = viewer.complete();
    received += frames.iter().map(Carried::chunk_bytes).sum::<usize>();
    assert_eq!(received, BYTES);
    assert_eq!(frames.last().unwrap().transfers, [1]);
    let graphics = viewer.state.graphics();
    let [placement] = graphics.placements().collect::<Vec<_>>()[..] else {
        panic!("expected one placement")
    };
    let expected = fs::read(fixture.fixture.path().join("noise.rgba")).unwrap();
    assert_eq!(expected.len(), BYTES);
    assert!(graphics.image(placement.image_id).unwrap().pixels == expected);
}

#[test]
fn native_media_portable_disconnect_and_withdraw_races() {
    let fixture = start_images("replace");
    let mut text = text_viewer(&fixture);
    replace(&fixture, &mut text, 1);
    // (1) Peer loss mid-transfer.
    let (lost, first) = PortableViewer::attach(&fixture);
    assert_eq!(first.chunks, FIRST_CHUNK);
    drop(lost);
    // (2) Withdrawal mid-transfer: nothing further reaches the withdrawn attachment.
    let (mut withdrawn, first) = PortableViewer::attach(&fixture);
    assert_eq!(
        first.chunks, FIRST_CHUNK,
        "each attachment numbers its own transfers"
    );
    withdrawn.send(Client::NativeRenderRequest(caps::Request::Withdraw));
    let high = loop {
        match withdrawn.next() {
            PortableEvent::Withdrawn(high) => break high,
            PortableEvent::Frame(frame) => assert!(frame.transfers.is_empty()),
            PortableEvent::Rejected => panic!("withdrawal was rejected"),
        }
    };
    assert_eq!(high, withdrawn.last);
    withdrawn.ack(high);
    withdrawn.send(Client::NativeRenderRequest(caps::Request::Offer(
        caps::Offer::reader(None),
    )));
    assert!(matches!(withdrawn.next(), PortableEvent::Rejected));
    // (3) A reattached viewer gets a fresh transfer that completes.
    let (mut fresh, first) = PortableViewer::attach(&fixture);
    assert_eq!(first.chunks, FIRST_CHUNK);
    assert_rest_of_first_replacement(&fresh.complete());
    assert_eq!(fresh.image_shades(), [1]);
    drop(withdrawn);
    // The session keeps rendering after every race.
    replace(&fixture, &mut text, 2);
    assert!(!fixture.log_text().contains("released twice"));
}

// Master acceptance: mixed media, stalled portable readers and reconnects whose old
// attachment keeps sending.

/// An ANSI attachment that never offers native rendering, drained on its own thread. It
/// fails when native output reaches it. Only its writer paces it, so it keeps the tab
/// rendering for native viewers that withhold their ACKs.
struct AnsiViewer {
    stream: UnixStream,
    /// This attachment's generation.
    tag: Vec<u8>,
    renders: std::sync::mpsc::Receiver<String>,
    reader: std::thread::JoinHandle<()>,
    /// Every render received by `wait_render_matching`, in order.
    seen: std::cell::RefCell<String>,
}

impl AnsiViewer {
    /// An ANSI attachment that answers the host probes as a Sixel and Kitty capable terminal
    /// with 8x16 cells does: the production client's replies, on the same stream. The Sixel
    /// answer reaches the screen directly and the Kitty answer through the server loop, so the
    /// screen applies them in this order.
    fn attach_with_graphics(fixture: &NativeFixture) -> Self {
        let mut viewer = Self::attach(fixture);
        for message in [
            Client::TerminalPixelDimensions {
                pixel_dimensions: PixelDimensions {
                    character_cell_size: Some(SizeInPixels {
                        width: 8,
                        height: 16,
                    }),
                    ..Default::default()
                },
            },
            Client::SixelSupport { supported: true },
            Client::KittyGraphicsSupport { supported: true },
        ] {
            send(&mut viewer.stream, message);
        }
        viewer
    }

    /// The length of everything `wait_render_matching` has seen so far.
    fn seen_len(&self) -> usize {
        self.seen.borrow().len()
    }

    /// Wait until the renders received since `from` satisfy `ready`; returns them.
    fn wait_render_matching(
        &self,
        what: &str,
        from: usize,
        ready: impl Fn(&str) -> bool,
    ) -> String {
        let deadline = Instant::now() + BUDGET;
        loop {
            if ready(&self.seen.borrow()[from..]) {
                return self.seen.borrow()[from..].to_owned();
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let content = self
                .renders
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("ANSI client did not render {what}"));
            self.seen.borrow_mut().push_str(&content);
        }
    }

    fn attach(fixture: &NativeFixture) -> Self {
        let (stream, tag) = advertised_attachment(fixture);
        let mut reading = stream.try_clone().unwrap();
        // The thread waits for as long as the attachment lives; `finish` ends it.
        reading.set_read_timeout(None).unwrap();
        let (sender, renders) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || loop {
            let mut prefix = [0; 4];
            if reading.read_exact(&mut prefix).is_err() {
                return;
            }
            let mut body = vec![0; u32::from_le_bytes(prefix) as usize];
            if reading.read_exact(&mut body).is_err() {
                return;
            }
            match server_message(&body) {
                Server::Render { content } => {
                    let _ = sender.send(content);
                },
                Server::RenderFrame { .. } | Server::NativeRenderResult(_) => {
                    panic!("an ANSI client received native output")
                },
                Server::Exit { exit_reason } => panic!("ANSI client ended: {exit_reason:?}"),
                _ => {},
            }
        });
        Self {
            stream,
            tag,
            renders,
            reader,
            seen: std::cell::RefCell::new(String::new()),
        }
    }

    fn wait_render(&self, marker: &str) {
        let deadline = Instant::now() + BUDGET;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let content = self
                .renders
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("ANSI client did not render {marker}"));
            if content.contains(marker) {
                return;
            }
        }
    }

    /// Close the attachment and propagate any failure seen by the reader.
    fn finish(self) {
        self.stream.shutdown(std::net::Shutdown::Both).unwrap();
        self.reader.join().unwrap();
    }
}

#[test]
fn native_media_shared_portable_and_ansi_viewers_attach_together() {
    let fixture = start_images("replace");
    let mut text = text_viewer(&fixture);
    let ansi = AnsiViewer::attach(&fixture);
    let (mut local, first) = SharedViewer::attach(&fixture);
    local.ack(first.seq);
    let (mut remote, first) = PortableViewer::attach(&fixture);
    remote.ack(first.seq);
    // One replacement reaches each viewer in its own medium. `Carried` refuses any
    // server-local file in the portable stream.
    trigger(&fixture, "replace-1");
    let files = local.next_files();
    let [file] = files.as_slice() else {
        panic!("expected one shared file, got {files:?}")
    };
    let file = file.clone();
    let frames = remote.frames_until_chunk();
    assert_eq!(frames.last().unwrap().chunks, FIRST_CHUNK);
    ansi.wait_render("REPLACED-001");
    assert_eq!(
        staged(&fixture).into_keys().collect::<Vec<_>>(),
        std::slice::from_ref(&file),
        "only the local viewer stages files"
    );
    // The remote viewer completes its transfer. Its ACKs release none of the local
    // viewer's media.
    assert_rest_of_first_replacement(&remote.complete());
    assert_eq!(remote.image_shades(), [1]);
    remote.ack(remote.last);
    remote.roundtrip();
    assert!(file.is_file(), "a remote ACK released a local file");
    local.ack(local.last);
    wait_until("local file unlinked", || (!file.exists()).then_some(()));
    assert_eq!(local.image_shades(), [1]);
    // The remote viewer withholds its ACKs while the local viewer keeps consuming
    // replacements from its own budget.
    let mut cancels = Vec::new();
    for n in 2..=4 {
        trigger(&fixture, &format!("replace-{n}"));
        let files = local.next_files();
        let [file] = files.as_slice() else {
            panic!("replacement {n}: expected one shared file, got {files:?}")
        };
        local.ack(local.last);
        wait_until("local file unlinked", || (!file.exists()).then_some(()));
        assert_eq!(local.image_shades(), [n as u8]);
        if n == 2 {
            let frames = remote.frames_until_chunk();
            let started = frames.last().unwrap();
            assert_eq!(started.first_chunks(), [2]);
            assert_eq!(started.chunks.len(), 1);
            assert!(started.transfers.is_empty());
        } else {
            cancels.extend(cancels_without_media(&remote.roundtrip()));
        }
    }
    // The local viewer now withholds its ACK; the remote viewer resumes with the latest
    // replacement under a fresh id.
    trigger(&fixture, "replace-5");
    let held = local.next_files();
    let [held] = held.as_slice() else {
        panic!("expected one held file, got {held:?}")
    };
    cancels.extend(cancels_without_media(&remote.roundtrip()));
    let frames = remote.complete();
    cancels.extend(frames.iter().flat_map(|f| f.cancels.clone()));
    assert_eq!(cancels, [2], "only the started transfer is cancelled");
    let started: Vec<_> = frames.iter().flat_map(Carried::first_chunks).collect();
    assert_eq!(started, [3]);
    assert_eq!(frames.last().unwrap().transfers, [3]);
    assert_eq!(remote.image_shades(), [5]);
    remote.ack(remote.last);
    remote.roundtrip();
    assert!(held.is_file(), "a remote ACK released a held local file");
    local.ack(local.last);
    wait_until("held file unlinked", || (!held.exists()).then_some(()));
    assert!(staged(&fixture).is_empty());
    replace(&fixture, &mut text, 6);
    ansi.finish();
}

#[test]
fn native_media_portable_stalled_reader_replacing_large_images_resumes_in_order() {
    let fixture = start_images("replace");
    let mut text = text_viewer(&fixture);
    let (mut viewer, first) = PortableViewer::attach(&fixture);
    viewer.ack(first.seq);
    replace(&fixture, &mut text, 1);
    assert_eq!(viewer.complete().last().unwrap().transfers, [1]);
    viewer.ack(viewer.last);
    let read = viewer.last;
    // The viewer stops reading. The text viewer keeps the tab rendering.
    for n in 2..=12 {
        replace(&fixture, &mut text, n);
    }
    // On resuming, the production reader applies in order the few frames the window let
    // through. One of them holds the opening chunk of the first replacement.
    let frames = viewer.roundtrip();
    let seqs: Vec<_> = frames.iter().map(|f| f.seq).collect();
    assert_eq!(seqs.first(), Some(&(read + 1)));
    assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1), "{seqs:?}");
    assert!(seqs.len() <= 4, "sent past a full window: {seqs:?}");
    let opening = frames.iter().position(|f| !f.chunks.is_empty()).unwrap();
    assert_eq!(frames[opening].chunks.len(), 1);
    assert_eq!(frames[opening].first_chunks(), [2]);
    assert!(frames[opening].transfers.is_empty());
    assert!(cancels_without_media(&frames[..opening]).is_empty());
    let mut cancels = cancels_without_media(&frames[opening + 1..]);
    // The picture it replaces stays in view meanwhile.
    assert_eq!(viewer.image_shades(), [1]);
    assert!(!shows(&viewer.state, "REPLACED-012"));
    // Its ACK brings one repaint, which cancels that transfer and resumes only the latest
    // replacement.
    let frames = viewer.complete();
    cancels.extend(frames.iter().flat_map(|f| f.cancels.clone()));
    assert_eq!(cancels, [2]);
    let started: Vec<_> = frames.iter().flat_map(Carried::first_chunks).collect();
    assert_eq!(started, [3]);
    assert_eq!(frames.last().unwrap().transfers, [3]);
    assert_eq!(viewer.image_shades(), [12]);
    assert!(shows(&viewer.state, "REPLACED-012"));
    replace(&fixture, &mut text, 13);
}

/// Events from the attachment being replaced, carrying its generation on the
/// replacement's own connection. Each would visibly disturb the replacement if admitted:
/// the ACKs could release its media or open its transfer window, the resize would change
/// its grid, the withdrawal would end its native stream and the exit would detach it.
fn send_foreign_events(stream: &mut UnixStream, old: &[u8], acked: u64) {
    for message in [
        Client::RenderFrameAck { seq: acked },
        Client::RenderFrameAck { seq: u64::MAX },
        Client::TerminalResize {
            new_size: Size { rows: 20, cols: 60 },
        },
        Client::NativeRenderRequest(caps::Request::Withdraw),
        Client::ClientExited,
    ] {
        send_tagged(stream, old, message);
    }
}

fn grid(state: &TerminalState) -> (usize, usize) {
    let size = state.size();
    (size.rows, size.cols)
}

#[test]
fn native_media_reconnect_mid_transfer_fences_delayed_old_generation_events() {
    let fixture = start_images("replace");
    let mut text = text_viewer(&fixture);
    // Keeps the tab rendering while native viewers, this text one included, are behind.
    let ansi = AnsiViewer::attach(&fixture);
    replace(&fixture, &mut text, 1);

    // Shared: the old attachment still holds its unacknowledged file when the viewer
    // reconnects.
    let (mut old, old_first) = SharedViewer::attach(&fixture);
    let [old_file] = old_first.shared.as_slice() else {
        panic!("expected the old attachment's file")
    };
    let old_file = old_file.clone();
    let (mut new, new_first) = SharedViewer::attach(&fixture);
    let [new_file] = new_first.shared.as_slice() else {
        panic!("expected the replacement's own file")
    };
    let new_file = new_file.clone();
    assert_ne!(old_file, new_file);
    let size = grid(&new.state);
    send_foreign_events(&mut new.stream, &old.tag.clone(), new_first.seq);
    // The replacement's own stale and future ACKs release nothing either.
    new.ack(new_first.seq - 1);
    new.ack(u64::MAX);
    new.roundtrip();
    assert!(old_file.is_file() && new_file.is_file());
    // The old connection's delayed ACK, withdrawal and close release only its own media.
    old.ack(old_first.seq);
    wait_until("old file unlinked", || (!old_file.exists()).then_some(()));
    old.send(Client::NativeRenderRequest(caps::Request::Withdraw));
    drop(old);
    new.roundtrip();
    assert!(new.received.iter().all(|path| path.is_file()));
    assert_eq!(new.received.first(), Some(&new_file));
    assert_eq!(grid(&new.state), size);
    new.ack(new.last);
    wait_until("replacement files unlinked", || {
        new.received.iter().all(|path| !path.exists()).then_some(())
    });
    drop(new);

    // Portable: the old attachment is in the middle of its transfer when the viewer
    // reconnects.
    let (mut old, old_first) = PortableViewer::attach(&fixture);
    assert_eq!(old_first.chunks, FIRST_CHUNK);
    let (mut new, new_first) = PortableViewer::attach(&fixture);
    assert_eq!(
        new_first.chunks, FIRST_CHUNK,
        "each attachment numbers its own transfers"
    );
    let size = grid(&new.state);
    send_foreign_events(&mut new.stream, &old.tag.clone(), new_first.seq);
    new.ack(new_first.seq - 1);
    new.ack(u64::MAX);
    for frame in new.roundtrip() {
        assert!(
            frame.chunks.is_empty() && frame.transfers.is_empty(),
            "{frame:?}"
        );
    }
    // The old connection's delayed ACK continues only its own transfer. The replacement's
    // arrival did not clear the old display, which would have restarted it.
    old.ack(old_first.seq);
    let mut continued = Vec::new();
    while !continued
        .last()
        .is_some_and(|frame: &Carried| !frame.transfers.is_empty())
    {
        let frame = old.frame();
        old.ack(frame.seq);
        continued.push(frame);
    }
    assert_rest_of_first_replacement(&continued);
    assert_eq!(old.image_shades(), [1]);
    old.send(Client::NativeRenderRequest(caps::Request::Withdraw));
    drop(old);
    for frame in new.roundtrip() {
        assert!(
            frame.chunks.is_empty() && frame.transfers.is_empty(),
            "{frame:?}"
        );
    }
    // The replacement's own ACK continues its transfer where its first frame left it.
    assert_rest_of_first_replacement(&new.complete());
    assert_eq!(new.image_shades(), [1]);
    assert_eq!(grid(&new.state), size);
    replace(&fixture, &mut text, 2);
    ansi.finish();
}

/// A placement's cell within its pane's content, its source size and the pane's origin.
pub(super) type Placed = ((u16, u16), (u32, u32), (u16, u16));

/// The placement's cell relative to its owning pane's content, its source rect, and the
/// owning pane's origin, as `state` shows them.
pub(super) fn placed(state: &TerminalState) -> Vec<Placed> {
    let geometry = state.geometry();
    state
        .graphics()
        .placements()
        .filter_map(|p| {
            let (x, y) = (u16::try_from(p.cell_x).ok()?, u16::try_from(p.cell_y).ok()?);
            let pane = geometry.image_owner_at(x, y)?;
            Some((
                (x - pane.content_x(), y - pane.content_y()),
                (p.source_width, p.source_height),
                (pane.x, pane.y),
            ))
        })
        .collect()
}

pub(super) fn placed_shade(state: &TerminalState) -> Vec<u8> {
    state
        .graphics()
        .placements()
        .filter_map(|p| state.graphics().image(p.image_id))
        .map(|image| image.pixels[0])
        .collect()
}

#[test]
fn render_negotiation_composes_graphics_for_two_native_sizes_and_ansi() {
    let fixture = start_images("scene");
    // The text-profile reader fixes the session cell at 8x16 and releases the fixture.
    let _text = text_viewer(&fixture);
    let ansi = AnsiViewer::attach_with_graphics(&fixture);
    // A content barrier: the screen applied the Kitty answer before the images are sent. A
    // changed answer also re-renders every tab, so a raced gate still converges.
    // Native viewers take Kitty support from their agreement and log no probe answer.
    wait_until("the ANSI client's Kitty answer", || {
        let log = fixture.log_text();
        log.lines()
            .any(|line| line.contains("kitty graphics: client") && line.contains("probe=true"))
            .then_some(())
    });
    // The session is as large as its smallest interactive client: a small portable viewer
    // sizes the tab, and the shared viewer and a larger portable one see it centered.
    let (mut small, first) = PortableViewer::attach_sized(
        &fixture,
        Size {
            rows: 30,
            cols: 100,
        },
    );
    small.state.set_cell_size(8, 16);
    small.ack(first.seq);
    let (mut local, first) = SharedViewer::attach(&fixture);
    local.state.set_cell_size(8, 16);
    local.ack(first.seq);
    let (mut large, first) = PortableViewer::attach_sized(
        &fixture,
        Size {
            rows: 50,
            cols: 140,
        },
    );
    large.state.set_cell_size(8, 16);
    large.ack(first.seq);
    let from = ansi.seen_len();
    trigger(&fixture, "scene-1");
    small.frames_until("SCENE-SENT");
    small.ack(small.last);
    local.frames_until("SCENE-SENT");
    local.ack(local.last);
    large.frames_until("SCENE-SENT");
    large.ack(large.last);

    // Each native viewer shows the image at the same place in its pane, wherever its
    // presentation puts the pane, and the Sixel beside it.
    let at_small = placed(&small.state);
    assert_eq!(at_small.len(), 1, "{at_small:?}");
    let (cell, source, small_pane) = at_small[0];
    assert_eq!(source, (32, 32));
    for (name, state, offset) in [
        ("shared", &local.state, ((120 - 100) / 2, (40 - 30) / 2)),
        (
            "large portable",
            &large.state,
            ((140 - 100) / 2, (50 - 30) / 2),
        ),
    ] {
        let at = placed(state);
        assert_eq!(at.len(), 1, "{name}: {at:?}");
        assert_eq!((at[0].0, at[0].1), (cell, source), "{name}");
        assert_eq!(
            at[0].2,
            (small_pane.0 + offset.0, small_pane.1 + offset.1),
            "{name}: the pane is offset by the centered presentation"
        );
    }
    for state in [&small.state, &local.state, &large.state] {
        assert!(state.sixels().chunks().next().is_some());
    }

    // The ANSI host gets the Kitty transmit and placement and the Sixel.
    ansi.wait_render_matching("the Kitty image and the Sixel", from, |content| {
        content.contains("\u{1b}_Ga=t")
            && content.contains("\u{1b}_Ga=p")
            && content.contains("\u{1b}P")
    });

    // A replacement: each native viewer drops the stale placement and shows the new raster;
    // the ANSI host deletes the old image before the new transmit.
    let from = ansi.seen_len();
    trigger(&fixture, "scene-2");
    small.frames_until("SCENE-REPLACED");
    small.ack(small.last);
    local.frames_until("SCENE-REPLACED");
    local.ack(local.last);
    large.frames_until("SCENE-REPLACED");
    large.ack(large.last);
    for state in [&small.state, &local.state, &large.state] {
        assert_eq!(placed_shade(state), [2], "one placement, the new raster");
        assert_eq!(placed(state).len(), 1);
    }
    let replaced = ansi.wait_render_matching("the replacement", from, |content| {
        content
            .find("\u{1b}_Ga=d")
            .is_some_and(|delete| content[delete..].contains("\u{1b}_Ga=t"))
    });
    assert!(replaced.contains("\u{1b}_Ga=p"), "{replaced:?}");
    ansi.finish();
}

#[test]
fn pane_grid_tagged_metric_echo_and_reconnect() {
    use yinz_types::{mouse::MouseEvent, position::Position};
    let fixture = start_images("mouse");
    let mut offer = caps::Offer::reader(None);
    offer.features |= caps::PANE_GRIDS;
    let mut previous: Option<Vec<u8>> = None;
    for count in 1..=2 {
        let (mut stream, tag) = advertised_attachment(&fixture);
        send_tagged(
            &mut stream,
            &tag,
            Client::NativeRenderRequest(caps::Request::Offer(offer.clone())),
        );
        let mut state = TerminalState::new(40, 120);
        let mut sent = 0;
        let deadline = Instant::now() + BUDGET;
        let mut mouse = loop {
            assert!(Instant::now() < deadline, "waiting for metric echo");
            match server_message(&read_packet(&mut stream)) {
                Server::NativeRenderResult(caps::Decision::Selected(a)) => {
                    assert_ne!(a.features & caps::PANE_GRIDS, 0);
                    state.negotiate(a, None)
                },
                Server::RenderFrame { frame } => {
                    let view = decode(&frame).unwrap();
                    let seq = state.apply_frame(&frame).unwrap().seq;
                    send_tagged(&mut stream, &tag, Client::RenderFrameAck { seq });
                    let Some(g) = view.pane_grids else { continue };
                    if g.metrics.revision != 0 {
                        if !shows(&state, "MOUSE-READY") {
                            continue;
                        }
                        let panes = &state.geometry().panes;
                        let index = panes.iter().position(|p| p.focused()).unwrap();
                        let pane = &g.panes[index];
                        let rect = state.geometry().panes[index];
                        break yinz_types::structured_render::PaneMouse {
                            epoch: g.metrics.epoch,
                            revision: g.metrics.revision,
                            token: pane.token,
                            dx: 1,
                            dy: 2,
                            event: MouseEvent::new_left_press_event(Position::new(
                                i32::from(rect.content_y()) + 2,
                                rect.content_x() + 2,
                            )),
                        };
                    }
                    if sent == 0 {
                        send_tagged(
                            &mut stream,
                            &tag,
                            Client::TerminalPixelDimensions {
                                pixel_dimensions: PixelDimensions {
                                    character_cell_size: Some(SizeInPixels {
                                        width: 8,
                                        height: 16,
                                    }),
                                    ..Default::default()
                                },
                            },
                        )
                    }
                    sent += 1;
                    send_tagged(
                        &mut stream,
                        &tag,
                        Client::PaneMetrics(yinz_types::structured_render::PaneMetrics {
                            epoch: g.metrics.epoch,
                            revision: sent,
                            normal: (8, 16),
                            scaled: yinz_types::structured_render::ScaledCells::compact((6, 13)),
                        }),
                    );
                },
                Server::Exit { exit_reason } => panic!("{exit_reason:?}"),
                _ => {},
            }
        };
        if let Some(old) = previous {
            assert_ne!(tag, old);
            // Same current binding, different attachment and column. A leaked press changes the count.
            send_tagged(&mut stream, &old, Client::PaneMouse(mouse));
            send_tagged(
                &mut stream,
                &old,
                Client::NativeRenderRequest(caps::Request::Withdraw),
            );
        }
        let point = mouse.event.position;
        mouse.event = MouseEvent::new_left_press_event(Position::new(
            point.line() as i32,
            point.column() as u16 + 1,
        ));
        send_tagged(&mut stream, &tag, Client::PaneMouse(mouse));
        mouse.event = MouseEvent::new_left_release_event(mouse.event.position);
        send_tagged(&mut stream, &tag, Client::PaneMouse(mouse));
        while !shows(&state, &format!("PRESS-{count}:0;4;3M")) {
            assert!(Instant::now() < deadline, "waiting for pane mouse delivery");
            match server_message(&read_packet(&mut stream)) {
                Server::RenderFrame { frame } => {
                    let seq = state.apply_frame(&frame).unwrap().seq;
                    send_tagged(&mut stream, &tag, Client::RenderFrameAck { seq });
                    assert!(!shows(&state, "0;3;3M"), "foreign press reached the pane");
                },
                Server::Exit { exit_reason } => panic!("{exit_reason:?}"),
                _ => {},
            }
        }
        previous = Some(tag);
    }
    let (mut legacy, _) = advertised_attachment(&fixture);
    send(
        &mut legacy,
        Client::NativeRenderRequest(caps::Request::Offer(offer)),
    );
    let mut selected = false;
    loop {
        match server_message(&read_packet(&mut legacy)) {
            Server::NativeRenderResult(caps::Decision::Selected(a)) => {
                assert_eq!(a.features & caps::PANE_GRIDS, 0);
                selected = true;
            },
            Server::RenderFrame { frame } => {
                assert!(selected);
                assert!(decode(&frame).unwrap().pane_grids.is_none());
                break;
            },
            Server::Exit { exit_reason } => panic!("{exit_reason:?}"),
            _ => {},
        }
    }
}
