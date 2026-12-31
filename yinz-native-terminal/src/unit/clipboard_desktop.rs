//! Isolated real-desktop reads: a private headless sway with a rootful Xwayland.
//! Run explicitly, since they need sway and Xwayland on PATH:
//! `cargo x test -- -p yinz-native-terminal --run-ignored only -E 'test(/::desktop_tests::native_/)'`
use super::super::*;
use crate::input::clipboard_context::DesktopContext;
use std::{
    io::BufRead,
    sync::{Arc, Mutex},
};
use x11rb::{
    connection::Connection,
    protocol::{
        xproto::{
            AtomEnum, ChangeWindowAttributesAux, ConnectionExt, CreateWindowAux, EventMask,
            PropMode, Property, SelectionNotifyEvent, SelectionRequestEvent, WindowClass,
            SELECTION_NOTIFY_EVENT,
        },
        Event,
    },
    rust_connection::RustConnection,
};

/// The real reader entry, reached through the real builder.
const READER: &str = "input::clipboard_helper::tests::clipboard_reader_stub_run";
const WAYLAND_OWNER: &str =
    "input::clipboard_helper::selection::desktop_tests::clipboard_owner_stub_wayland";
const CAPTURE: Duration = Duration::from_secs(4);
const START: Duration = Duration::from_secs(20);

fn wait_for<T>(what: &str, timeout: Duration, mut observe: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + timeout;
    loop {
        if let Some(found) = observe() {
            return found;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Kills its process on drop, including a stopped one.
struct Owned(Child);

impl Drop for Owned {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Fixture {
    runtime: tempfile::TempDir,
    wayland: PathBuf,
    display: String,
    // Dropped in order: Xwayland before its compositor.
    _xwayland: Owned,
    _sway: Owned,
}

impl Fixture {
    fn start() -> Self {
        let runtime = tempfile::Builder::new()
            .prefix("yinz-desktop-")
            .tempdir()
            .unwrap();
        let config = runtime.path().join("sway.cfg");
        std::fs::write(&config, "xwayland disable\n").unwrap();
        let path = std::env::var_os("PATH").unwrap_or_default();
        let sway = Owned(
            Command::new("sway")
                .arg("-c")
                .arg(&config)
                .env_clear()
                .env("PATH", &path)
                .env("HOME", runtime.path())
                .env("XDG_RUNTIME_DIR", runtime.path())
                .env("WLR_BACKENDS", "headless")
                .env("WLR_RENDERER", "pixman")
                .env("WLR_LIBINPUT_NO_DEVICES", "1")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("start headless sway"),
        );
        let wayland = wait_for("the sway socket", START, || {
            std::fs::read_dir(runtime.path())
                .ok()?
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .find(|path| {
                    let name = path.file_name().unwrap().to_string_lossy();
                    name.starts_with("wayland-") && !name.ends_with(".lock")
                })
        });
        // Xwayland reports the free display it chose on stdout once it accepts clients.
        let mut xwayland = Command::new("Xwayland")
            .args(["-displayfd", "1", "-noreset"])
            .env_clear()
            .env("PATH", &path)
            .env("XDG_RUNTIME_DIR", runtime.path())
            .env("WAYLAND_DISPLAY", &wayland)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start Xwayland");
        let stdout = xwayland.stdout.take().unwrap();
        let xwayland = Owned(xwayland);
        let display = line_within(stdout, START, |line| {
            line.trim().parse::<u32>().ok().map(|n| format!(":{n}"))
        })
        .expect("Xwayland display");
        Self {
            runtime,
            wayland,
            display,
            _xwayland: xwayland,
            _sway: sway,
        }
    }

    fn snapshot(&self, source: Source) -> (ClipboardState, Duration) {
        let mut state = ClipboardState::unavailable();
        let started = Instant::now();
        snapshot_with_reader(
            &source,
            &ReaderProgram::libtest_helper(READER),
            started + CAPTURE,
            &mut |value| value.apply(&mut state),
        );
        (state, started.elapsed())
    }

    /// One direct correlated read, which reports why it produced no observation.
    fn read(
        &self,
        source: &Source,
        mode: Mode,
        seat: Option<&WaylandSeat>,
    ) -> Result<Body, Rejection> {
        let program = ReaderProgram::libtest_helper(READER);
        request_reply(
            |budget| source.reader(&program, mode, budget),
            mode,
            &source.desktop(),
            seat,
            None,
            Instant::now() + CAPTURE / 2,
        )
    }

    fn x11(&self) -> (ClipboardState, Duration) {
        self.snapshot(Source::X11(self.display.clone().into()))
    }

    fn wayland(&self) -> (ClipboardState, Duration) {
        self.snapshot(Source::Wayland(self.wayland.clone()))
    }

    // arboard uses the process environment. Give the window its own private display.
    fn paste(&self, context: Option<DesktopContext>) {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "window::tests::deferred_paste::desktop_window",
                "--include-ignored",
                "--nocapture",
            ])
            .env(
                "YINZ_TEST_PASTE_CONTEXT",
                serde_json::to_string(&context).unwrap(),
            )
            .env("XDG_RUNTIME_DIR", self.runtime.path())
            .env_remove("WAYLAND_SOCKET");
        if matches!(context, Some(DesktopContext::X11 { .. })) {
            command
                .env("DISPLAY", &self.display)
                .env_remove("WAYLAND_DISPLAY");
        } else {
            command
                .env("WAYLAND_DISPLAY", &self.wayland)
                .env_remove("DISPLAY");
        }
        let mut window = Owned(command.stdout(Stdio::piped()).spawn().unwrap());
        let status = wait_for("the window to finish pasting", START, || {
            window.0.try_wait().unwrap()
        });
        let output = std::io::read_to_string(window.0.stdout.take().unwrap()).unwrap();
        assert!(status.success() && output.contains("1 passed"), "{output}");
    }

    /// Start a Wayland data-control owner process and wait until it offers `mime`.
    fn own_wayland(&self, primary: bool, mime: &str, data: OwnerData) -> Owned {
        let mut owner = Command::new(std::env::current_exe().unwrap());
        owner
            .args(["--exact", WAYLAND_OWNER, "--include-ignored", "--nocapture"])
            .env("WAYLAND_DISPLAY", &self.wayland)
            .env("XDG_RUNTIME_DIR", self.runtime.path())
            .env("YINZ_TEST_OWNER_PRIMARY", if primary { "1" } else { "" })
            .env("YINZ_TEST_OWNER_MIME", mime)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        match data {
            OwnerData::Text(text) => owner.env("YINZ_TEST_OWNER_TEXT", text),
            OwnerData::Repeat(count) => owner.env("YINZ_TEST_OWNER_REPEAT", count.to_string()),
        };
        let mut owner = owner.spawn().unwrap();
        let stdout = owner.stdout.take().unwrap();
        let owner = Owned(owner);
        line_within(stdout, START, |line| (line == "owner-ready").then_some(()))
            .expect("Wayland owner ready");
        owner
    }

    fn stall_wayland(&self) -> Owned {
        let owner = self.own_wayland(
            false,
            "text/plain;charset=utf-8",
            OwnerData::Text("never sent"),
        );
        // SAFETY: kill takes plain integers and the owner is this test's child.
        assert_eq!(
            unsafe { libc::kill(owner.0.id() as libc::pid_t, libc::SIGSTOP) },
            0
        );
        owner
    }
}

enum OwnerData {
    Text(&'static str),
    Repeat(usize),
}

/// The first line of `output` that `parse` accepts, read on a helper thread.
fn line_within<T: Send + 'static>(
    output: impl std::io::Read + Send + 'static,
    timeout: Duration,
    parse: impl Fn(&str) -> Option<T> + Send + 'static,
) -> Option<T> {
    let (found, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(output).lines() {
            let Ok(line) = line else { return };
            if let Some(value) = parse(&line) {
                let _ = found.send(value);
                return;
            }
        }
    });
    receive.recv_timeout(timeout).ok()
}

fn text(value: &ClipboardText) -> Option<&str> {
    match value {
        ClipboardText::Text(text) => Some(text),
        _ => None,
    }
}

/// Serves a Wayland selection until the test kills it.
#[test]
#[ignore = "clipboard owner re-exec helper"]
fn clipboard_owner_stub_wayland() {
    use wl_clipboard_rs::{
        copy::{self, MimeType, Options, Seat, ServeRequests},
        paste,
    };
    let primary = std::env::var("YINZ_TEST_OWNER_PRIMARY").unwrap() == "1";
    let mime = std::env::var("YINZ_TEST_OWNER_MIME").unwrap();
    let data = match std::env::var("YINZ_TEST_OWNER_REPEAT") {
        Ok(count) => "x".repeat(count.parse().unwrap()).into_bytes(),
        Err(_) => std::env::var("YINZ_TEST_OWNER_TEXT").unwrap().into_bytes(),
    };
    let (clipboard, offered) = if primary {
        (copy::ClipboardType::Primary, paste::ClipboardType::Primary)
    } else {
        (copy::ClipboardType::Regular, paste::ClipboardType::Regular)
    };
    let mut options = Options::new();
    options
        .foreground(true)
        .clipboard(clipboard)
        .seat(Seat::All)
        .serve_requests(ServeRequests::Unlimited)
        .omit_additional_text_mime_types(mime != "text/plain;charset=utf-8");
    let prepared = options
        .prepare_copy(
            copy::Source::Bytes(data.into_boxed_slice()),
            MimeType::Specific(mime.clone()),
        )
        .unwrap();
    // The selection is set once the serving loop flushes. Report readiness when a
    // separate connection sees the offer.
    std::thread::spawn(move || loop {
        if paste::get_mime_types(offered, paste::Seat::Unspecified)
            .is_ok_and(|offers| offers.contains(&mime))
        {
            println!("owner-ready");
            std::io::stdout().flush().unwrap();
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    });
    prepared.serve().unwrap();
    block_forever();
}

fn block_forever() -> ! {
    loop {
        std::thread::park();
    }
}

/// How an X11 owner answers each SelectionRequest.
#[derive(Clone)]
enum Answer {
    /// UTF8_STRING text; every other target is refused.
    Text(Vec<u8>),
    Plain(Vec<u8>),
    /// Refuse every text target, as an image-only owner does.
    Refuse,
    /// Answer UTF8_STRING with a complete image/png property, then
    /// text/plain;charset=utf-8 with this text.
    WrongTypeFirst(Vec<u8>),
    /// Start INCR for UTF8_STRING, then change the chunk type mid-stream.
    IncrTypeChange,
    /// Never answer.
    Stall,
}

/// Own `selection` on `display` and answer from a thread. Returns the names of the
/// targets requested so far.
fn own_x11(display: &str, selection: &[u8], answer: Answer) -> Arc<Mutex<Vec<String>>> {
    let (connection, screen) = x11rb::connect(Some(display)).unwrap();
    let window = connection.generate_id().unwrap();
    let root = connection.setup().roots[screen].root;
    connection
        .create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )
        .unwrap()
        .check()
        .unwrap();
    let atom = |name: &[u8]| {
        connection
            .intern_atom(false, name)
            .unwrap()
            .reply()
            .unwrap()
            .atom
    };
    let selection = atom(selection);
    connection
        .set_selection_owner(window, selection, x11rb::CURRENT_TIME)
        .unwrap()
        .check()
        .unwrap();
    let owner = connection
        .get_selection_owner(selection)
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(owner.owner, window);
    let atoms = Atoms {
        utf8: atom(b"UTF8_STRING"),
        plain_utf8: atom(b"text/plain;charset=utf-8"),
        png: atom(b"image/png"),
        plain: atom(b"text/plain"),
        incr: atom(b"INCR"),
    };
    let requested = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&requested);
    // The thread ends when the fixture stops Xwayland.
    std::thread::spawn(move || {
        let _ = serve_x11(&connection, &atoms, &answer, &log);
    });
    requested
}

struct Atoms {
    utf8: u32,
    plain_utf8: u32,
    plain: u32,
    png: u32,
    incr: u32,
}

/// Remaining INCR chunks and the request whose property they go to.
struct Incr {
    request: SelectionRequestEvent,
    chunks: Vec<(u32, &'static [u8])>,
}

fn serve_x11(
    connection: &RustConnection,
    atoms: &Atoms,
    answer: &Answer,
    log: &Mutex<Vec<String>>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut incr: Option<Incr> = None;
    loop {
        match connection.wait_for_event()? {
            Event::SelectionRequest(request) => {
                let name = connection.get_atom_name(request.target)?.reply()?.name;
                log.lock().unwrap().push(String::from_utf8(name)?);
                let reply = |type_: u32,
                             format: u8,
                             data: &[u8]|
                 -> Result<(), Box<dyn std::error::Error>> {
                    connection.change_property(
                        PropMode::REPLACE,
                        request.requestor,
                        request.property,
                        type_,
                        format,
                        (data.len() / usize::from(format / 8)) as u32,
                        data,
                    )?;
                    notify(connection, &request, request.property)
                };
                match answer {
                    Answer::Text(text) if request.target == atoms.utf8 => {
                        reply(atoms.utf8, 8, text)?
                    },
                    Answer::Plain(text) if request.target == atoms.plain => {
                        reply(atoms.plain, 8, text)?
                    },
                    Answer::WrongTypeFirst(_) if request.target == atoms.utf8 => {
                        reply(atoms.png, 8, b"\x89PNG")?
                    },
                    Answer::WrongTypeFirst(text) if request.target == atoms.plain_utf8 => {
                        reply(atoms.plain_utf8, 8, text)?
                    },
                    Answer::IncrTypeChange if request.target == atoms.utf8 => {
                        connection.change_window_attributes(
                            request.requestor,
                            &ChangeWindowAttributesAux::new()
                                .event_mask(EventMask::PROPERTY_CHANGE),
                        )?;
                        reply(atoms.incr, 32, &4_u32.to_ne_bytes())?;
                        let latin = u32::from(AtomEnum::STRING);
                        incr = Some(Incr {
                            request,
                            chunks: vec![(atoms.utf8, b"ab"), (latin, b"cd"), (latin, b"")],
                        });
                    },
                    Answer::Stall => {},
                    _ => notify(connection, &request, x11rb::NONE)?,
                }
            },
            // The requestor deleted the property: write the next chunk.
            Event::PropertyNotify(event) if event.state == Property::DELETE => {
                if let Some(Incr { request, chunks }) = &mut incr
                    && event.window == request.requestor
                    && event.atom == request.property
                    && !chunks.is_empty()
                {
                    let (type_, data) = chunks.remove(0);
                    connection.change_property(
                        PropMode::REPLACE,
                        request.requestor,
                        request.property,
                        type_,
                        8,
                        data.len() as u32,
                        data,
                    )?;
                    connection.flush()?;
                }
            },
            _ => {},
        }
    }
}

fn notify(
    connection: &RustConnection,
    request: &SelectionRequestEvent,
    property: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    let event = SelectionNotifyEvent {
        response_type: SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: request.time,
        requestor: request.requestor,
        selection: request.selection,
        target: request.target,
        property,
    };
    connection.send_event(false, request.requestor, EventMask::NO_EVENT, event)?;
    connection.flush()?;
    Ok(())
}

#[test]
#[ignore = "requires headless sway and Xwayland"]
fn native_capture_desktop_x11_text_targets_and_competing_owners() {
    let desktop = Fixture::start();
    let (state, _) = desktop.x11();
    assert!(matches!(state.regular, ClipboardText::Absent));
    assert!(matches!(state.primary, ClipboardText::Absent));

    // Competing owners: each selection keeps its own owner and value.
    own_x11(
        &desktop.display,
        b"CLIPBOARD",
        Answer::Text(b"regular \xc3\xa9".to_vec()),
    );
    own_x11(
        &desktop.display,
        b"PRIMARY",
        Answer::Text(b"primary".to_vec()),
    );
    let (state, _) = desktop.x11();
    assert_eq!(text(&state.regular), Some("regular é"));
    assert_eq!(text(&state.primary), Some("primary"));

    own_x11(&desktop.display, b"CLIPBOARD", Answer::Text(Vec::new()));
    let (state, _) = desktop.x11();
    assert_eq!(text(&state.regular), Some(""));

    // An image-only owner refuses every text target.
    let requested = own_x11(&desktop.display, b"CLIPBOARD", Answer::Refuse);
    let (state, _) = desktop.x11();
    assert!(matches!(state.regular, ClipboardText::Indeterminate));
    assert_eq!(
        requested.lock().unwrap().len(),
        6,
        "every text target was tried"
    );

    // A complete wrong-typed answer falls through to the next supported target.
    let requested = own_x11(
        &desktop.display,
        b"CLIPBOARD",
        Answer::WrongTypeFirst(b"fallback".to_vec()),
    );
    let (state, _) = desktop.x11();
    assert_eq!(text(&state.regular), Some("fallback"));
    assert_eq!(
        *requested.lock().unwrap(),
        ["UTF8_STRING", "text/plain;charset=utf-8"]
    );

    // After INCR began, a type change ends the read without another target.
    let requested = own_x11(&desktop.display, b"CLIPBOARD", Answer::IncrTypeChange);
    let (state, _) = desktop.x11();
    assert!(matches!(state.regular, ClipboardText::Indeterminate));
    assert_eq!(*requested.lock().unwrap(), ["UTF8_STRING"]);
    assert_eq!(text(&state.primary), Some("primary"));
}

#[test]
#[ignore = "requires headless sway and Xwayland"]
fn native_capture_desktop_x11_oversized_and_stalled_owners_degrade_one_selection() {
    let desktop = Fixture::start();
    own_x11(
        &desktop.display,
        b"PRIMARY",
        Answer::Text(b"primary".to_vec()),
    );
    own_x11(
        &desktop.display,
        b"CLIPBOARD",
        Answer::Text(vec![b'x'; MAX_RESUME_BYTES + 1]),
    );
    let (state, _) = desktop.x11();
    assert!(matches!(state.regular, ClipboardText::Indeterminate));
    assert_eq!(text(&state.primary), Some("primary"));

    let requested = own_x11(&desktop.display, b"CLIPBOARD", Answer::Stall);
    let (state, elapsed) = desktop.x11();
    assert!(matches!(state.regular, ClipboardText::Indeterminate));
    assert_eq!(text(&state.primary), Some("primary"));
    assert!(elapsed < CAPTURE + REAP_MARGIN, "{elapsed:?}");
    assert_eq!(*requested.lock().unwrap(), ["UTF8_STRING"]);
    // The owner never answers inside the reader's deadline-aware loop.
    let source = Source::X11(desktop.display.clone().into());
    assert_eq!(
        desktop.read(&source, Mode::Regular, None).err(),
        Some(Rejection::Deadline)
    );

    // A later capture succeeds once a responsive owner holds the selection.
    own_x11(
        &desktop.display,
        b"CLIPBOARD",
        Answer::Text(b"later".to_vec()),
    );
    let (state, _) = desktop.x11();
    assert_eq!(text(&state.regular), Some("later"));
    assert_eq!(text(&state.primary), Some("primary"));
}

#[test]
#[ignore = "requires headless sway and Xwayland"]
fn native_capture_desktop_wayland_text_offers_and_competing_owners() {
    let desktop = Fixture::start();
    let (state, _) = desktop.wayland();
    assert!(matches!(state.regular, ClipboardText::Absent));
    assert!(matches!(state.primary, ClipboardText::Absent));

    let text_mime = "text/plain;charset=utf-8";
    let _regular = desktop.own_wayland(false, text_mime, OwnerData::Text("regular é"));
    let _primary = desktop.own_wayland(true, text_mime, OwnerData::Text("primary"));
    let (state, _) = desktop.wayland();
    assert_eq!(text(&state.regular), Some("regular é"));
    assert_eq!(text(&state.primary), Some("primary"));

    let _empty = desktop.own_wayland(false, text_mime, OwnerData::Text(""));
    let (state, _) = desktop.wayland();
    assert_eq!(text(&state.regular), Some(""));

    let _image = desktop.own_wayland(false, "image/png", OwnerData::Text("\u{89}PNG"));
    let (state, _) = desktop.wayland();
    assert!(matches!(state.regular, ClipboardText::Indeterminate));
    assert_eq!(text(&state.primary), Some("primary"));
}

#[test]
#[ignore = "requires headless sway and Xwayland"]
fn native_capture_desktop_wayland_oversized_and_stalled_owners_degrade_one_selection() {
    let desktop = Fixture::start();
    let text_mime = "text/plain;charset=utf-8";
    let _primary = desktop.own_wayland(true, text_mime, OwnerData::Text("primary"));
    let _oversized = desktop.own_wayland(false, text_mime, OwnerData::Repeat(MAX_RESUME_BYTES + 1));
    let (state, _) = desktop.wayland();
    assert!(matches!(state.regular, ClipboardText::Indeterminate));
    assert_eq!(text(&state.primary), Some("primary"));

    // The stopped owner keeps its offer but never writes the transfer pipe.
    let stalled = desktop.stall_wayland();
    let (state, elapsed) = desktop.wayland();
    assert!(matches!(state.regular, ClipboardText::Indeterminate));
    assert_eq!(text(&state.primary), Some("primary"));
    assert!(elapsed < CAPTURE + REAP_MARGIN, "{elapsed:?}");
    let source = Source::Wayland(desktop.wayland.clone());
    let Ok(Body::Seat(Some(seat))) = desktop.read(&source, Mode::WaylandSeat, None) else {
        panic!("the isolated compositor has one seat");
    };
    assert_eq!(
        desktop.read(&source, Mode::Regular, Some(&seat)).err(),
        Some(Rejection::Deadline)
    );

    let _later = desktop.own_wayland(false, text_mime, OwnerData::Text("later"));
    let (state, _) = desktop.wayland();
    assert_eq!(text(&state.regular), Some("later"));
    assert_eq!(text(&state.primary), Some("primary"));
    drop(stalled);
}

#[test]
#[ignore = "requires headless sway and Xwayland"]
fn native_paste_desktop_x11_stalled_owner() {
    let desktop = Fixture::start();
    let requests = own_x11(&desktop.display, b"CLIPBOARD", Answer::Stall);
    desktop.paste(Some(DesktopContext::X11 {
        display: desktop.display.clone(),
    }));
    assert!(!requests.lock().unwrap().is_empty());
}

#[test]
#[ignore = "requires headless sway and Xwayland"]
fn native_paste_desktop_wayland_stalled_owner() {
    let desktop = Fixture::start();
    let source = Source::Wayland(desktop.wayland.clone());
    let Ok(Body::Seat(Some(seat))) = desktop.read(&source, Mode::WaylandSeat, None) else {
        panic!("the isolated compositor has one seat");
    };
    let _stalled = desktop.stall_wayland();
    desktop.paste(Some(DesktopContext::Wayland {
        socket: desktop.wayland.clone(),
        seat,
        primary: true,
    }));
}

#[test]
#[ignore = "requires headless sway and Xwayland"]
fn native_paste_desktop_refused_binding_stalled_owner() {
    let desktop = Fixture::start();
    let _stalled = desktop.stall_wayland();
    desktop.paste(None);
}

#[test]
#[ignore = "requires headless sway and Xwayland"]
fn native_paste_desktop_single_format_text_fallbacks_are_paste_only() {
    let desktop = Fixture::start();
    let program = PathBuf::from(std::env::var_os("YINZ_TEST_WORKER_BINARY").unwrap());
    let read = |context: &DesktopContext, primary, publisher| {
        read_selection(
            Some(context),
            &program,
            primary,
            publisher,
            Instant::now() + TIMEOUT,
        )
    };
    let x11 = DesktopContext::X11 {
        display: desktop.display.clone(),
    };
    own_x11(
        &desktop.display,
        b"CLIPBOARD",
        Answer::Plain(b"plain".to_vec()),
    );
    assert_eq!(text(&read(&x11, false, false)), Some("plain"));
    assert!(matches!(
        read(&x11, false, true),
        ClipboardText::Indeterminate
    ));
    own_x11(&desktop.display, b"CLIPBOARD", Answer::Plain(vec![0xff]));
    assert!(matches!(
        read(&x11, false, false),
        ClipboardText::Indeterminate
    ));

    let source = Source::Wayland(desktop.wayland.clone());
    let Ok(Body::Seat(Some(seat))) = desktop.read(&source, Mode::WaylandSeat, None) else {
        panic!("the isolated compositor has one seat");
    };
    let wayland = DesktopContext::Wayland {
        socket: desktop.wayland.clone(),
        seat,
        primary: true,
    };
    let uri = "file:///tmp/café";
    let _owner = desktop.own_wayland(true, "text/uri-list", OwnerData::Text(uri));
    assert_eq!(text(&read(&wayland, true, false)), Some(uri));
    assert!(matches!(
        read(&wayland, true, true),
        ClipboardText::Indeterminate
    ));
}
