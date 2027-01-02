//! Strictly local password provisioning. Secrets never enter argv or remote routing.
use nix::sys::termios::{tcgetattr, tcgetsid, tcsetattr, LocalFlags, SetArg, Termios};
use std::{
    io::{BufRead, IsTerminal, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::{fs::OpenOptionsExt, net::UnixStream},
    },
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use yinz_runtime::errors::prelude::*;
use zeroize::Zeroizing;

fn read_password(mut reader: impl BufRead) -> Result<Zeroizing<String>> {
    let mut bytes = Zeroizing::new(Vec::new());
    // read_until on Take bounds allocation even for an endless line.
    std::io::Read::take(&mut reader, 1025)
        .read_until(b'\n', &mut bytes)
        .context("read password line")?;
    if bytes.len() > 1024 {
        bail!("password input exceeds 1024 bytes");
    }
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
    let text = std::str::from_utf8(&bytes).context("password must be UTF-8")?;
    validate(text)?;
    Ok(Zeroizing::new(text.to_owned()))
}
fn validate(text: &str) -> Result<()> {
    if text.contains('\0') || text.chars().count() < 12 {
        bail!("password must contain at least 12 characters and no NUL");
    }
    if text.len() > 1024 {
        bail!("password input exceeds 1024 bytes");
    }
    Ok(())
}

/// Notices the signals that cancel the prompt. A handler that restores the terminal itself would
/// need unsafe code, so the prompt waits for these together with its input.
struct Cancellation {
    wake: UnixStream,
    signal: Arc<AtomicUsize>,
    handlers: Vec<signal_hook::SigId>,
}
impl Cancellation {
    fn new() -> Result<Self> {
        let (wake, notify) = UnixStream::pair().context("create the cancellation pipe")?;
        let mut cancellation = Self {
            wake,
            signal: Arc::default(),
            handlers: Vec::new(),
        };
        for signal in [nix::libc::SIGINT, nix::libc::SIGTERM, nix::libc::SIGHUP] {
            // Handlers run in this order, so the signal is known once the pipe is readable.
            let remember = signal_hook::flag::register_usize(
                signal,
                cancellation.signal.clone(),
                signal as usize,
            )
            .context("remember a password prompt cancellation")?;
            cancellation.handlers.push(remember);
            let notify = notify.try_clone().context("share the cancellation pipe")?;
            let wake = signal_hook::low_level::pipe::register(signal, notify)
                .context("install password prompt cancellation handler")?;
            cancellation.handlers.push(wake);
        }
        Ok(cancellation)
    }
    fn signal(&self) -> Option<i32> {
        match self.signal.load(Ordering::SeqCst) {
            0 => None,
            signal => Some(signal as i32),
        }
    }
}
impl Drop for Cancellation {
    fn drop(&mut self) {
        for handler in self.handlers.drain(..) {
            signal_hook::low_level::unregister(handler);
        }
    }
}

/// Opens the terminal for reads that never block. Ctrl-C discards the terminal's input, maybe just
/// after it was reported as readable, and a signal does not end a read that waits for more.
fn terminal_input(stdin: &std::io::Stdin) -> Result<OwnedFd> {
    let session = nix::unistd::getsid(None).context("find this process's session")?;
    if tcgetsid(stdin) != Ok(session) {
        // Ctrl-C in another session's terminal does not reach this process.
        return stdin
            .as_fd()
            .try_clone_to_owned()
            .context("share the terminal");
    }
    // The shell shares stdin's own flags. This path also opens for another user, as under sudo.
    let terminal = std::fs::File::options()
        .read(true)
        .custom_flags(nix::libc::O_NONBLOCK)
        .open("/dev/tty")
        .context("open the terminal")?;
    Ok(terminal.into())
}

/// Reads lines from the terminal without echo, and restores it when dropped.
struct Prompt {
    stdin: std::io::Stdin,
    input: OwnedFd,
    original: Termios,
    cancellation: Cancellation,
}
impl Prompt {
    fn new() -> Result<Self> {
        let stdin = std::io::stdin();
        Ok(Self {
            original: tcgetattr(&stdin).context("read terminal settings")?,
            input: terminal_input(&stdin)?,
            cancellation: Cancellation::new()?,
            stdin,
        })
    }

    fn password(&self) -> Result<Zeroizing<String>> {
        loop {
            let line = self.ask("Web password")?;
            let password = match read_password(line.as_slice()) {
                Ok(password) => password,
                Err(error) => {
                    say(&format!("{error:#}\n"))?;
                    continue;
                },
            };
            if self.ask("Confirm web password")? == line {
                return Ok(password);
            }
            say("Passwords do not match\n")?;
        }
    }

    fn ask(&self, question: &str) -> Result<Zeroizing<Vec<u8>>> {
        say(&format!("{question}: "))?;
        let mut hidden = self.original.clone();
        hidden.local_flags.remove(LocalFlags::ECHO);
        tcsetattr(&self.stdin, SetArg::TCSAFLUSH, &hidden).context("hide the password")?;
        let line = self.read_line()?;
        tcsetattr(&self.stdin, SetArg::TCSAFLUSH, &self.original)
            .context("restore password terminal settings")?;
        say("[hidden]\n")?;
        Ok(line)
    }

    fn read_line(&self) -> Result<Zeroizing<Vec<u8>>> {
        /// The terminal itself ends a line here.
        const LINE: usize = 4096;
        let mut chunk = Zeroizing::new([0; 1024]);
        // Never grows, which would leave a copy in freed memory.
        let mut line = Zeroizing::new(Vec::with_capacity(LINE + chunk.len()));
        loop {
            let ready = yinz_sys::select::readable(
                [self.input.as_fd(), self.cancellation.wake.as_fd()],
                None,
            );
            match ready {
                Ok([_, true]) => bail!("password entry cancelled; no files changed"),
                Ok([true, false]) => {},
                Ok([false, false]) | Err(rustix::io::Errno::INTR) => continue,
                Err(error) => return Err(error).context("wait for the password"),
            }
            let read = match nix::unistd::read(&self.input, chunk.as_mut_slice()) {
                Ok(0) => bail!("password entry cancelled; no files changed"),
                Ok(read) => &chunk[..read],
                Err(nix::errno::Errno::EAGAIN | nix::errno::Errno::EINTR) => continue,
                Err(error) => return Err(error).context("read password from terminal"),
            };
            line.extend_from_slice(read);
            if read.contains(&b'\n') {
                return Ok(line);
            }
            if line.len() > LINE {
                bail!("password input exceeds 1024 bytes");
            }
        }
    }
}
impl Drop for Prompt {
    fn drop(&mut self) {
        tcsetattr(&self.stdin, SetArg::TCSANOW, &self.original)
            .context("restore password terminal settings")
            .non_fatal();
    }
}

fn say(text: &str) -> Result<()> {
    std::io::stderr()
        .write_all(text.as_bytes())
        .context("write to the terminal")
}

fn prompt() -> Result<Zeroizing<String>> {
    if !std::io::stdin().is_terminal() {
        bail!("password entry requires a terminal; use --password-stdin explicitly");
    }
    let prompt = Prompt::new()?;
    let answer = prompt.password();
    // A signal that came after the last answer also keeps the password from being saved.
    let signal = prompt.cancellation.signal();
    drop(prompt);
    if let Some(signal) = signal {
        // The terminal can be gone.
        let _ = say("\r\nPassword entry cancelled; no files changed.\r\n");
        std::process::exit(128 + signal);
    }
    answer
}

pub(crate) fn run(
    data_dir: &Path,
    password_stdin: bool,
    clear: bool,
    revoke: bool,
    status_guidance: &str,
) -> Result<()> {
    use yinz_web::auth::password;
    if clear {
        password::clear(data_dir)?;
        println!(
            "Web password and sessions cleared. Enabled listeners will close within one second."
        );
    } else if revoke {
        password::revoke_sessions(data_dir)?;
        println!("Web session verifier rotated; existing sessions invalidated.");
    } else {
        let password = if password_stdin {
            read_password(std::io::stdin().lock())?
        } else {
            prompt()?
        };
        password::write(data_dir, &password)?;
        println!("Web password saved under {}. Enable web {{ enabled true }} and start a session. Config changes apply at the next session start. Use {status_guidance} for listener and Tailscale guidance. Native bearer login is ready; the web app is a later milestone.", data_dir.display());
    }
    Ok(())
}

#[cfg(test)]
#[path = "unit/set_password.rs"]
mod tests;
