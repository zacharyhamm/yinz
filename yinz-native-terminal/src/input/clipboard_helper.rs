//! Isolated read-only desktop clipboard acquisition.
//!
//! One capture deadline governs executable preparation, launch, provider reads,
//! reply validation and cleanup. Each reader is supervised before exec: it runs in
//! its own process group with resource limits and a wall-clock timer, and on Linux
//! it dies with the thread that spawned it. Parents speak a versioned protocol that
//! correlates every reply with its request. The shipped two-argument entry keeps the
//! original wire format for older parents.

#[cfg(target_os = "linux")]
use super::clipboard::ClipboardRead;
use super::clipboard::REAP_MARGIN;
#[cfg(any(test, target_os = "macos"))]
use crate::resume::ClipboardState;
use crate::resume::ClipboardText;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};
use yinz_client::update::resume::MAX_RESUME_BYTES;
use yinz_runtime::errors::prelude::*;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
mod selection;

pub const ARG: &str = "--native-clipboard-reader";
/// Deadline of the shipped two-argument entry, which receives no budget.
pub(super) const TIMEOUT: Duration = Duration::from_secs(3);
/// Version of the correlated request and reply, selected by the third argument.
pub(crate) const PROTOCOL: u32 = 2;
/// Time the reader leaves the parent to receive and validate its reply.
const REPLY_MARGIN: Duration = Duration::from_millis(50);
/// The reader's own timer fires this long after its budget. It exceeds REPLY_MARGIN,
/// so the parent always reaches its sub-deadline before the timer can end the reader.
const TIMER_GRACE: Duration = Duration::from_millis(250);
// A record may have up to six JSON bytes per input byte before the record writer
// accounts for escaping and the other required state.
const MESSAGE_LIMIT: usize = MAX_RESUME_BYTES * 6 + 1024;
/// A frame grows by at most this much per read, never by its declared length.
const READ_CHUNK: usize = 64 * 1024;
/// Upper bound on descriptors marked close-on-exec without close_range.
const DESCRIPTOR_SCAN_LIMIT: u64 = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Mode {
    Regular,
    Primary,
    WaylandSeat,
    #[cfg(target_os = "linux")]
    PasteRegular,
    #[cfg(target_os = "linux")]
    PastePrimary,
    #[cfg(target_os = "linux")]
    ArboardRegular,
    #[cfg(target_os = "linux")]
    ArboardPrimary,
}

impl Mode {
    fn as_arg(self) -> &'static str {
        match self {
            Self::Regular => "regular",
            Self::Primary => "primary",
            Self::WaylandSeat => "wayland-seat",
            #[cfg(target_os = "linux")]
            Self::PasteRegular => "paste-regular",
            #[cfg(target_os = "linux")]
            Self::PastePrimary => "paste-primary",
            #[cfg(target_os = "linux")]
            Self::ArboardRegular => "arboard-regular",
            #[cfg(target_os = "linux")]
            Self::ArboardPrimary => "arboard-primary",
        }
    }

    fn parse(arg: &OsStr) -> Option<Self> {
        [
            Self::Regular,
            Self::Primary,
            Self::WaylandSeat,
            #[cfg(target_os = "linux")]
            Self::PasteRegular,
            #[cfg(target_os = "linux")]
            Self::PastePrimary,
            #[cfg(target_os = "linux")]
            Self::ArboardRegular,
            #[cfg(target_os = "linux")]
            Self::ArboardPrimary,
        ]
        .into_iter()
        .find(|mode| arg == mode.as_arg())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Protocol {
    /// The shipped `<mode>` entry: bare frames and the fixed TIMEOUT.
    Legacy,
    /// `<mode> 2`: a correlated request carrying the budget, and a correlated reply.
    Correlated,
}

/// Arguments after the reader flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReaderArgs {
    pub(crate) mode: Mode,
    pub(crate) protocol: Protocol,
}

/// Parse the arguments that follow the reader flag: `<mode>` or `<mode> 2`.
pub fn parse_reader_args(args: &[OsString]) -> Result<ReaderArgs> {
    let (mode, protocol) = match args {
        [] => bail!("missing private clipboard helper mode"),
        [mode] => (mode, Protocol::Legacy),
        [mode, version] if version == "2" => (mode, Protocol::Correlated),
        [_, _] => bail!("unsupported private clipboard helper protocol"),
        _ => bail!("unexpected private clipboard helper arguments"),
    };
    let mode = Mode::parse(mode).context("invalid clipboard reader selection")?;
    #[cfg(target_os = "linux")]
    if matches!(
        mode,
        Mode::PasteRegular | Mode::PastePrimary | Mode::ArboardRegular | Mode::ArboardPrimary
    ) {
        anyhow::ensure!(
            protocol == Protocol::Correlated,
            "paste requires a correlated request"
        );
    }
    Ok(ReaderArgs { mode, protocol })
}

/// The desktop whose selection a reader observes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Desktop {
    /// The X11 display name.
    X11(Vec<u8>),
    /// The absolute Wayland socket path.
    Wayland(Vec<u8>),
    MacPasteboard,
    Unknown,
}

/// The executable vnode a macOS reader must be running.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImageId {
    dev: u64,
    ino: u64,
}

// The private reader channel carries this identity for both Wayland selections.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaylandSeat {
    pub(crate) global: u32,
    pub(crate) name: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReaderRequest {
    version: u32,
    nonce: uuid::Uuid,
    mode: Mode,
    desktop: Desktop,
    seat: Option<WaylandSeat>,
    image: Option<ImageId>,
    budget_ms: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReaderReply {
    version: u32,
    nonce: uuid::Uuid,
    mode: Mode,
    desktop: Desktop,
    image: Option<ImageId>,
    body: Body,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Body {
    Text(ClipboardText),
    Seat(Option<WaylandSeat>),
}

impl Body {
    /// What a reader answers when it will not read for this request.
    fn refused(mode: Mode) -> Self {
        match mode {
            Mode::WaylandSeat => Self::Seat(None),
            _ => Self::Text(ClipboardText::Indeterminate),
        }
    }
}

/// Why a reply did not produce an observation. Every reason degrades only that
/// selection; none aborts the capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rejection {
    /// A bare reply from a reader that predates the correlated protocol.
    Unversioned,
    /// A reply from a newer or unknown protocol version.
    Version,
    /// A stale or misrouted reply.
    Nonce,
    Mode,
    Desktop,
    /// The answering process is not the pinned reader image.
    Image,
    /// An early end of stream, an oversized frame or an undecodable reply.
    Frame,
    /// The reader could not start, or failed after replying.
    Exit,
    /// The capture's sub-deadline elapsed or the reader's own timer ended it.
    Deadline,
}

/// Validate a reply frame against the request that produced it.
pub(crate) fn validate_reply(request: &ReaderRequest, payload: &[u8]) -> Result<Body, Rejection> {
    let reply = decode_reply(payload)?;
    if reply.nonce != request.nonce {
        return Err(Rejection::Nonce);
    }
    if reply.mode != request.mode {
        return Err(Rejection::Mode);
    }
    if reply.desktop != request.desktop {
        return Err(Rejection::Desktop);
    }
    if reply.image != request.image {
        return Err(Rejection::Image);
    }
    match (request.mode, reply.body) {
        (Mode::WaylandSeat, Body::Seat(seat)) => Ok(Body::Seat(seat)),
        (mode, Body::Text(text)) if mode != Mode::WaylandSeat => Ok(Body::Text(bounded(text))),
        _ => Err(Rejection::Frame),
    }
}

fn decode_reply(payload: &[u8]) -> Result<ReaderReply, Rejection> {
    #[derive(Deserialize)]
    struct Probe {
        #[serde(default)]
        version: Option<u64>,
    }
    match serde_json::from_slice::<ReaderReply>(payload) {
        Ok(reply) if reply.version == PROTOCOL => Ok(reply),
        Ok(_) => Err(Rejection::Version),
        // Classify a frame that is not a current reply without buffering it again.
        Err(_) => match serde_json::from_slice::<Probe>(payload) {
            Ok(Probe {
                version: Some(version),
            }) if version != u64::from(PROTOCOL) => Err(Rejection::Version),
            Ok(Probe { version: Some(_) }) => Err(Rejection::Frame),
            Ok(Probe { version: None }) => Err(Rejection::Unversioned),
            Err(_) if serde_json::from_slice::<serde::de::IgnoredAny>(payload).is_ok() => {
                Err(Rejection::Unversioned)
            },
            Err(_) => Err(Rejection::Frame),
        },
    }
}

/// Re-check decoded text against the record's per-selection limit.
pub(crate) fn bounded(text: ClipboardText) -> ClipboardText {
    match text {
        ClipboardText::Text(text) if text.len() > MAX_RESUME_BYTES => ClipboardText::TooLarge,
        text => text,
    }
}

/// The executable a parent launches as a reader, and any arguments that precede
/// the reader flag. Production readers have no leading arguments.
pub(crate) struct ReaderProgram {
    path: PathBuf,
    leading: Vec<OsString>,
}

impl ReaderProgram {
    pub(crate) fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            leading: Vec::new(),
        }
    }

    /// Re-execute this test binary as an ignored libtest helper. libtest treats every
    /// argument after `--` as a name filter, so the reader flag cannot select a test.
    #[cfg(test)]
    pub(crate) fn libtest_helper(name: &str) -> Self {
        Self::libtest_helper_at(
            std::env::current_exe().expect("locate test executable"),
            name,
        )
    }

    /// Run the libtest helper `name` from a copy or link of this test binary.
    #[cfg(test)]
    pub(crate) fn libtest_helper_at(path: impl Into<PathBuf>, name: &str) -> Self {
        Self {
            path: path.into(),
            leading: ["--exact", name, "--include-ignored", "--nocapture", "--"]
                .into_iter()
                .map(OsString::from)
                .collect(),
        }
    }
}

/// Build a supervised reader. Everything that needs allocation or locks happens
/// here, before fork; the hook only makes async-signal-safe calls.
pub(super) fn command(program: &ReaderProgram, mode: Mode, budget: Duration) -> Command {
    let mut command = Command::new(&program.path);
    command
        .args(&program.leading)
        .arg(ARG)
        .arg(mode.as_arg())
        .arg(PROTOCOL.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let supervision = Supervision::new(budget);
    // SAFETY: the hook calls only async-signal-safe libc functions, allocates nothing
    // and takes no locks. Its inputs were computed before fork.
    unsafe { command.pre_exec(move || supervision.before_exec()) };
    command
}

#[derive(Clone, Copy)]
struct Supervision {
    #[cfg(target_os = "linux")]
    parent: libc::pid_t,
    descriptors: u64,
    budget: Duration,
}

impl Supervision {
    fn new(budget: Duration) -> Self {
        let mut open = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: getrlimit writes one rlimit through a valid pointer.
        let descriptors = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut open) } == 0 {
            open.rlim_cur.min(DESCRIPTOR_SCAN_LIMIT)
        } else {
            DESCRIPTOR_SCAN_LIMIT
        };
        Self {
            // SAFETY: getpid has no preconditions.
            #[cfg(target_os = "linux")]
            parent: unsafe { libc::getpid() },
            descriptors,
            budget,
        }
    }

    fn before_exec(&self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        // SAFETY: prctl and getppid take plain integers. The parent-death signal is tied
        // to the spawning thread, which also reaps the reader.
        unsafe {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) != 0 {
                return Err(io::Error::last_os_error());
            }
            // The parent may have died before the signal was armed.
            if libc::getppid() != self.parent {
                libc::_exit(1);
            }
        }
        reset_alarm()?;
        mark_close_on_exec(self.descriptors);
        apply_limits(self.budget)?;
        arm_timer(self.budget + TIMER_GRACE)
    }
}

/// Let ITIMER_REAL end the reader even if the spawning thread blocked or ignored SIGALRM.
fn reset_alarm() -> io::Result<()> {
    // SAFETY: signal and sigprocmask receive a valid signal number and a local set.
    unsafe {
        if libc::signal(libc::SIGALRM, libc::SIG_DFL) == libc::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
        let mut alarm = std::mem::zeroed::<libc::sigset_t>();
        libc::sigemptyset(&mut alarm);
        libc::sigaddset(&mut alarm, libc::SIGALRM);
        if libc::sigprocmask(libc::SIG_UNBLOCK, &alarm, std::ptr::null_mut()) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Mark inherited descriptors above stderr close-on-exec. Closing them would also
/// close std's error pipe, which reports a failed exec to the parent.
fn mark_close_on_exec(scan: u64) {
    #[cfg(target_os = "linux")]
    {
        const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
        // SAFETY: close_range only changes descriptor flags.
        let marked = unsafe {
            libc::syscall(
                libc::SYS_close_range,
                3 as libc::c_uint,
                libc::c_uint::MAX,
                CLOSE_RANGE_CLOEXEC,
            )
        };
        if marked == 0 {
            return;
        }
    }
    // Kernels before 5.11 and macOS: walk the soft descriptor limit read before fork.
    for fd in 3..scan {
        let fd = fd as libc::c_int;
        // SAFETY: fcntl on a closed descriptor fails with EBADF and changes nothing.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 && flags & libc::FD_CLOEXEC == 0 {
                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }
    }
}

/// Bound the reader's resources. Values never exceed the current hard limits.
fn apply_limits(budget: Duration) -> io::Result<()> {
    let cpu = budget.as_secs() + u64::from(budget.subsec_nanos() > 0) + 1;
    let set = |resource, soft: u64, hard: u64| -> io::Result<()> {
        let mut current = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: getrlimit and setrlimit read and write one local rlimit.
        unsafe {
            if libc::getrlimit(resource, &mut current) != 0 {
                return Err(io::Error::last_os_error());
            }
            let hard = (hard as libc::rlim_t).min(current.rlim_max);
            let limit = libc::rlimit {
                rlim_cur: (soft as libc::rlim_t).min(hard),
                rlim_max: hard,
            };
            if libc::setrlimit(resource, &limit) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    };
    // macOS does not enforce RLIMIT_AS or RLIMIT_DATA. There the timer, CPU limit and
    // the parent's group kill bound a reader that AppKit makes large.
    #[cfg(target_os = "linux")]
    set(libc::RLIMIT_AS, 256 << 20, 256 << 20)?;
    set(libc::RLIMIT_CPU, cpu, cpu + 1)?;
    // AppKit and XPC open more descriptors than the X11 and Wayland clients.
    let files = if cfg!(target_os = "macos") { 256 } else { 64 };
    set(libc::RLIMIT_NOFILE, files, files)?;
    set(libc::RLIMIT_FSIZE, 0, 0)?;
    set(libc::RLIMIT_CORE, 0, 0)
}

fn arm_timer(after: Duration) -> io::Result<()> {
    let timer = libc::itimerval {
        it_interval: libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        it_value: libc::timeval {
            tv_sec: after.as_secs() as libc::time_t,
            tv_usec: after.subsec_micros() as libc::suseconds_t,
        },
    };
    // SAFETY: setitimer reads one local itimerval.
    if unsafe { libc::setitimer(libc::ITIMER_REAL, &timer, std::ptr::null_mut()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Time left on ITIMER_REAL, if a supervising parent armed it before exec.
fn timer_remaining() -> Option<Duration> {
    // SAFETY: an all-zero itimerval is valid and getitimer writes through a valid pointer.
    let mut timer = unsafe { std::mem::zeroed::<libc::itimerval>() };
    // SAFETY: as above.
    if unsafe { libc::getitimer(libc::ITIMER_REAL, &mut timer) } != 0 {
        return None;
    }
    let remaining = Duration::from_secs(timer.it_value.tv_sec.max(0) as u64)
        + Duration::from_micros(timer.it_value.tv_usec.max(0) as u64);
    (!remaining.is_zero()).then_some(remaining)
}

#[cfg(target_os = "macos")]
fn running_image_path() -> Result<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    // The kernel resolves the process's executable vnode, including after a rename.
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: proc_pidpath writes at most the supplied buffer size.
    let len = unsafe {
        libc::proc_pidpath(
            std::process::id() as i32,
            path.as_mut_ptr().cast(),
            path.len() as u32,
        )
    };
    if len <= 0 {
        return Err(io::Error::last_os_error())
            .context("locate the running native clipboard reader");
    }
    let path =
        std::ffi::CStr::from_bytes_until_nul(&path).context("read native executable path")?;
    Ok(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(
        path.to_bytes(),
    )))
}

#[cfg(target_os = "macos")]
pub(super) fn open_reader_image() -> Result<std::fs::File> {
    // Publication can exchange the path between proc_pidpath and open.
    for _ in 0..2 {
        let file =
            std::fs::File::open(running_image_path()?).context("open source clipboard reader")?;
        if matches_running_image(&file)? {
            return Ok(file);
        }
    }
    bail!("native clipboard reader changed while opening the running image")
}

#[cfg(target_os = "macos")]
fn image_id(file: &std::fs::File) -> Result<ImageId> {
    use std::os::unix::fs::MetadataExt;
    let opened = file.metadata().context("inspect source clipboard reader")?;
    Ok(ImageId {
        dev: opened.dev(),
        ino: opened.ino(),
    })
}

#[cfg(target_os = "macos")]
fn running_image_is(image: ImageId) -> bool {
    unsafe extern "C" {
        fn yinz_running_image_matches(dev: u64, ino: u64) -> bool;
    }
    // SAFETY: the helper compares integer identifiers without retaining any pointers.
    unsafe { yinz_running_image_matches(image.dev, image.ino) }
}

#[cfg(target_os = "macos")]
fn matches_running_image(file: &std::fs::File) -> Result<bool> {
    Ok(running_image_is(image_id(file)?))
}

// Run a private link to the source image. Publication and rollback exchange names,
// so compare the new link with the retained descriptor before executing it.
#[cfg(target_os = "macos")]
fn link_reader_image(source: &std::fs::File, reader: &std::path::Path) -> Result<bool> {
    use std::os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    };
    let mut path = [0u8; libc::PATH_MAX as usize];
    // SAFETY: F_GETPATH expects a writable MAXPATHLEN-sized byte buffer.
    if unsafe { libc::fcntl(source.as_raw_fd(), libc::F_GETPATH, path.as_mut_ptr()) } < 0 {
        return Ok(false);
    }
    let path = std::ffi::CStr::from_bytes_until_nul(&path).context("read pinned reader path")?;
    // A temporary directory on another volume fails with EXDEV. That capture's
    // regular pasteboard is then indeterminate.
    if std::fs::hard_link(std::ffi::OsStr::from_bytes(path.to_bytes()), reader).is_err() {
        return Ok(false);
    }
    let linked = std::fs::symlink_metadata(reader).context("inspect linked reader image")?;
    let pinned = source.metadata().context("inspect pinned reader image")?;
    if (linked.dev(), linked.ino()) == (pinned.dev(), pinned.ino()) {
        return Ok(true);
    }
    std::fs::remove_file(reader).context("discard link to a displaced reader image")?;
    Ok(false)
}

#[cfg(target_os = "linux")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    X11(std::ffi::OsString),
    Wayland(std::path::PathBuf),
    Unknown,
}

#[cfg(target_os = "linux")]
impl Source {
    fn from_env(socket: Option<std::ffi::OsString>) -> Self {
        Self::from_displays(
            std::env::var_os("DISPLAY"),
            std::env::var_os("WAYLAND_DISPLAY"),
            std::env::var_os("XDG_RUNTIME_DIR"),
            socket,
        )
    }
    fn from_displays(
        x11: Option<std::ffi::OsString>,
        wayland: Option<std::ffi::OsString>,
        runtime: Option<std::ffi::OsString>,
        socket: Option<std::ffi::OsString>,
    ) -> Self {
        match (x11, wayland, socket) {
            (Some(display), None, None) => Self::X11(display),
            (None, Some(name), None) => {
                let path = std::path::PathBuf::from(name);
                if path.is_absolute() {
                    Self::Wayland(path)
                } else if let Some(root) = runtime {
                    Self::Wayland(std::path::PathBuf::from(root).join(path))
                } else {
                    Self::Unknown
                }
            },
            _ => Self::Unknown,
        }
    }

    fn desktop(&self) -> Desktop {
        use std::os::unix::ffi::OsStrExt;
        match self {
            Self::X11(display) => Desktop::X11(display.as_bytes().to_vec()),
            Self::Wayland(path) => Desktop::Wayland(path.as_os_str().as_bytes().to_vec()),
            Self::Unknown => Desktop::Unknown,
        }
    }

    fn reader(&self, program: &ReaderProgram, mode: Mode, budget: Duration) -> Option<Command> {
        let mut cmd = command(program, mode, budget);
        cmd.env_remove("WAYLAND_SOCKET");
        if matches!(mode, Mode::ArboardRegular | Mode::ArboardPrimary) {
            // Pass both display names through for arboard's Wayland-to-X11 fallback.
            return Some(cmd);
        }
        match self {
            Self::X11(display) => {
                cmd.env("DISPLAY", display).env_remove("WAYLAND_DISPLAY");
            },
            Self::Wayland(path) => {
                cmd.env("WAYLAND_DISPLAY", path).env_remove("DISPLAY");
            },
            Self::Unknown => return None,
        }
        Some(cmd)
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn snapshot(source: &Source, deadline: Instant, publish: &mut dyn FnMut(ClipboardRead)) {
    snapshot_with_reader(
        source,
        &ReaderProgram::new("/proc/self/exe"),
        deadline,
        publish,
    )
}

#[cfg(target_os = "linux")]
fn snapshot_with_reader(
    source: &Source,
    program: &ReaderProgram,
    deadline: Instant,
    publish: &mut dyn FnMut(ClipboardRead),
) {
    let desktop = source.desktop();
    let launch = |mode: Mode, budget: Duration| source.reader(program, mode, budget);
    let seat = if matches!(source, Source::Wayland(_)) {
        // The probe may not consume the budget both offers need.
        let probe = Instant::now() + deadline.saturating_duration_since(Instant::now()) / 4;
        let mode = Mode::WaylandSeat;
        match request_reply(
            |budget| launch(mode, budget),
            mode,
            &desktop,
            None,
            None,
            probe,
        ) {
            Ok(Body::Seat(Some(seat))) => Some(seat),
            _ => return,
        }
    } else {
        None
    };
    read_offers(&launch, &desktop, seat.as_ref(), deadline, publish)
}

/// A refused binding keeps arboard's display choice. Run it in the supervised child
/// too, so a stalled pipe cannot outlive the deadline or tie up a later paste.
#[cfg(target_os = "linux")]
pub(crate) fn read_selection(
    context: Option<&super::clipboard_context::DesktopContext>,
    executable: &std::path::Path,
    primary: bool,
    publisher: bool,
    deadline: Instant,
) -> ClipboardText {
    let program = ReaderProgram::new(executable);
    // The reader inherits display names but never the window's WAYLAND_SOCKET.
    let source = context.map_or_else(|| Source::from_env(None), |ctx| ctx.source());
    let mode = match (context, primary) {
        (Some(_), false) if !publisher => Mode::PasteRegular,
        (Some(_), true) if !publisher => Mode::PastePrimary,
        (Some(_), false) => Mode::Regular,
        (Some(_), true) => Mode::Primary,
        (None, false) => Mode::ArboardRegular,
        (None, true) => Mode::ArboardPrimary,
    };
    match request_reply(
        |budget| source.reader(&program, mode, budget),
        mode,
        &source.desktop(),
        context.and_then(|ctx| ctx.seat()),
        None,
        deadline,
    ) {
        Ok(Body::Text(text)) if Instant::now() < deadline => text,
        _ => ClipboardText::Indeterminate,
    }
}

#[cfg(target_os = "linux")]
fn read_offers(
    launch: &dyn Fn(Mode, Duration) -> Option<Command>,
    desktop: &Desktop,
    seat: Option<&WaylandSeat>,
    deadline: Instant,
    publish: &mut dyn FnMut(ClipboardRead),
) {
    let half = Instant::now() + deadline.saturating_duration_since(Instant::now()) / 2;
    let read = |mode, until| match request_reply(
        |budget| launch(mode, budget),
        mode,
        desktop,
        seat,
        None,
        until,
    ) {
        Ok(Body::Text(text)) => text,
        _ => ClipboardText::Indeterminate,
    };
    publish(ClipboardRead::Regular(read(Mode::Regular, half)));
    publish(ClipboardRead::Primary(read(Mode::Primary, deadline)));
}

#[cfg(target_os = "macos")]
pub(crate) fn snapshot(deadline: Instant) -> ClipboardState {
    let regular = match read_pinned_regular(deadline) {
        Ok(Body::Text(text)) => text,
        _ => ClipboardText::Indeterminate,
    };
    ClipboardState {
        memory: false,
        regular,
        primary: ClipboardText::Unsupported,
    }
}

// Every preparation step checks the capture deadline before the next one starts.
#[cfg(target_os = "macos")]
fn read_pinned_regular(deadline: Instant) -> Result<Body, Rejection> {
    fn step<T>(deadline: Instant, result: Result<T>, failed: Rejection) -> Result<T, Rejection> {
        let value = result.map_err(|error| {
            log::debug!("prepare native clipboard reader: {error:#}");
            failed
        })?;
        remaining(deadline).map_err(|_| Rejection::Deadline)?;
        Ok(value)
    }
    remaining(deadline).map_err(|_| Rejection::Deadline)?;
    let source = step(deadline, open_reader_image(), Rejection::Image)?;
    let pinned = step(deadline, image_id(&source), Rejection::Image)?;
    let directory = step(
        deadline,
        tempfile::Builder::new()
            .prefix(".yinz-clipboard-reader-")
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()
            .context("create private clipboard reader directory"),
        Rejection::Exit,
    )?;
    let reader = directory.path().join("yinz");
    if !step(
        deadline,
        link_reader_image(&source, &reader),
        Rejection::Image,
    )? {
        return Err(Rejection::Image);
    }
    let program = ReaderProgram::new(&reader);
    let mode = Mode::Regular;
    let result = request_reply(
        |budget| Some(command(&program, mode, budget)),
        mode,
        &Desktop::MacPasteboard,
        None,
        Some(pinned),
        deadline,
    );
    // Cleanup removes one link and one directory.
    drop(directory);
    result
}

/// Run one correlated reader for `mode` and return its validated body, or the
/// reason it produced none. The reader's budget ends at least REPLY_MARGIN before
/// `until`.
fn request_reply(
    launch: impl FnOnce(Duration) -> Option<Command>,
    mode: Mode,
    desktop: &Desktop,
    seat: Option<&WaylandSeat>,
    image: Option<ImageId>,
    until: Instant,
) -> Result<Body, Rejection> {
    let result = (|| {
        let start = Instant::now();
        // Whole milliseconds, so the request's budget_ms and the reader's timer agree.
        let budget = until
            .saturating_duration_since(start)
            .checked_sub(REPLY_MARGIN)
            .map(|budget| Duration::from_millis(budget.as_millis() as u64))
            .filter(|budget| !budget.is_zero())
            .ok_or(Rejection::Deadline)?;
        let command = launch(budget).ok_or(Rejection::Desktop)?;
        let request = ReaderRequest {
            version: PROTOCOL,
            nonce: uuid::Uuid::new_v4(),
            mode,
            desktop: desktop.clone(),
            seat: seat.cloned(),
            image,
            budget_ms: budget.as_millis() as u64,
        };
        // Both of the reader's clocks start after `start`, so its own deadline is
        // never earlier than this.
        let budget_end = start + budget;
        reader_reply(command, &request, budget_end, until)
    })();
    if let Err(rejection) = result {
        log::debug!("native clipboard reader {mode:?} rejected: {rejection:?}");
    }
    result
}

fn reader_reply(
    mut command: Command,
    request: &ReaderRequest,
    budget_end: Instant,
    until: Instant,
) -> Result<Body, Rejection> {
    remaining(until).map_err(|_| Rejection::Deadline)?;
    let (mut stream, peer) = UnixStream::pair().map_err(|_| Rejection::Exit)?;
    let peer: OwnedFd = peer.into();
    // The same thread spawns and reaps the reader. Its parent-death signal follows
    // this thread, not the process.
    let spawned = command.stdin(Stdio::from(peer)).spawn();
    // The command still owns the reader's end of the channel. Close it here so a
    // reader that exits mid-frame ends the stream instead of running out the deadline.
    drop(command);
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => {
            log::debug!("start isolated clipboard reader: {error}");
            return Err(Rejection::Exit);
        },
    };
    let result = converse(&mut stream, &mut child, request, budget_end, until);
    drop(stream);
    finish(&mut child);
    result
}

fn converse(
    stream: &mut UnixStream,
    child: &mut Child,
    request: &ReaderRequest,
    budget_end: Instant,
    until: Instant,
) -> Result<Body, Rejection> {
    if send(stream, request, until).is_err() {
        return Err(failed_exchange(child, budget_end, until));
    }
    let payload =
        read_frame(stream, until).map_err(|_| failed_exchange(child, budget_end, until))?;
    let body = validate_reply(request, &payload)?;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return exit_reason(status).map(|()| body),
            Ok(None) => {},
            Err(_) => return Err(Rejection::Exit),
        }
        let left = remaining(until).map_err(|_| Rejection::Deadline)?;
        std::thread::sleep(left.min(Duration::from_millis(5)));
    }
}

/// Classify a failed send or receive by the capture deadline, not by which side
/// noticed first: anything at or after the sub-deadline, and any reader ended by its
/// own timer, is a deadline expiry. So is a reader that failed after its own budget
/// ended. A provider that stalls inside the reader's deadline-aware read leaves the
/// reader no time to reply, and the reader exits with an error before `until`.
fn failed_exchange(child: &mut Child, budget_end: Instant, until: Instant) -> Rejection {
    let settle = until.min(Instant::now() + REAP_MARGIN);
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return match exit_reason(status) {
                Err(Rejection::Exit) if Instant::now() >= budget_end => Rejection::Deadline,
                Err(reason) => reason,
                Ok(()) if Instant::now() >= until => Rejection::Deadline,
                Ok(()) => Rejection::Frame,
            };
        }
        let now = Instant::now();
        if now >= until {
            return Rejection::Deadline;
        }
        if now >= settle {
            return Rejection::Frame;
        }
        std::thread::sleep((settle - now).min(Duration::from_millis(5)));
    }
}

fn exit_reason(status: ExitStatus) -> Result<(), Rejection> {
    use std::os::unix::process::ExitStatusExt;
    if status.success() {
        Ok(())
    } else if status.signal() == Some(libc::SIGALRM) {
        Err(Rejection::Deadline)
    } else {
        Err(Rejection::Exit)
    }
}

/// Kill and reap a reader that is still running, polling for at most REAP_MARGIN.
fn finish(child: &mut Child) {
    if !matches!(child.try_wait(), Ok(None)) {
        return;
    }
    // The reader is alive and leads its own group, so the group id is still its pid.
    // SAFETY: kill takes plain integers.
    unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
    let end = Instant::now() + REAP_MARGIN;
    loop {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        let now = Instant::now();
        if now >= end {
            log::warn!("abandoned unreaped native clipboard reader {}", child.id());
            return;
        }
        std::thread::sleep((end - now).min(Duration::from_millis(5)));
    }
}

/// Reader entry. The source passes one end of a socket pair as stdin.
pub fn run(args: ReaderArgs) -> Result<()> {
    // Duplicate the channel with CLOEXEC.
    let fd = std::io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .context("open private clipboard control descriptor")?;
    let mut stream = UnixStream::from(fd);
    stream
        .peer_addr()
        .context("clipboard helper requires a connected private Unix socket")?;
    let budget = reader_budget(args.protocol);
    reset_alarm().context("restore the clipboard reader timer signal")?;
    apply_limits(budget).context("bound clipboard reader resources")?;
    // ITIMER_REAL is preserved across exec on Linux. Re-arm it in case a platform does not.
    arm_timer(budget + TIMER_GRACE).context("arm clipboard reader timer")?;
    let deadline = Instant::now() + budget;
    let mut rearm = |until: Instant| {
        let _ = arm_timer(until.saturating_duration_since(Instant::now()) + TIMER_GRACE);
    };
    serve(
        &mut stream,
        args,
        &DesktopHost::at_open(),
        deadline,
        &mut rearm,
    )
}

/// A supervising parent armed the timer before exec, so the budget also counts exec
/// and startup. Without one, the shipped entry's fixed timeout applies.
fn reader_budget(protocol: Protocol) -> Duration {
    match protocol {
        Protocol::Legacy => TIMEOUT,
        Protocol::Correlated => timer_remaining()
            .and_then(|left| left.checked_sub(TIMER_GRACE))
            .filter(|left| !left.is_zero())
            .unwrap_or(TIMEOUT),
    }
}

/// What a reader process observes and how it reads. Split out so the protocol
/// can be served in process.
trait ReaderHost {
    fn desktop(&self) -> Desktop;
    /// The verified image to echo, or an error when the request's image is not ours.
    fn verify_image(&self, requested: Option<ImageId>) -> Result<Option<ImageId>, ()>;
    fn supports(&self, mode: Mode) -> bool;
    /// Whether the shipped entry receives a bare seat frame before reading.
    fn receives_seat(&self) -> bool;
    fn read(&self, mode: Mode, seat: Option<&WaylandSeat>, deadline: Instant) -> Body;
}

fn serve(
    stream: &mut UnixStream,
    args: ReaderArgs,
    host: &dyn ReaderHost,
    deadline: Instant,
    rearm: &mut dyn FnMut(Instant),
) -> Result<()> {
    match args.protocol {
        Protocol::Legacy => {
            anyhow::ensure!(
                host.supports(args.mode),
                "invalid clipboard reader selection"
            );
            let seat = if args.mode != Mode::WaylandSeat && host.receives_seat() {
                Some(receive::<WaylandSeat>(stream, deadline)?)
            } else {
                None
            };
            match host.read(args.mode, seat.as_ref(), deadline) {
                Body::Text(text) => send(stream, &text, deadline),
                Body::Seat(seat) => send(stream, &seat, deadline),
            }
        },
        Protocol::Correlated => {
            let request: ReaderRequest = receive(stream, deadline)?;
            anyhow::ensure!(
                request.version == PROTOCOL,
                "unsupported clipboard reader request"
            );
            let deadline = deadline.min(Instant::now() + Duration::from_millis(request.budget_ms));
            rearm(deadline);
            let desktop = host.desktop();
            let image = host.verify_image(request.image);
            let body = if request.mode == args.mode
                && request.desktop == desktop
                && image.is_ok()
                && host.supports(args.mode)
            {
                host.read(args.mode, request.seat.as_ref(), deadline)
            } else {
                Body::refused(args.mode)
            };
            let reply = ReaderReply {
                version: PROTOCOL,
                nonce: request.nonce,
                mode: args.mode,
                desktop,
                image: image.ok().flatten(),
                body,
            };
            send(stream, &reply, deadline)
        },
    }
}

#[cfg(target_os = "linux")]
struct DesktopHost {
    source: Source,
}

#[cfg(target_os = "linux")]
impl DesktopHost {
    fn at_open() -> Self {
        Self {
            source: Source::from_env(std::env::var_os("WAYLAND_SOCKET")),
        }
    }
}

#[cfg(target_os = "linux")]
impl ReaderHost for DesktopHost {
    fn desktop(&self) -> Desktop {
        self.source.desktop()
    }

    fn verify_image(&self, requested: Option<ImageId>) -> Result<Option<ImageId>, ()> {
        // Linux readers re-execute /proc/self/exe and carry no image identity.
        match requested {
            None => Ok(None),
            Some(_) => Err(()),
        }
    }

    fn supports(&self, mode: Mode) -> bool {
        mode != Mode::WaylandSeat || matches!(self.source, Source::Wayland(_))
    }

    fn receives_seat(&self) -> bool {
        matches!(self.source, Source::Wayland(_))
    }

    fn read(&self, mode: Mode, seat: Option<&WaylandSeat>, deadline: Instant) -> Body {
        match mode {
            Mode::WaylandSeat => Body::Seat(selection::only_wayland_seat()),
            Mode::Regular | Mode::Primary | Mode::PasteRegular | Mode::PastePrimary => Body::Text(
                selection::capture(self.source.clone(), seat, mode, deadline),
            ),
            Mode::ArboardRegular | Mode::ArboardPrimary => {
                use arboard::{GetExtLinux, LinuxClipboardKind};
                let kind = if mode == Mode::ArboardPrimary {
                    LinuxClipboardKind::Primary
                } else {
                    LinuxClipboardKind::Clipboard
                };
                Body::Text(
                    match arboard::Clipboard::new()
                        .and_then(|mut clipboard| clipboard.get().clipboard(kind).text())
                    {
                        Ok(text) => bounded(ClipboardText::Text(text)),
                        Err(arboard::Error::ContentNotAvailable) => ClipboardText::Absent,
                        Err(arboard::Error::ClipboardNotSupported) => ClipboardText::Unsupported,
                        Err(_) => ClipboardText::Indeterminate,
                    },
                )
            },
        }
    }
}

#[cfg(target_os = "macos")]
struct DesktopHost;

#[cfg(target_os = "macos")]
impl DesktopHost {
    fn at_open() -> Self {
        Self
    }
}

#[cfg(target_os = "macos")]
impl ReaderHost for DesktopHost {
    fn desktop(&self) -> Desktop {
        Desktop::MacPasteboard
    }

    fn verify_image(&self, requested: Option<ImageId>) -> Result<Option<ImageId>, ()> {
        // Check the mapped Mach-O header before touching the pasteboard.
        match requested {
            Some(image) if running_image_is(image) => Ok(Some(image)),
            _ => Err(()),
        }
    }

    fn supports(&self, mode: Mode) -> bool {
        mode == Mode::Regular
    }

    fn receives_seat(&self) -> bool {
        false
    }

    fn read(&self, mode: Mode, _: Option<&WaylandSeat>, _: Instant) -> Body {
        match mode {
            Mode::Regular => Body::Text(macos::read_text(
                &objc2_app_kit::NSPasteboard::generalPasteboard(),
            )),
            mode => Body::refused(mode),
        }
    }
}

pub(super) fn remaining(deadline: Instant) -> io::Result<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "clipboard message deadline elapsed",
        ))
    } else {
        Ok(remaining)
    }
}

pub(super) fn send(
    stream: &mut UnixStream,
    message: &impl Serialize,
    deadline: Instant,
) -> Result<()> {
    let payload = serde_json::to_vec(message).map_err(|_| anyhow!("encode clipboard message"))?;
    anyhow::ensure!(
        payload.len() <= MESSAGE_LIMIT,
        "clipboard message exceeded its limit"
    );
    let header = (payload.len() as u32).to_be_bytes();
    write_all(stream, &header, deadline)?;
    write_all(stream, &payload, deadline)
}

pub(super) fn write_all(stream: &mut UnixStream, mut data: &[u8], deadline: Instant) -> Result<()> {
    while !data.is_empty() {
        stream
            .set_write_timeout(Some(remaining(deadline)?))
            .context("bound clipboard command write")?;
        match stream.write(data) {
            Ok(0) => bail!("clipboard channel closed during write"),
            Ok(written) => data = &data[written..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
            Err(error) => return Err(error).context("write clipboard command"),
        }
    }
    Ok(())
}

pub(super) fn read_exact(
    stream: &mut UnixStream,
    mut output: &mut [u8],
    deadline: Instant,
) -> Result<()> {
    while !output.is_empty() {
        stream
            .set_read_timeout(Some(remaining(deadline)?))
            .context("bound clipboard command read")?;
        match stream.read(output) {
            Ok(0) => bail!("clipboard control channel closed"),
            Ok(read) => output = &mut output[read..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
            Err(error) => return Err(error).context("read clipboard command"),
        }
    }
    Ok(())
}

/// Read one length-prefixed frame. The buffer grows with the bytes that arrive,
/// never by the declared length alone.
pub(super) fn read_frame(stream: &mut UnixStream, deadline: Instant) -> Result<Vec<u8>> {
    let mut length = [0u8; 4];
    read_exact(stream, &mut length, deadline)?;
    let length = u32::from_be_bytes(length) as usize;
    anyhow::ensure!(
        length <= MESSAGE_LIMIT,
        "clipboard message exceeded its limit"
    );
    let mut payload = Vec::new();
    while payload.len() < length {
        let start = payload.len();
        let step = (length - start).min(READ_CHUNK);
        payload.resize(start + step, 0);
        read_exact(stream, &mut payload[start..], deadline)?;
    }
    Ok(payload)
}

pub(super) fn receive<T: DeserializeOwned>(
    stream: &mut UnixStream,
    deadline: Instant,
) -> Result<T> {
    let payload = read_frame(stream, deadline)?;
    serde_json::from_slice(&payload).map_err(|_| anyhow!("invalid private clipboard message"))
}

#[cfg(test)]
#[path = "../unit/clipboard_reader_image.rs"]
mod tests;
