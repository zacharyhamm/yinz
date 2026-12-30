//! Process-global stdio changes are restricted to the executable entry point.
use crate::{
    capture::{Buffer, Display},
    dispatch::Driver,
    wire::Transport,
    Error, Plugin,
};
use std::{
    fs::File,
    io::{self, Read, Write},
    mem::ManuallyDrop,
    net::Shutdown,
    os::{
        fd::{AsFd, AsRawFd, RawFd},
        unix::{fs::FileTypeExt, net::UnixStream},
    },
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

#[repr(C)]
struct PollFd {
    fd: RawFd,
    events: i16,
    revents: i16,
}
#[cfg(target_os = "linux")]
type Count = std::ffi::c_ulong;
#[cfg(target_os = "macos")]
type Count = u32;

unsafe extern "C" {
    fn dup2(old: RawFd, new: RawFd) -> i32;
    fn poll(fds: *mut PollFd, nfds: Count, timeout: i32) -> i32;
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    fn malloc_trim(pad: usize) -> i32;
    #[cfg(feature = "test-support")]
    fn fcntl(fd: RawFd, cmd: i32, ...) -> i32;
}

fn checked(mut call: impl FnMut() -> i32) -> io::Result<i32> {
    for _ in 0..16 {
        let result = call();
        if result >= 0 {
            return Ok(result);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::Interrupted,
        "repeatedly interrupted descriptor operation",
    ))
}

fn replace(file: &impl AsFd, target: RawFd) -> io::Result<()> {
    let fd = file.as_fd().as_raw_fd();
    if fd <= 2 {
        return Err(io::Error::other("expected private descriptor"));
    }
    // SAFETY: fd stays borrowed for the call. Only replace stdin or stdout,
    // atomically, while the SDK owns the process standard streams.
    checked(|| unsafe { dup2(fd, target) })?;
    Ok(())
}

fn private(stream: impl AsFd) -> io::Result<File> {
    let file = File::from(stream.as_fd().try_clone_to_owned()?);
    if file.as_raw_fd() <= 2 || !file.metadata()?.file_type().is_fifo() {
        return Err(io::Error::other("expected a standard pipe"));
    }
    #[cfg(feature = "test-support")]
    {
        // SAFETY: F_GETFD (1 on both systems) only reads flags on a live fd.
        if checked(|| unsafe { fcntl(file.as_raw_fd(), 1) })? & 1 == 0 {
            return Err(io::Error::other("frame descriptor lacks FD_CLOEXEC"));
        }
    }
    Ok(file)
}

struct Pipes {
    input: File,
    output: File,
    sink: Arc<File>,
}
impl Pipes {
    fn claim() -> io::Result<Self> {
        let input = private(io::stdin())?;
        let output = private(io::stdout())?;
        private(io::stderr())?;
        let sink = Arc::new(File::options().write(true).open("/dev/null")?);
        replace(&*sink, 1)?;
        replace(&File::open("/dev/null")?, 0)?;
        io::stdout().flush()?;
        Ok(Self {
            input,
            output,
            sink,
        })
    }
}
impl Read for Pipes {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        #[cfg(feature = "test-support")]
        let _read = crate::delivery_probe::time(crate::delivery_probe::Phase::Read);
        self.input.read(b)
    }
}
impl Write for Pipes {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.output.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}
impl Transport for Pipes {
    type Output = Capture;
    fn postcard(&self) -> bool {
        std::env::var_os(yinz_plugin_protocol::postcard::FORCE_JSON)
            .is_none_or(|value| value != "1")
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    fn reclaim_memory() {
        // SAFETY: malloc_trim is thread-safe and accepts any amount of top padding.
        unsafe { malloc_trim(0) };
    }
    fn capture(&self, limit: usize) -> io::Result<Capture> {
        Capture::start(self.sink.clone(), limit)
    }
    fn boundary(&mut self) -> io::Result<()> {
        const IN: i16 = 1;
        const HUP: i16 = 16;
        let mut p = PollFd {
            fd: self.input.as_raw_fd(),
            events: IN,
            revents: 0,
        };
        // SAFETY: one correctly aligned pollfd, borrowed for this zero-time probe.
        checked(|| unsafe { poll(&mut p, 1, 0) })?;
        if p.revents & !(IN | HUP) != 0 {
            return Err(io::Error::other("input pipe failed"));
        }
        // The only reader. Some systems report EOF as readable.
        if p.revents & IN != 0 && self.input.read(&mut [0])? != 0 {
            return Err(io::Error::other("surplus host input"));
        }
        Ok(())
    }
}

pub fn run(plugin: impl Plugin) -> Result<(), Error> {
    static CLAIMED: AtomicBool = AtomicBool::new(false);
    // A destructor can print. On setup failure do not run it on frame stdout.
    let plugin = ManuallyDrop::new(plugin);
    if CLAIMED.swap(true, Ordering::AcqRel) {
        return Err(Error::local("stdio already claimed"));
    }
    let pipes = Pipes::claim().map_err(|e| Error::wire(format!("claim stdio: {e}")))?;
    let mut driver = Driver::start(ManuallyDrop::into_inner(plugin), pipes)?;
    while driver.step()? {}
    Ok(())
}

struct Capture {
    sink: Arc<File>,
    writer: UnixStream,
    stop: Arc<AtomicBool>,
    reader: Option<JoinHandle<io::Result<Buffer>>>,
}

impl Capture {
    fn start(sink: Arc<File>, limit: usize) -> io::Result<Self> {
        let (mut input, writer) = UnixStream::pair()?;
        // The timeout is only a backstop for failed shutdown. A normal
        // shutdown delivers queued bytes and then EOF even across fork/exec.
        input.set_read_timeout(Some(Duration::from_millis(250)))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let reader = thread::Builder::new()
            .name("plugin-output".into())
            .spawn(move || {
                let mut buffer = Buffer::new(limit);
                let mut bytes = [0; 8192];
                while !stopping.load(Ordering::Acquire) {
                    match input.read(&mut bytes) {
                        Ok(0) => break,
                        Ok(n) => buffer.append(&bytes[..n]),
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::TimedOut
                                    | io::ErrorKind::WouldBlock
                                    | io::ErrorKind::Interrupted
                            ) =>
                        {
                            continue
                        },
                        Err(e) => return Err(e),
                    }
                }
                Ok(buffer)
            })?;
        let capture = Self {
            sink,
            writer,
            stop,
            reader: Some(reader),
        };
        replace(&capture.writer, 1)?;
        Ok(capture)
    }
    fn close(&mut self) -> io::Result<Buffer> {
        let flush = io::stdout().flush();
        let reset = replace(&*self.sink, 1);
        let shutdown = self.writer.shutdown(Shutdown::Write);
        if shutdown.is_err() {
            self.stop.store(true, Ordering::Release)
        }
        let result = self
            .reader
            .take()
            .ok_or_else(|| io::Error::other("capture already drained"))?
            .join();
        reset?;
        shutdown?;
        flush?;
        result.map_err(|_| io::Error::other("output reader panicked"))?
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        if self.reader.is_some() {
            let _ = self.close();
        }
    }
}
impl Write for Capture {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        io::stdout().write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        io::stdout().flush()
    }
}
impl Display for Capture {
    fn drain(mut self) -> io::Result<Buffer> {
        self.close()
    }
}
