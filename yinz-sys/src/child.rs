//! What a child process does between fork and exec.
//!
//! [`CommandExt::pre_exec`] is unsafe because the child of a multithreaded process may only
//! make async-signal-safe calls: another thread can have held the allocator's lock at the
//! fork, and no thread is left to release it. A closure can break that rule. A [`Step`] cannot.
//! The parent allocates everything a step needs, and the child only makes system calls.

use crate::limit::Limit;
use rustix::process::Pid;
use std::{
    ffi::{c_char, c_int, CStr, CString},
    fs::File,
    io,
    os::{
        fd::{AsRawFd, OwnedFd, RawFd},
        unix::process::CommandExt,
    },
    process::Command,
    sync::{atomic::AtomicPtr, Arc},
    time::Duration,
};

/// A descriptor the command keeps open until it is dropped. Drop the command after spawning if
/// the parent must not hold the descriptor.
pub type SharedFd = Arc<OwnedFd>;

/// One action in the child. A step that fails makes the spawn fail with its error.
///
/// [`CommandExt::exec`] runs the steps without a fork. [`Step::Stdio`] and [`Step::Place`] fail
/// there, because this process can have an owner for the number they replace.
pub enum Step {
    /// Leads a new session without a controlling terminal.
    NewSession,
    /// Takes this terminal as the new session's controlling terminal.
    ControllingTerminal(SharedFd),
    /// Makes the process group that the child leads the foreground group of this terminal.
    Foreground { terminal: SharedFd, required: bool },
    /// Uses this descriptor as stdin, stdout and stderr.
    Stdio(SharedFd),
    /// Passes this descriptor to the program under the given number. Choose a number that the
    /// parent keeps occupied, or that std's own pipe for spawn errors cannot get.
    Place(SharedFd, RawFd),
    /// Passes this descriptor to the program under its current number.
    Inherit(SharedFd),
    /// Rewinds this file. The offset is shared with every duplicate of the descriptor.
    Rewind(SharedFd),
    /// Keeps every descriptor from this number up out of the program. Std's pipe for spawn
    /// errors stays usable until exec.
    CloseOnExecFrom(RawFd),
    /// Starts the program in this directory, whatever its path names by now.
    Directory(SharedFd),
    /// Fails with ESTALE unless the working directory is this one.
    VerifyDirectory(Arc<File>),
    /// Starts the program with these signals ignored.
    IgnoreSignals(Vec<c_int>),
    /// Starts the program with the default action for these signals.
    ResetSignals(Vec<c_int>),
    /// Limits what the program can use.
    Limit(Limit),
    /// Ends the program with SIGALRM after this time, unless it handles that signal or stops the
    /// timer.
    EndAfter(Duration),
    /// Kills the program when the thread that spawned it ends, however it ends.
    #[cfg(target_os = "linux")]
    EndWithParent,
    /// Runs this program in place of the command's own. Later steps do not run.
    Exec(Program),
}

/// Adds [`Step`]s to a command.
pub trait ChildSetup {
    /// Runs `steps` in the child, in order: after std has applied the command's stdio, process
    /// group and working directory, and after any steps added before.
    fn child_setup(&mut self, steps: impl IntoIterator<Item = Step>) -> &mut Self;
}

impl ChildSetup for Command {
    #[expect(
        unsafe_code,
        reason = "std has no safe hook between fork and exec; this is the only one"
    )]
    fn child_setup(&mut self, steps: impl IntoIterator<Item = Step>) -> &mut Self {
        let steps: Vec<Step> = steps.into_iter().collect();
        let parent = rustix::process::getpid();
        // SAFETY: Step::run only makes async-signal-safe calls. It neither allocates, locks nor
        // panics, and it returns errno values, which io::Error stores inline. The closure owns
        // every descriptor and buffer it uses.
        unsafe { self.pre_exec(move || steps.iter().try_for_each(|step| step.run(parent))) }
    }
}

impl Step {
    /// Runs in the forked child, or in `parent` itself for [`CommandExt::exec`]. See the module
    /// documentation for what this may do.
    fn run(&self, parent: Pid) -> io::Result<()> {
        match self {
            Self::NewSession => {
                rustix::process::setsid()?;
            },
            Self::ControllingTerminal(terminal) => rustix::process::ioctl_tiocsctty(terminal)?,
            Self::Foreground { terminal, required } => {
                let group = rustix::process::getpid();
                let result = crate::terminal::set_foreground(terminal, group);
                if *required {
                    result?;
                }
            },
            Self::Stdio(fd) => {
                for number in 0..=2 {
                    place(fd, number, parent)?;
                }
            },
            Self::Place(fd, number) => place(fd, *number, parent)?,
            Self::Inherit(fd) => rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::empty())?,
            Self::Rewind(fd) => {
                rustix::fs::seek(fd, rustix::fs::SeekFrom::Start(0))?;
            },
            Self::CloseOnExecFrom(first) => close_fds::set_fds_cloexec(*first, &[]),
            Self::Directory(directory) => rustix::process::fchdir(directory)?,
            Self::VerifyDirectory(directory) => {
                let expected = rustix::fs::fstat(directory)?;
                let actual = rustix::fs::stat(c".")?;
                if (actual.st_dev, actual.st_ino) != (expected.st_dev, expected.st_ino) {
                    return Err(rustix::io::Errno::STALE.into());
                }
            },
            Self::IgnoreSignals(signals) => {
                for signal in signals {
                    crate::signal::ignore(*signal)?;
                }
            },
            Self::ResetSignals(signals) => {
                for signal in signals {
                    crate::signal::reset(*signal)?;
                }
            },
            Self::Limit(limit) => limit.apply()?,
            Self::EndAfter(time) => crate::alarm::end_after(*time)?,
            #[cfg(target_os = "linux")]
            Self::EndWithParent => {
                rustix::process::set_parent_process_death_signal(Some(
                    rustix::process::Signal::KILL,
                ))?;
                // The parent can have ended before that.
                if rustix::process::getppid() != Some(parent) {
                    return Err(rustix::io::Errno::SRCH.into());
                }
            },
            Self::Exec(program) => return Err(program.exec()),
        }
        Ok(())
    }
}

#[expect(
    unsafe_code,
    reason = "a safe dup2 needs an owner for the number it replaces"
)]
fn place(fd: &OwnedFd, number: RawFd, parent: Pid) -> io::Result<()> {
    if fd.as_raw_fd() == number {
        // dup2 onto itself would leave FD_CLOEXEC set.
        return Ok(rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::empty())?);
    }
    if rustix::process::getpid() == parent {
        return Err(rustix::io::Errno::NOTSUP.into());
    }
    // SAFETY: dup2 takes two integers. The check above leaves only the forked child, so what it
    // closes is the child's own copy, and no Rust code there uses that number again.
    if unsafe { libc::dup2(fd.as_raw_fd(), number) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A program to run with exact arguments, without execvp's fallback to a shell.
pub struct Program {
    paths: Vec<CString>,
    search: bool,
    arguments: Strings,
    environment: Option<Strings>,
}

impl Program {
    /// Runs the program at `path`. `arguments` starts with the program's own name. The program
    /// inherits the environment of this process, not the one set on the command.
    pub fn at(path: CString, arguments: Vec<CString>) -> Self {
        Self {
            paths: vec![path],
            search: false,
            arguments: Strings::new(arguments),
            environment: None,
        }
    }

    /// Runs the first of `paths` that exists and may be executed, as a search of `PATH` does.
    pub fn search(paths: Vec<CString>, arguments: Vec<CString>) -> Self {
        Self {
            paths,
            search: true,
            arguments: Strings::new(arguments),
            environment: None,
        }
    }

    /// Gives the program exactly these `NAME=value` entries as its environment.
    pub fn environment(mut self, entries: Vec<CString>) -> Self {
        self.environment = Some(Strings::new(entries));
        self
    }

    /// Returns only if no path could be executed.
    fn exec(&self) -> io::Error {
        let mut error = libc::ENOENT;
        for path in &self.paths {
            let failure = self.exec_path(path);
            match failure.raw_os_error() {
                Some(libc::ENOENT | libc::ENOTDIR) if self.search => {},
                Some(libc::EACCES) if self.search => error = libc::EACCES,
                _ => return failure,
            }
        }
        io::Error::from_raw_os_error(error)
    }

    #[expect(
        unsafe_code,
        reason = "nix's safe execve allocates, which can deadlock after fork"
    )]
    fn exec_path(&self, path: &CStr) -> io::Error {
        // SAFETY: `path` and every string are NUL-terminated, both arrays end in a null
        // pointer, and `self` keeps all of them alive for the call.
        unsafe {
            match &self.environment {
                Some(environment) => {
                    libc::execve(path.as_ptr(), self.arguments.as_ptr(), environment.as_ptr())
                },
                None => libc::execv(path.as_ptr(), self.arguments.as_ptr()),
            }
        };
        io::Error::last_os_error()
    }
}

/// A null-terminated array of C strings, built before the fork.
struct Strings {
    // AtomicPtr has the layout of a raw pointer and can cross threads. Nothing stores to it.
    pointers: Vec<AtomicPtr<c_char>>,
    // Moving a CString does not move its allocation, which the pointers refer to.
    _storage: Vec<CString>,
}

impl Strings {
    fn new(storage: Vec<CString>) -> Self {
        let pointers = storage
            .iter()
            .map(|string| AtomicPtr::new(string.as_ptr().cast_mut()))
            .chain(std::iter::once(AtomicPtr::new(std::ptr::null_mut())))
            .collect();
        Self {
            pointers,
            _storage: storage,
        }
    }

    fn as_ptr(&self) -> *const *const c_char {
        self.pointers.as_ptr().cast()
    }
}

// Miri cannot fork or change signal actions.
#[cfg(all(test, not(miri)))]
#[path = "unit/child.rs"]
mod tests;

#[cfg(test)]
#[path = "unit/strings.rs"]
mod strings_tests;
