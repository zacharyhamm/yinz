//! Trusted build commands run outside both the plugin loop and guest executors.
use std::{
    ffi::{CString, OsStr},
    fs::File,
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, process::CommandExt},
    },
    path::Path,
    process::Command,
    time::{Duration, Instant},
};
use yinz_config::plugin_manifest::{ManifestCommand, ManifestProgram};
use yinz_plugin_protocol::supervisor::{ProcessStatus, ProcessSupervisor, RetirementOutcome};
use yinz_runtime::errors::prelude::*;

pub(crate) const TIMEOUT: Duration = Duration::from_secs(600);
const LIMIT: usize = 16 * 1024;

#[derive(Default)]
struct Output {
    bytes: Vec<u8>,
    truncated: bool,
}

impl Output {
    fn drain(&mut self, pipe: &mut impl Read) -> io::Result<bool> {
        let mut buf = [0; 8192];
        match pipe.read(&mut buf) {
            Ok(n) => {
                let keep = n.min(LIMIT - self.bytes.len());
                self.bytes.extend_from_slice(&buf[..keep]);
                self.truncated |= keep < n;
                Ok(n > 0)
            },
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(false)
            },
            Err(e) => Err(e),
        }
    }

    fn lines(&self, marker: &str, stream: &str, mut emit: impl FnMut(String)) {
        let prefix = format!("{marker} build {stream}: ");
        let mut budget = 32 * 1024usize;
        let mut remaining = 64;
        let mut truncated = self.truncated;
        'lines: for line in String::from_utf8_lossy(&self.bytes).lines() {
            let escaped = line.escape_debug().to_string();
            let mut rest = escaped.as_str();
            loop {
                let (chunk, tail) = rest.split_at(rest.floor_char_boundary(2048.min(rest.len())));
                let size = prefix.len() + chunk.len() + 128;
                if size > budget || remaining == 0 {
                    truncated = true;
                    break 'lines;
                }
                remaining -= 1;
                budget -= size;
                emit(format!("{prefix}{chunk}"));
                if tail.is_empty() {
                    break;
                }
                rest = tail;
            }
        }
        if truncated {
            emit(format!("{prefix}[truncated]"));
        }
    }
}

// execvp may retry a malformed executable as a shell script. Keep argv and
// PATH candidates in parent-owned storage and call execv directly instead.
struct Arguments {
    _strings: Vec<CString>,
    pointers: Vec<*const libc::c_char>,
}

// SAFETY: Each pointer references immutable storage owned by this value or
// is the final null. Moving the owner never moves the backing allocations.
unsafe impl Send for Arguments {}
unsafe impl Sync for Arguments {}

impl Arguments {
    fn new(program: &str, args: &[String]) -> Result<Self> {
        let strings = std::iter::once(program)
            .chain(args.iter().map(String::as_str))
            .map(CString::new)
            .collect::<Result<Vec<_>, _>>()
            .context("NUL in build argv")?;
        let pointers = strings
            .iter()
            .map(|s| s.as_ptr())
            .chain(std::iter::once(std::ptr::null()))
            .collect();
        Ok(Self {
            _strings: strings,
            pointers,
        })
    }

    fn exec(&self, path: &CString) -> io::Error {
        // SAFETY: Both buffers are NUL-terminated and live through execv.
        unsafe {
            libc::execv(path.as_ptr(), self.pointers.as_ptr());
        }
        io::Error::last_os_error()
    }
}

pub(crate) fn run(
    root: &Path,
    argv: &ManifestCommand,
    marker: &str,
    search: Option<&OsStr>,
    cancelled: impl Fn() -> bool,
    timeout: Duration,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    let (program, paths) = match &argv.program {
        ManifestProgram::Lookup(name) => (
            name,
            std::env::split_paths(search.unwrap_or_else(|| OsStr::new("/usr/bin:/bin")))
                .map(|dir| root.join(dir).join(name))
                .collect::<Vec<_>>(),
        ),
        ManifestProgram::RelativePath(path) => (path, vec![root.join(path)]),
    };
    let paths = paths
        .iter()
        .map(|path| CString::new(path.as_os_str().as_bytes()))
        .collect::<Result<Vec<_>, _>>()
        .context("invalid build program path")?;
    let args = Arguments::new(program, &argv.args)?;
    let mut command = Command::new(program);
    command.current_dir(root);
    let null = File::open("/dev/null").context("open build stdin")?;
    // SAFETY: only async-signal-safe descriptor operations in the child. Keep
    // std's error pipe open until exec so failed spawns retain their errno.
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(null.as_raw_fd(), 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            close_fds::set_fds_cloexec(3, &[]);
            let mut errno = libc::ENOENT;
            for path in &paths {
                let error = args.exec(path);
                match error.raw_os_error() {
                    Some(libc::ENOENT | libc::ENOTDIR) if paths.len() > 1 => {},
                    Some(libc::EACCES) => errno = libc::EACCES,
                    _ => return Err(error),
                }
            }
            Err(io::Error::from_raw_os_error(errno))
        });
    }
    anyhow::ensure!(!cancelled(), "build cancelled");
    let mut child = ProcessSupervisor::spawn(command)
        .with_context(|| format!("spawn build program {program:?}"))?;
    drop(child.pipes.stdin);
    let mut stdout = Output::default();
    let mut stderr = Output::default();
    let outcome = (|| -> Result<()> {
        loop {
            anyhow::ensure!(!cancelled(), "build cancelled");
            anyhow::ensure!(
                Instant::now() < deadline,
                "build timed out after {timeout:?}"
            );
            let out = stdout
                .drain(&mut child.pipes.stdout)
                .context("read build stdout")?;
            let err = stderr
                .drain(&mut child.pipes.stderr)
                .context("read build stderr")?;
            match child.supervisor.status().context("observe build")? {
                ProcessStatus::Exited(_) => return Ok(()),
                ProcessStatus::Retired(report) => bail!("lost build process: {report:?}"),
                ProcessStatus::Running if !out && !err => {
                    std::thread::park_timeout(Duration::from_millis(10))
                },
                _ => {},
            }
        }
    })();
    // Observe without consuming the wait status, then signal the original
    // group before reaping. Never wait for EOF from inherited descriptors.
    let report = child.supervisor.retire();
    for _ in 0..32 {
        let out = stdout
            .drain(&mut child.pipes.stdout)
            .context("finish build stdout")?;
        let err = stderr
            .drain(&mut child.pipes.stderr)
            .context("finish build stderr")?;
        if !out && !err {
            break;
        }
    }
    stdout.lines(marker, "stdout", |line| log::info!("{line}"));
    stderr.lines(marker, "stderr", |line| log::info!("{line}"));
    outcome?;
    match report.outcome {
        RetirementOutcome::Reaped(status) if status.success() => Ok(()),
        RetirementOutcome::Reaped(status) => bail!("build failed with {status}"),
        other => bail!("could not reap build: {other:?}"),
    }
}

#[cfg(test)]
#[path = "unit/manifest_build.rs"]
mod tests;
