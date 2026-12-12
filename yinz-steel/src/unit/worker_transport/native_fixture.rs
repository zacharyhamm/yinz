//! An ordinary direct child. Only its libtest harness output is redirected.
//! The evaluator uses the worker's real stdin, framed stdout and codec.
use super::*;
use crate::worker::{protocol::FrameIo, server};
use native_scope::{now, remaining};
use std::{
    env,
    fs::File,
    os::fd::{FromRawFd, OwnedFd},
    path::PathBuf,
    sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
};
use yinz_plugin_protocol::frame::FrameCodec;
use yinz_test_support::Watched;

const ENTRY: &str = "worker::client::tests::native_fixture::ordinary_worker";
const PRIVATE: &str = "YINZ_STEEL_PRIVATE_FDS";
pub(super) const READ: u8 = 1;
pub(super) const NEXT: u8 = 2;
pub(super) const RESCUE: u8 = 3;
pub(super) const PENDING: u64 = 4;
pub(super) const GATED: u64 = 5;

pub(super) type Image = [u64; 3];

pub(super) fn artifact() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .canonicalize()
        .unwrap();
    let exe = env::current_exe().unwrap().canonicalize().unwrap();
    let debug = root.join("target/debug");
    let name = exe.file_name().unwrap().to_str().unwrap();
    let hash = name
        .strip_prefix("yinz_steel-")
        .expect("Steel libtest artifact");
    assert!(hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
    let parent = exe.parent().unwrap();
    assert!(
        parent == debug.join("deps")
            || parent == debug.join("build/yinz-steel").join(hash).join("out"),
        "{exe:?}"
    );
    exe
}

#[cfg(target_os = "linux")]
fn identify(file: &File) -> Image {
    use std::os::unix::fs::MetadataExt;
    let id = |meta: std::fs::Metadata| [meta.dev(), meta.ino(), 0];
    let loaded = id(std::fs::metadata("/proc/self/exe").unwrap());
    assert_eq!(loaded, id(file.metadata().unwrap()));
    loaded
}

#[cfg(target_os = "macos")]
fn identify(mut file: &File) -> Image {
    unsafe extern "C" {
        fn _dyld_get_image_header(index: u32) -> *const u8;
    }
    fn word(data: &[u8], offset: usize) -> usize {
        u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap()) as usize
    }
    fn size(header: &[u8]) -> usize {
        assert_eq!(word(header, 0), 0xfeed_facf);
        assert!(word(header, 20) <= 1024 * 1024 && word(header, 16) <= 65536);
        32 + word(header, 20)
    }
    fn identity(data: &[u8]) -> Image {
        let mut offset = 32;
        let mut uuid = None;
        for _ in 0..word(data, 16) {
            let len = word(data, offset + 4);
            assert!(len >= 8 && offset + len <= data.len());
            if word(data, offset) == 0x1b {
                assert!(uuid.is_none() && len == 24);
                uuid = Some(&data[offset + 8..offset + 24]);
            }
            offset += len;
        }
        assert_eq!(offset, data.len());
        let uuid = uuid.unwrap();
        assert_ne!(uuid, [0; 16]);
        [
            u64::from_le_bytes(data[4..12].try_into().unwrap()),
            u64::from_le_bytes(uuid[..8].try_into().unwrap()),
            u64::from_le_bytes(uuid[8..].try_into().unwrap()),
        ]
    }
    // dyld retains the validated main header and commands for this process.
    let loaded = unsafe {
        let ptr = _dyld_get_image_header(0);
        assert!(!ptr.is_null());
        let length = size(std::slice::from_raw_parts(ptr, 32));
        identity(std::slice::from_raw_parts(ptr, length))
    };
    let mut bytes = vec![0; 32];
    file.read_exact(&mut bytes).unwrap();
    bytes.resize(size(&bytes), 0);
    file.read_exact(&mut bytes[32..]).unwrap();
    assert_eq!(loaded, identity(&bytes));
    loaded
}

pub(super) struct Pin {
    file: File,
    pub path: PathBuf,
    pub image: Image,
    pub inode: [u64; 2],
}

impl Pin {
    pub fn open() -> Self {
        let path = artifact();
        let file = File::open(&path).unwrap();
        let image = identify(&file);
        let inode = Self::inode(&file.metadata().unwrap());
        Self {
            file,
            path,
            image,
            inode,
        }
    }
    fn inode(meta: &std::fs::Metadata) -> [u64; 2] {
        use std::os::unix::fs::MetadataExt;
        [meta.dev(), meta.ino()]
    }
    pub fn current(&self) -> bool {
        self.path == artifact()
            && self
                .file
                .metadata()
                .is_ok_and(|m| m.is_file() && Self::inode(&m) == self.inode)
            && self
                .path
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && Self::inode(&m) == self.inode)
            && image() == self.image
    }
}

pub(super) fn image() -> Image {
    let file = File::open(artifact()).unwrap();
    assert!(file.metadata().unwrap().is_file());
    identify(&file)
}

pub(super) fn pipe() -> (File, File) {
    let (rx, tx) = io::pipe().unwrap();
    let pair = (File::from(OwnedFd::from(rx)), File::from(OwnedFd::from(tx)));
    unix::nonblocking(&pair.0).unwrap();
    unix::nonblocking(&pair.1).unwrap();
    pair
}

pub(super) fn transfer(file: &File, mut data: &mut [u8], writing: bool, until: u64) -> bool {
    let mut fd = libc::pollfd {
        fd: file.as_raw_fd(),
        events: if writing { libc::POLLOUT } else { libc::POLLIN },
        revents: 0,
    };
    while !data.is_empty() {
        let left = until.saturating_sub(now());
        if left == 0 {
            return false;
        }
        let result = unsafe { libc::poll(&mut fd, 1, left.div_ceil(1_000_000).min(100) as i32) };
        if result == 0 {
            continue;
        }
        if result < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            panic!("private poll: {}", io::Error::last_os_error());
        }
        let mut stream = file;
        match if writing {
            stream.write(data)
        } else {
            stream.read(data)
        } {
            Ok(0) => return false,
            Ok(n) => data = &mut data[n..],
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {},
            Err(e) => panic!("private pipe: {e}"),
        }
    }
    now() < until
}

pub(super) fn await_eof(file: &File, until: u64) {
    assert!(
        !transfer(file, &mut [0], false, until) && now() < until,
        "expected acknowledgement EOF"
    );
}

pub(super) struct Control {
    pub writer: Option<File>,
    challenge: u64,
}
impl Control {
    pub fn challenge(&self, until: u64) {
        assert!(transfer(
            self.writer.as_ref().unwrap(),
            &mut self.challenge.to_le_bytes(),
            true,
            until
        ));
    }
    pub fn send(&self, byte: u8, until: u64) {
        assert!(transfer(
            self.writer.as_ref().unwrap(),
            &mut [byte],
            true,
            until
        ));
    }
}

pub(super) struct Launch {
    input: File,
    output: File,
    ack: File,
    expected: Witness,
    until: u64,
    large: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Witness {
    pub nonce: u64,
    pub image: Image,
    pub pid: u32,
    pub group: i32,
    pub phase: u64,
    pub sequence: u64,
}

impl Witness {
    pub(super) fn send(&self, file: &File, until: u64) {
        let [a, b, c] = self.image;
        let mut record = [
            self.nonce,
            a,
            b,
            c,
            self.pid.into(),
            self.group as u64,
            self.phase,
            self.sequence,
        ]
        .map(u64::to_le_bytes);
        assert!(transfer(file, record.as_flattened_mut(), true, until));
    }

    pub fn receive(file: &File, until: u64) -> Self {
        let mut record = [[0; 8]; 8];
        assert!(
            transfer(file, record.as_flattened_mut(), false, until),
            "missing private worker acknowledgement"
        );
        let [nonce, a, b, c, pid, group, phase, sequence] = record.map(u64::from_le_bytes);
        Self {
            nonce,
            image: [a, b, c],
            pid: pid.try_into().unwrap(),
            group: group.try_into().unwrap(),
            phase,
            sequence,
        }
    }
}

pub(super) fn channels(
    image: Image,
    until: u64,
    large: bool,
    stop: Option<&mut usize>,
) -> Option<(Control, Launch)> {
    if let Some(entries) = stop {
        *entries += 1;
        return None;
    }
    let (input, writer) = pipe();
    let (ack, output) = pipe();
    let nonce = rand::random::<u64>();
    let expected = Witness {
        nonce,
        image,
        pid: 0,
        group: 0,
        phase: GATED,
        sequence: 1,
    };
    Some((
        Control {
            writer: Some(writer),
            challenge: nonce,
        },
        Launch {
            input,
            output,
            ack,
            expected,
            until,
            large,
        },
    ))
}

impl Launch {
    pub fn start(self) -> (WorkerRuntime, File, Witness) {
        self.start_with(None)
    }

    pub fn start_with(self, case: Option<diagnostics::Case>) -> (WorkerRuntime, File, Witness) {
        self.launch(case, None)
    }

    pub fn launch(
        self,
        case: Option<diagnostics::Case>,
        limit: Option<usize>,
    ) -> (WorkerRuntime, File, Witness) {
        #[cfg(target_os = "linux")]
        let mut command = Command::new("/proc/self/exe");
        #[cfg(target_os = "macos")]
        let mut command = Command::new(artifact());
        command.env(
            "YINZ_STEEL_DIAGNOSTIC_CASE",
            serde_json::to_string(&case).unwrap(),
        );
        let null = File::options().write(true).open("/dev/null").unwrap();
        let wire = null.try_clone().unwrap();
        let (input, ack, saved, sink) = (
            self.input.as_raw_fd(),
            self.output.as_raw_fd(),
            wire.as_raw_fd(),
            null.as_raw_fd(),
        );
        assert!([input, ack, saved, sink].into_iter().all(|fd| fd > 2));
        let [a, b, c] = self.expected.image;
        command
            .args(["--exact", ENTRY, "--ignored", "--nocapture"])
            .env(
                PRIVATE,
                format!(
                    "{input} {ack} {saved} {} {} {a} {b} {c} {}",
                    self.until,
                    u8::from(self.large),
                    limit.unwrap_or_default()
                ),
            );
        // SAFETY: descriptors remain reserved through spawn. Only async-signal-safe
        // descriptor operations run here. Nothing is published before exec.
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(1, saved) < 0
                    || libc::dup2(sink, 1) < 0
                    || libc::fcntl(input, libc::F_SETFD, 0) < 0
                    || libc::fcntl(ack, libc::F_SETFD, 0) < 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let runtime = WorkerRuntime::spawn(
            command,
            Box::new(|_, _, command| Ok(command)),
            transport::Fixture::Guarded,
            None,
        )
        .unwrap();
        let pid = runtime.process_id();
        (
            runtime,
            self.ack,
            Witness {
                pid,
                group: pid.try_into().unwrap(),
                ..self.expected
            },
        )
    }
}

struct Wire {
    wire: File,
    ack: Arc<File>,
    identity: Watched<Option<Witness>>,
    until: u64,
    gate: Watched<u8>,
    large: bool,
    limit: usize,
    sequence: AtomicU64,
    callback: AtomicBool,
}

impl FrameIo for Wire {
    fn input(&self) -> impl Read + '_ {
        Reader(self, io::stdin().lock())
    }
    fn output(&self) -> impl Write + '_ {
        &self.wire
    }
    fn callback_limit(&self) -> usize {
        if self.limit == 0 {
            crate::worker::MAX_FRAME
        } else {
            self.limit
        }
    }
    fn codec(&self, phase: Phase) -> FrameCodec {
        if phase == Phase::Call {
            let sequence = self.sequence.fetch_add(1, SeqCst) + 1;
            if sequence == 1 || sequence == 2 && self.large {
                Witness {
                    phase: GATED,
                    sequence,
                    ..self.identity.wait_until(
                        "challenge",
                        remaining(self.until) + Duration::from_secs(1),
                        |id| *id,
                    )
                }
                .send(&self.ack, self.until);
                self.gate.wait_until(
                    "release Call read",
                    remaining(self.until) + Duration::from_secs(1),
                    |gate| (u64::from(*gate) >= sequence).then_some(()),
                );
            }
        }
        self.callback.store(
            phase == Phase::CallbackReply && !self.large && self.limit == 0,
            SeqCst,
        );
        STEEL_CODEC
    }
}

struct Reader<'a>(&'a Wire, io::StdinLock<'static>);
impl Read for Reader<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let wire = self.0;
        if !bytes.is_empty() && wire.callback.swap(false, SeqCst) {
            let mut fd = libc::pollfd {
                fd: self.1.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            loop {
                assert!(now() + 10_000_000 < wire.until);
                let result = unsafe { libc::poll(&mut fd, 1, 10) };
                if result < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                assert_eq!((result, fd.revents), (0, 0));
                break;
            }
            Witness {
                phase: PENDING,
                sequence: wire.sequence.load(SeqCst),
                ..wire.identity.lock().unwrap()
            }
            .send(&wire.ack, wire.until);
        }
        self.1.read(bytes)
    }
}

#[test]
#[ignore = "private direct child of the Steel transport tests"]
fn ordinary_worker() {
    let Ok(value) = env::var(PRIVATE) else { return };
    let [input, ack, wire, until, large, a, b, c, limit]: [u64; 9] = value
        .split_whitespace()
        .map(|s| s.parse().unwrap())
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    let measured = image();
    assert_eq!(measured, [a, b, c]);
    // SAFETY: the spawning test transferred these three distinct open fds.
    let take = |fd: u64| unsafe { File::from_raw_fd(fd.try_into().unwrap()) };
    let input = take(input);
    let ack = Arc::new(take(ack));
    let wire = take(wire);
    let identity = Watched::new(None);
    let gate = Watched::new(0);
    std::thread::spawn({
        let gate = gate.clone();
        let ack = ack.clone();
        let verified = identity.clone();
        move || {
            let mut challenge = [0; 8];
            if !transfer(&input, &mut challenge, false, until) {
                unsafe { libc::_exit(if now() >= until { 38 } else { 36 }) }
            }
            let identity = Witness {
                nonce: u64::from_le_bytes(challenge),
                image: measured,
                pid: std::process::id(),
                group: unsafe { libc::getpgrp() },
                phase: 0,
                sequence: 1,
            };
            *verified.lock() = Some(identity);
            loop {
                // _exit does not need any evaluator, stdio or process-exit locks.
                let mut byte = [0];
                let read = transfer(&input, &mut byte, false, until);
                let code = if now() >= until {
                    38
                } else if !read {
                    36
                } else {
                    match byte[0] {
                        READ | NEXT => {
                            *gate.lock() = byte[0];
                            continue;
                        },
                        RESCUE => {
                            Witness {
                                phase: RESCUE.into(),
                                ..identity
                            }
                            .send(&ack, until);
                            37
                        },
                        _ => 39,
                    }
                };
                unsafe { libc::_exit(code) }
            }
        }
    });
    if let Some(case) =
        serde_json::from_str(&env::var("YINZ_STEEL_DIAGNOSTIC_CASE").unwrap()).unwrap()
    {
        diagnostics::peer(case, wire, ack, identity, gate, until);
    }
    server::run_fixture(Wire {
        wire,
        ack,
        identity,
        until,
        gate,
        large: large == 1,
        limit: limit.try_into().unwrap(),
        sequence: 0.into(),
        callback: false.into(),
    })
    .unwrap();
}
