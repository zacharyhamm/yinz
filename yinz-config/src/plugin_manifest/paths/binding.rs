//! Point-in-time directory evidence for #453. The reader owns file policy,
//! error precedence and the decision to complete after either reader outcome.
//! Matching observations cannot exclude changes between system calls.
use super::*;
#[cfg(any(target_os = "linux", test))]
use std::os::fd::AsRawFd;
#[cfg(test)]
use std::os::fd::RawFd;
use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::PathBuf};

const FLAGS: i32 = SEARCH_ACCESS | libc::O_DIRECTORY | libc::O_CLOEXEC;
#[cfg(target_os = "linux")]
const CAPACITY: usize = libc::PATH_MAX as usize;

#[derive(Clone, Copy, Debug)]
pub enum Mode<'a> {
    Local,
    Git(&'a Path),
}

#[derive(Debug)]
pub struct Operands<'a> {
    pub selected: &'a Path,
    pub parent: CString,
    pub leaf: CString,
    pub pin: Option<CString>,
}

#[derive(Debug)]
pub enum Refusal<'a> {
    Invalid { selected: &'a Path, mode: Mode<'a> },
    Unproven(Box<Initial<'a>>),
}

impl<'a> Operands<'a> {
    fn split(selected: &'a Path, mode: Mode<'a>) -> Result<Self, Refusal<'a>> {
        let bytes = selected.as_os_str().as_bytes();
        let (parent, leaf) = match bytes.iter().rposition(|&b| b == b'/') {
            Some(i) => bytes.split_at(i + 1),
            None => (&b"."[..], bytes),
        };
        let invalid = || Refusal::Invalid { selected, mode };
        let operand = |raw: &[u8]| {
            if raw.is_empty() {
                return Err(invalid());
            }
            CString::new(raw).map_err(|_| invalid())
        };
        if matches!(leaf, b"." | b"..") {
            return Err(invalid());
        }
        Ok(Self {
            selected,
            parent: operand(parent)?,
            leaf: operand(leaf)?,
            pin: match mode {
                Mode::Local => None,
                Mode::Git(pin) => Some(operand(pin.as_os_str().as_bytes())?),
            },
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    #[cfg(target_os = "linux")]
    Proc,
    #[cfg(target_os = "linux")]
    PrivateCwd { proc_errno: i32 },
    #[cfg(target_os = "macos")]
    GetPath,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gap {
    Native {
        operation: NativeOperation,
        errno: i32,
        statx_errno: Option<i32>,
        observed: Option<NativePathMetadata>,
    },
    #[cfg(target_os = "macos")]
    Supplemental(EvidenceGap, Option<NativePathMetadata>),
    #[cfg(target_os = "macos")]
    GetPath(i32),
    #[cfg(target_os = "linux")]
    ProcStat(i32),
    #[cfg(target_os = "linux")]
    WrongFilesystem,
    #[cfg(target_os = "linux")]
    Spawn(Option<i32>),
    #[cfg(target_os = "linux")]
    Isolate(i32),
    #[cfg(target_os = "linux")]
    Join,
    #[cfg(target_os = "linux")]
    ChangeDirectory(i32),
    #[cfg(target_os = "linux")]
    GetCwd(i32),
    Malformed,
    #[cfg(any(target_os = "linux", test))]
    Truncated,
}

type Observation<T> = Result<T, Gap>;

#[derive(Debug)]
pub struct Directory {
    pub identity: Observation<NativeSelection>,
    pub live: Observation<(NativePathMetadata, libc::nlink_t)>,
    pub search: Observation<NativeSelection>,
    pub spelling: Observation<PathBuf>,
}

#[derive(Debug)]
pub struct Role {
    pub named: Observation<NativeSelection>,
    // An open error here means the dependent fd observations were not run.
    pub held: Observation<Directory>,
    pub fresh: Observation<Directory>,
}

// Use OsStr for exact equality across passes. Path equality normalizes
// separators and dot components.
type Witness<'a> = (NativePathMetadata, &'a OsStr);

impl Role {
    /// A successful proof has exactly one identity and one physical path.
    /// Keep the individual observations above even on disagreement.
    fn proof(&self) -> Option<Witness<'_>> {
        let named = self.named.ok()?.required().ok()?;
        let held = self.held.as_ref().ok()?;
        let identity = held.identity.ok()?.required().ok()?;
        let spelling = held.spelling.as_deref().ok()?.as_os_str();
        if identity.file_type != libc::S_IFDIR || !identity.agrees(named).ok()? {
            return None;
        }
        for dir in [held, self.fresh.as_ref().ok()?] {
            let (live, links) = dir.live.ok()?;
            if links == 0
                || live.object() != identity.object()
                || dir.identity.ok()?.required().ok()? != identity
                || !identity.agrees(dir.search.ok()?.required().ok()?).ok()?
                || dir.spelling.as_deref().ok()?.as_os_str() != spelling
            {
                return None;
            }
        }
        Some((identity, spelling))
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Relation {
    Equal,
    Descendant,
    Outside,
}

#[derive(Debug)]
pub struct Pass {
    pub parent: Role,
    pub pin: Option<Role>,
    pub held_relation: Option<Relation>,
    pub fresh_relation: Option<Relation>,
}

impl Pass {
    fn new(parent: Role, pin: Option<Role>) -> Self {
        // Evaluate containment even when the identities disagree. Both paths
        // are retained in their respective observations.
        let relation = |get: fn(&Role) -> &Observation<Directory>| {
            let path = |role| get(role).as_ref().ok()?.spelling.as_deref().ok();
            let base = path(&parent)?;
            let root = path(pin.as_ref()?)?;
            Some(if base.as_os_str() == root.as_os_str() {
                Relation::Equal
            } else if base.starts_with(root) {
                Relation::Descendant
            } else {
                Relation::Outside
            })
        };
        Self {
            held_relation: relation(|r| &r.held),
            fresh_relation: relation(|r| &r.fresh),
            parent,
            pin,
        }
    }

    fn proof(&self) -> Option<(Witness<'_>, Option<Witness<'_>>)> {
        let parent = self.parent.proof()?;
        let Some(pin) = &self.pin else {
            return Some((parent, None));
        };
        let root = pin.proof()?;
        if self.held_relation != self.fresh_relation {
            return None;
        }
        match self.held_relation {
            Some(Relation::Equal) if parent.0 == root.0 => {},
            Some(Relation::Descendant) => {},
            _ => return None,
        }
        Some((parent, Some(root)))
    }
}

#[derive(Debug)]
pub struct Initial<'a> {
    pub operands: Operands<'a>,
    pub source: Source,
    pub pass: Pass,
}

#[derive(Debug)]
#[must_use]
pub struct Completion<'a> {
    pub initial: Initial<'a>,
    pub closing: Pass,
}

impl Completion<'_> {
    pub fn confirmed(&self) -> bool {
        let Some(current) = self.closing.proof() else {
            return false;
        };
        self.initial.pass.proof() == Some(current)
            && self.initial.pass.fresh_relation == self.closing.fresh_relation
    }
}

pub struct Binding<'a> {
    initial: Initial<'a>,
    parent: OwnedFd,
    pin: Option<OwnedFd>,
    probe: Probe,
}

impl<'a> Binding<'a> {
    pub fn initial(&self) -> &Initial<'a> {
        &self.initial
    }

    /// The same borrow serves the manifest reader and declaration lookup.
    pub fn parent(&self) -> BorrowedFd<'_> {
        self.parent.as_fd()
    }

    pub fn directory_path(&self, fd: BorrowedFd<'_>) -> Observation<PathBuf> {
        self.probe
            .spell(Some(self.initial.source), &[fd])
            .1
            .pop()
            .expect("one spelling per directory")
    }

    /// Local selections reuse the parent. A Git proof always owns its pin,
    /// even when the two directories are identical.
    #[cfg(test)]
    pub fn root(&self) -> BorrowedFd<'_> {
        self.pin.as_ref().unwrap_or(&self.parent).as_fd()
    }

    /// Repeat both original lookups from the live cwd and release all owners.
    pub fn complete(self) -> Completion<'a> {
        let Self {
            initial,
            parent,
            pin,
            probe,
        } = self;
        let (_, closing, ..) =
            probe.observe(&initial.operands, Some(initial.source), Some(parent), pin);
        Completion { initial, closing }
    }
}

/// Bind only the directories. The final component is opaque to this step.
pub fn bind<'a>(selected: &'a Path, mode: Mode<'a>) -> Result<Binding<'a>, Refusal<'a>> {
    Probe::default().bind(selected, mode)
}

// The hook is invocation-local and can perturb individual observations only.
#[cfg(test)]
pub enum Event<'a> {
    Native(Request<'a>, &'a mut NativeResult),
    Spelling(RawFd, &'a mut Observation<PathBuf>),
    #[cfg(target_os = "linux")]
    ProcOpen,
    #[cfg(target_os = "linux")]
    Spawn,
    #[cfg(target_os = "linux")]
    Joining,
    #[cfg(target_os = "linux")]
    Isolate,
    #[cfg(target_os = "linux")]
    Change(RawFd),
    #[cfg(target_os = "linux")]
    GetCwd(RawFd),
}

#[cfg(test)]
type Hook = dyn Fn(Event<'_>) -> Result<(), i32> + Sync;

#[derive(Default)]
pub struct Probe {
    #[cfg(test)]
    pub hook: Option<Box<Hook>>,
}

struct Opened {
    named: Observation<NativeSelection>,
    held: Observation<OwnedFd>,
    fresh: Observation<OwnedFd>,
}

impl Probe {
    #[cfg(test)]
    fn event(&self, event: Event<'_>) -> Result<(), i32> {
        self.hook.as_ref().map_or(Ok(()), |hook| hook(event))
    }

    fn call(&self, fd: BorrowedFd<'_>, call: Call<'_>) -> Observation<Reply> {
        native::acquire(Request { fd, call }, |request| {
            let result = native::dispatch(request);
            #[cfg(test)]
            let result = {
                let mut result = result;
                self.event(Event::Native(request, &mut result)).and(result)
            };
            Some(result)
        })
        .map_err(|failure| match failure.cause {
            Cause::Io(errno) => Gap::Native {
                operation: failure.operation,
                errno,
                statx_errno: failure.statx_errno,
                observed: failure.observed,
            },
            #[cfg(target_os = "macos")]
            Cause::Gap(gap) => Gap::Supplemental(gap, failure.observed),
            Cause::Exhausted => unreachable!("binding dispatch always attempts the call"),
        })
    }

    fn open(&self, name: &CStr, held: Option<OwnedFd>) -> Opened {
        let at = nix::fcntl::AT_FDCWD;
        let open = || {
            self.call(at, Call::OpenAt { name, flags: FLAGS })
                .map(Reply::directory)
        };
        Opened {
            named: self
                .call(at, Call::StatAt { name, flags: 0 })
                .map(Reply::selection),
            held: held.map_or_else(open, Ok),
            fresh: open(),
        }
    }

    fn directory(&self, fd: BorrowedFd<'_>, spelling: Observation<PathBuf>) -> Directory {
        Directory {
            identity: self.call(fd, Call::Stat).map(Reply::selection),
            live: self.call(fd, Call::Liveness).map(|reply| match reply {
                Reply::Liveness(object, links) => (object, links),
                _ => unreachable!("liveness dispatch"),
            }),
            search: self
                .call(
                    fd,
                    Call::StatAt {
                        name: c".",
                        flags: 0,
                    },
                )
                .map(Reply::selection),
            spelling,
        }
    }

    fn observe(
        &self,
        operands: &Operands<'_>,
        source: Option<Source>,
        parent: Option<OwnedFd>,
        pin: Option<OwnedFd>,
    ) -> (Source, Pass, Option<OwnedFd>, Option<OwnedFd>) {
        // Resolve both original operands on the caller, including at completion.
        let base = self.open(&operands.parent, parent);
        let root = operands.pin.as_ref().map(|name| self.open(name, pin));
        let fds: Vec<_> = std::iter::once(&base)
            .chain(&root)
            .flat_map(|role| [&role.held, &role.fresh])
            .filter_map(|open| open.as_ref().ok().map(AsFd::as_fd))
            .collect();
        let (source, spellings) = self.spell(source, &fds);
        let mut spellings = spellings.into_iter();
        let mut observe = |open: &Observation<OwnedFd>| {
            let fd = open.as_ref().map_err(|&gap| gap)?.as_fd();
            let spelling = spellings.next().expect("one spelling per opened directory");
            #[cfg(test)]
            let spelling = {
                let mut result = spelling;
                self.event(Event::Spelling(fd.as_raw_fd(), &mut result))
                    .expect("spelling hook");
                result
            };
            Ok(self.directory(fd, spelling))
        };
        let mut role = |open: &Opened| Role {
            named: open.named,
            held: observe(&open.held),
            fresh: observe(&open.fresh),
        };
        let pass = Pass::new(role(&base), root.as_ref().map(role));
        (source, pass, base.held.ok(), root.and_then(|r| r.held.ok()))
    }

    pub fn bind<'a>(self, selected: &'a Path, mode: Mode<'a>) -> Result<Binding<'a>, Refusal<'a>> {
        let operands = Operands::split(selected, mode)?;
        let (source, pass, parent, pin) = self.observe(&operands, None, None, None);
        let initial = Initial {
            operands,
            source,
            pass,
        };
        if let Some(parent) = parent
            && initial.pass.proof().is_some()
        {
            Ok(Binding {
                initial,
                parent,
                pin,
                probe: self,
            })
        } else {
            Err(Refusal::Unproven(Box::new(initial)))
        }
    }
}

type Spellings = Vec<Observation<PathBuf>>;

pub fn physical(bytes: &[u8]) -> Observation<PathBuf> {
    if !bytes.starts_with(b"/")
        || bytes.contains(&0)
        || (bytes != b"/"
            && bytes[1..]
                .split(|&b| b == b'/')
                .any(|part| matches!(part, b"" | b"." | b"..")))
    {
        return Err(Gap::Malformed);
    }
    Ok(PathBuf::from(OsStr::from_bytes(bytes)))
}

#[cfg(target_os = "macos")]
impl Probe {
    fn spell(&self, _: Option<Source>, fds: &[BorrowedFd<'_>]) -> (Source, Spellings) {
        let paths = fds.iter().map(|fd| {
            let name =
                rustix::fs::getpath(fd).map_err(|errno| Gap::GetPath(errno.raw_os_error()))?;
            physical(name.to_bytes())
        });
        (Source::GetPath, paths.collect())
    }
}

#[cfg(target_os = "linux")]
impl Probe {
    fn proc_directory(&self) -> Observation<OwnedFd> {
        #[cfg(test)]
        self.event(Event::ProcOpen).map_err(|errno| Gap::Native {
            operation: NativeOperation::OpenAt,
            errno,
            statx_errno: None,
            observed: None,
        })?;
        let dir = self
            .call(
                nix::fcntl::AT_FDCWD,
                Call::OpenAt {
                    // After unshare(CLONE_FILES), /proc/self/fd can name
                    // unrelated descriptors in the thread group leader.
                    name: c"/proc/thread-self/fd",
                    flags: FLAGS | libc::O_NOFOLLOW,
                },
            )?
            .directory();
        // Keep the verified directory open across the batch so all readlinkat
        // calls use it.
        let fs = nix::sys::statfs::fstatfs(&dir).map_err(|e| Gap::ProcStat(errno(e)))?;
        if fs.filesystem_type() != nix::sys::statfs::PROC_SUPER_MAGIC {
            return Err(Gap::WrongFilesystem);
        }
        Ok(dir)
    }

    fn proc_path(&self, dir: BorrowedFd<'_>, fd: BorrowedFd<'_>) -> Observation<PathBuf> {
        let name = CString::new(fd.as_raw_fd().to_string()).expect("decimal fd has no NUL");
        let Reply::Link(link) = self.call(
            dir,
            Call::ReadLink {
                name: &name,
                capacity: CAPACITY,
            },
        )?
        else {
            unreachable!("readlink dispatch")
        };
        if link.as_bytes().len() >= CAPACITY {
            return Err(Gap::Truncated);
        }
        // A real directory can end in " (deleted)". Check liveness with
        // fstat for each fd instead of interpreting or stripping a suffix.
        physical(link.as_bytes())
    }

    fn spell(&self, source: Option<Source>, fds: &[BorrowedFd<'_>]) -> (Source, Spellings) {
        let source = if let Some(private @ Source::PrivateCwd { .. }) = source {
            private
        } else {
            match self.proc_directory() {
                Ok(dir) => {
                    return (
                        Source::Proc,
                        fds.iter()
                            .map(|&fd| self.proc_path(dir.as_fd(), fd))
                            .collect(),
                    )
                },
                Err(Gap::Native {
                    errno: proc_errno @ (libc::ENOENT | libc::ENOTDIR | libc::EACCES | libc::EPERM),
                    ..
                }) if source.is_none() => Source::PrivateCwd { proc_errno },
                Err(gap) => return (Source::Proc, vec![Err(gap); fds.len()]),
            }
        };
        let paths = self
            .private_paths(fds)
            .unwrap_or_else(|gap| vec![Err(gap); fds.len()]);
        (source, paths)
    }

    fn private_paths(&self, fds: &[BorrowedFd<'_>]) -> Observation<Spellings> {
        std::thread::scope(|scope| {
            #[cfg(test)]
            self.event(Event::Spawn).map_err(|e| Gap::Spawn(Some(e)))?;
            let worker = std::thread::Builder::new()
                .spawn_scoped(scope, || {
                    #[cfg(test)]
                    self.event(Event::Isolate).map_err(Gap::Isolate)?;
                    // Detach only the worker's filesystem state. No fchdir is
                    // permitted until its cwd is private.
                    nix::sched::unshare(nix::sched::CloneFlags::CLONE_FS)
                        .map_err(|e| Gap::Isolate(errno(e)))?;
                    Ok(fds.iter().map(|&fd| self.cwd_path(fd)).collect())
                })
                .map_err(|e| Gap::Spawn(e.raw_os_error()))?;
            #[cfg(test)]
            self.event(Event::Joining).expect("joining hook");
            worker.join().map_err(|_| Gap::Join)?
        })
    }

    fn cwd_path(&self, fd: BorrowedFd<'_>) -> Observation<PathBuf> {
        #[cfg(test)]
        self.event(Event::Change(fd.as_raw_fd()))
            .map_err(Gap::ChangeDirectory)?;
        nix::unistd::fchdir(fd).map_err(|e| Gap::ChangeDirectory(errno(e)))?;
        #[cfg(test)]
        self.event(Event::GetCwd(fd.as_raw_fd()))
            .map_err(Gap::GetCwd)?;
        // This is the system call, without the C library's fallback for an unreachable path.
        let name = rustix::process::getcwd(Vec::with_capacity(CAPACITY))
            .map_err(|errno| Gap::GetCwd(errno.raw_os_error()))?;
        physical(name.to_bytes())
    }
}
