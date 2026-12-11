//! Private permission fixtures. Cooperating constructors serialize membership,
//! but release the registry lock while a test holds its own record lease.
//! Only a complete publication permits recovery. No legacy or recursive cleanup.
use super::{cstr, Census, RestrictedMode, NOFOLLOW, SEARCH};
use anyhow::{bail, ensure, Context, Result};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashSet},
    ffi::{CStr, CString},
    fs::{self, File, TryLockError},
    io,
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd, FromRawFd, IntoRawFd},
        unix::fs::{MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};
use uuid::Uuid;

const SAFE: i32 = libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
const DIR: i32 = SAFE | libc::O_DIRECTORY;
const CREATE: i32 = SAFE | libc::O_CREAT | libc::O_EXCL | libc::O_RDWR;
const MAX: usize = 64;
const CONTROL_SLOTS: usize = 8;
const LIMIT: usize = 16 * 1024;
const PREFIX: &str = "user.yinz547.";
pub(super) const COMPONENT: &CStr = c"ordinary-directory-with-a-long-name-0123456789abcdefgh";
pub(super) const DEPTH: usize = libc::PATH_MAX as usize / (COMPONENT.to_bytes().len() + 1) + 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum Kind {
    Early,
    Denied,
    Search,
    Deep,
    Ancestor,
}

impl Kind {
    fn chain(self) -> &'static [&'static CStr] {
        match self {
            Self::Early => &[],
            Self::Denied => &[c"denied"],
            Self::Search => &[c"search-only"],
            Self::Deep => &[COMPONENT; DEPTH],
            Self::Ancestor => &[c"repo", c"team", c"nested"],
        }
    }

    fn terminal(self) -> &'static CStr {
        if self == Self::Early {
            c"restore-on-error"
        } else {
            c"plugin.py"
        }
    }

    fn pinned(self) -> bool {
        matches!(self, Self::Early | Self::Deep)
    }

    fn allows(self, name: &CStr, mode: u32) -> bool {
        mode == 0o700
            || match self {
                Self::Denied => name == c"denied" && mode == 0o600,
                Self::Search => name == c"search-only" && matches!(mode, 0o100 | 0o300),
                Self::Ancestor => name == c"team" && mode == 0o100,
                _ => false,
            }
    }
}

// Synchronous, per-constructor observations. A test can fail an operation
// or vary a measured witness, never supply a successful validation result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Start,
    Count(usize),
    Recount,
    Retained(usize),
    Reserve,
    Reserved,
    Write,
    Published,
}
enum Point<'a> {
    Gate(Phase, &'a File),
    Locked(Uuid, &'a File),
    Open(Uuid, &'a CStr, i32, Option<&'a File>),
    Read(Uuid, &'a CStr, &'a File, usize),
    Names(Uuid, &'a CStr, &'a mut [u8]),
    Bytes(Uuid, &'a mut [u8]),
    Verified(Uuid),
    Change(Uuid, &'static str, &'a CStr),
}
type Watch<'a> = dyn Fn(Point<'_>) -> Result<()> + 'a;
fn quiet(_: Point<'_>) -> Result<()> {
    Ok(())
}

#[derive(Clone, Copy)]
struct Ops<'a> {
    id: Uuid,
    watch: &'a Watch<'a>,
}

fn ok(rc: i32) -> io::Result<()> {
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn open(parent: &File, name: &CStr, flags: i32) -> io::Result<File> {
    // SAFETY: the parent and terminated component live through the call.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags, 0o600u32) };
    ok(fd)?;
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn mkdir(parent: &File, name: &CStr) -> io::Result<()> {
    ok(unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) })
}

fn unlink(parent: &File, name: &CStr, dir: bool) -> io::Result<()> {
    let flags = if dir { libc::AT_REMOVEDIR } else { 0 };
    ok(unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Id(u64, u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Info {
    id: Id,
    mode: u32,
    links: u64,
    size: i64,
}

fn stat(file: &File, name: Option<&CStr>) -> io::Result<Info> {
    let mut out = MaybeUninit::<libc::stat>::uninit();
    let fd = file.as_raw_fd();
    // SAFETY: both calls initialize out on success only.
    let s = unsafe {
        ok(match name {
            Some(n) => libc::fstatat(fd, n.as_ptr(), out.as_mut_ptr(), NOFOLLOW),
            None => libc::fstat(fd, out.as_mut_ptr()),
        })?;
        out.assume_init()
    };
    if s.st_uid != unsafe { libc::geteuid() } {
        return Err(io::Error::other("foreign fixture"));
    }
    Ok(Info {
        id: Id(s.st_dev as _, s.st_ino as _),
        mode: s.st_mode as _,
        links: s.st_nlink as _,
        size: s.st_size,
    })
}

impl Info {
    fn perms(self) -> u32 {
        self.mode & 0o7777
    }
    fn directory(self) -> Result<Id> {
        ensure!(self.mode as libc::mode_t & libc::S_IFMT == libc::S_IFDIR);
        Ok(self.id)
    }
    fn regular(self, size: usize, links: u64) -> Result<Id> {
        ensure!(self.mode as libc::mode_t == libc::S_IFREG | 0o600);
        ensure!(self.links == links && self.size == size as i64);
        Ok(self.id)
    }
}

fn binding(parent: &File, name: &CStr, file: &File) -> Result<Info> {
    let held = stat(file, None)?;
    let named = stat(parent, Some(name))?;
    // Directory size and link count may change during legitimate admissions
    // before we take the gate. Compare those fields only for regular files.
    ensure!(
        named.id == held.id && named.mode == held.mode,
        "binding changed: {name:?}"
    );
    if held.mode as libc::mode_t & libc::S_IFMT == libc::S_IFREG {
        ensure!(named == held);
    }
    Ok(held)
}

fn private(parent: &File, name: &CStr, file: &File) -> Result<Id> {
    let info = binding(parent, name, file)?;
    ensure!(info.perms() == 0o700);
    info.directory()
}

fn lookup(parent: &File, name: &CStr) -> Result<Option<Info>> {
    match stat(parent, Some(name)) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

struct Stream(*mut libc::DIR);
impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            libc::closedir(self.0);
        }
    }
}

// Reopen "." for an independent offset. A dup would share the EOF position.
fn listing(
    dir: &File,
    max: usize,
    mut visit: impl FnMut(Option<usize>) -> Result<()>,
) -> Result<Vec<CString>> {
    // A fresh 0600 handle can be listed but cannot look up even ".".
    let fd = if stat(dir, None)?.perms() == 0o600 {
        dir.try_clone()?
    } else {
        open(dir, c".", DIR)?
    };
    let raw = unsafe { libc::fdopendir(fd.as_raw_fd()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error().into());
    }
    let _ = fd.into_raw_fd();
    let stream = Stream(raw);
    let mut names = vec![];
    visit(None)?;
    for _ in 0..max + 3 {
        // SAFETY: capture errno immediately and copy d_name before readdir
        // can reuse the storage. Allow both dots and one EOF/overflow probe.
        let name = unsafe {
            #[cfg(target_os = "linux")]
            let slot = libc::__errno_location();
            #[cfg(target_os = "macos")]
            let slot = libc::__error();
            *slot = 0;
            let ent = libc::readdir(stream.0);
            if ent.is_null() {
                let error = *slot;
                ensure!(
                    error == 0,
                    "readdir: {}",
                    io::Error::from_raw_os_error(error)
                );
                visit(Some(names.len()))?;
                return Ok(names);
            }
            CStr::from_ptr((*ent).d_name.as_ptr()).to_owned()
        };
        if !matches!(name.to_bytes(), b"." | b"..") {
            ensure!(names.len() < max, "directory overflow");
            names.push(name);
        }
    }
    bail!("directory never reached EOF")
}

// Check both the stream and every exact slot. Only ENOENT proves absence.
// Search-only directories are enumerated later under scoped restoration.
fn entries(dir: &File, expected: &[&CStr]) -> Result<Vec<Option<Info>>> {
    let mut names = if stat(dir, None)?.perms() & 0o400 != 0 {
        Some(listing(dir, expected.len(), |_| Ok(()))?)
    } else {
        None
    };
    let mut found = vec![];
    for name in expected {
        let item = lookup(dir, name)?;
        if let Some(names) = &mut names {
            let index = names.iter().position(|n| n.as_c_str() == *name);
            ensure!(item.is_some() == index.is_some());
            if let Some(i) = index {
                names.swap_remove(i);
            }
        }
        found.push(item);
    }
    ensure!(names.is_none_or(|v| v.is_empty()), "unexpected entry");
    Ok(found)
}

impl Ops<'_> {
    fn change(self, op: &'static str, name: &CStr) -> Result<()> {
        (self.watch)(Point::Change(self.id, op, name))
    }
    fn remove(self, dir: &File, name: &CStr, directory: bool) -> Result<()> {
        self.change(if directory { "rmdir" } else { "unlink" }, name)?;
        unlink(dir, name, directory).context("remove fixture component")
    }

    fn data(self, parent: &File, name: &CStr) -> Result<File> {
        let flags = SAFE | libc::O_RDONLY;
        // Report exactly the flags passed to openat and the resulting object.
        let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
        let file = ok(fd).map(|()| unsafe { File::from_raw_fd(fd) });
        (self.watch)(Point::Open(self.id, name, flags, file.as_ref().ok()))?;
        Ok(file?)
    }

    fn read(self, file: &File, name: &CStr, size: usize) -> Result<Vec<u8>> {
        let mut bytes = vec![0; size + 1];
        // One exact read and an EOF check. Fail closed on short I/O or EINTR.
        for offset in [0, size] {
            let dst = if offset == 0 {
                &mut bytes[..size]
            } else {
                &mut bytes[size..]
            };
            (self.watch)(Point::Read(self.id, name, file, dst.len()))?;
            let n = unsafe {
                libc::pread(
                    file.as_raw_fd(),
                    dst.as_mut_ptr().cast(),
                    dst.len(),
                    offset as _,
                )
            };
            ensure!(n == (size - offset) as isize, "invalid fixture read");
        }
        bytes.pop();
        Ok(bytes)
    }

    fn write(self, file: &File, name: &CStr, bytes: &[u8]) -> Result<()> {
        self.change("write", name)?;
        let n = unsafe { libc::write(file.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
        ensure!(n == bytes.len() as isize, "short fixture write");
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Directory {
    id: Id,
    token: Uuid,
}

fn attribute(token: Uuid) -> CString {
    cstr(format!("{PREFIX}{}", token.simple()))
}

fn stamp(dir: &File, token: Uuid) -> io::Result<()> {
    let name = attribute(token);
    // The random attribute *name* is observable even without read permission
    // for the directory entries or the attribute value.
    unsafe {
        #[cfg(target_os = "linux")]
        let rc = libc::fsetxattr(
            dir.as_raw_fd(),
            name.as_ptr(),
            std::ptr::null(),
            0,
            libc::XATTR_CREATE,
        );
        #[cfg(target_os = "macos")]
        let rc = libc::fsetxattr(
            dir.as_raw_fd(),
            name.as_ptr(),
            std::ptr::null(),
            0,
            0,
            libc::XATTR_CREATE,
        );
        ok(rc)
    }
}

fn attributes(parent: &File, name: &CStr, dir: &File, buf: &mut [u8; 4096]) -> Result<usize> {
    let before = binding(parent, name, dir)?;
    #[cfg(target_os = "linux")]
    let n = if before.perms() & 0o400 == 0 {
        // O_PATH does not support flistxattr. Follow only the kernel reference
        // to the held parent. llistxattr never follows the final component.
        ensure!(name == c"search-only" || name == c"team");
        let link = format!("/proc/self/fd/{}", parent.as_raw_fd());
        let held = stat(parent, None)?;
        let resolved = fs::metadata(&link)?;
        ensure!(Id(resolved.dev(), resolved.ino()) == held.directory()?);
        let path = cstr(format!("{link}/{}", name.to_str()?));
        unsafe { libc::llistxattr(path.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) }
    } else {
        unsafe { libc::flistxattr(dir.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) }
    };
    #[cfg(target_os = "macos")]
    let n = unsafe { libc::flistxattr(dir.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
    if n < 0 {
        return Err(io::Error::last_os_error()).context("directory witness");
    }
    ensure!(binding(parent, name, dir)? == before);
    Ok(usize::try_from(n)?)
}

impl Directory {
    fn verify(self, ops: Ops<'_>, parent: &File, name: &CStr, dir: &File) -> Result<()> {
        ensure!(binding(parent, name, dir)?.directory()? == self.id);
        let mut buf = [0; 4096];
        let n = attributes(parent, name, dir, &mut buf)?;
        let bytes = buf.get_mut(..n).context("oversized attributes")?;
        (ops.watch)(Point::Names(ops.id, name, bytes))?;
        let names = bytes.strip_suffix(&[0]).context("missing attribute list")?;
        let mut matched = false;
        for raw in names.split(|b| *b == 0) {
            ensure!(!raw.is_empty());
            if raw.starts_with(PREFIX.as_bytes()) {
                ensure!(
                    !matched && raw == attribute(self.token).as_bytes(),
                    "wrong directory witness"
                );
                matched = true;
            }
        }
        ensure!(matched, "no directory witness");
        Ok(())
    }
}

// Version fixes the ordered slots, types, initial/allowed modes, file sizes
// and link rules. No variable lengths or paths are taken from disk.
#[derive(Debug, PartialEq, Eq)]
struct Manifest {
    kind: Kind,
    record: Uuid,
    registry: Id,
    marker: Id,
    lease: Id,
    // record, payload, optional unrelated, then chain in descent order
    dirs: Vec<Directory>,
    terminal: Option<(Id, Uuid)>,
}

fn take<const N: usize>(bytes: &mut &[u8]) -> Result<[u8; N]> {
    let (head, tail) = bytes.split_first_chunk().context("truncated inventory")?;
    *bytes = tail;
    Ok(*head)
}

fn v4(id: Uuid) -> bool {
    id.get_version_num() == 4 && id.get_variant() == uuid::Variant::RFC4122
}

impl Id {
    fn encode(self, bytes: &mut Vec<u8>) {
        bytes.extend(self.0.to_le_bytes());
        bytes.extend(self.1.to_le_bytes());
    }
    fn decode(bytes: &mut &[u8]) -> Result<Self> {
        Ok(Self(
            u64::from_le_bytes(take(bytes)?),
            u64::from_le_bytes(take(bytes)?),
        ))
    }
}

impl Manifest {
    fn encode(&self) -> Vec<u8> {
        let mut bytes = b"Y547\x01".to_vec();
        bytes.push(self.kind as u8);
        bytes.extend(unsafe { libc::geteuid() }.to_le_bytes());
        bytes.extend(self.record.as_bytes());
        for id in [self.registry, self.marker, self.lease] {
            id.encode(&mut bytes);
        }
        for d in &self.dirs {
            d.id.encode(&mut bytes);
            bytes.extend(d.token.as_bytes());
        }
        if let Some((id, token)) = self.terminal {
            id.encode(&mut bytes);
            bytes.extend(token.as_bytes());
        }
        bytes
    }

    fn decode(mut bytes: &[u8]) -> Result<Self> {
        ensure!(&take::<5>(&mut bytes)? == b"Y547\x01");
        let [code] = take(&mut bytes)?;
        let kind = [
            Kind::Early,
            Kind::Denied,
            Kind::Search,
            Kind::Deep,
            Kind::Ancestor,
        ]
        .into_iter()
        .find(|k| *k as u8 == code)
        .context("unknown kind")?;
        ensure!(u32::from_le_bytes(take(&mut bytes)?) == unsafe { libc::geteuid() });
        let record = Uuid::from_bytes(take(&mut bytes)?);
        let registry = Id::decode(&mut bytes)?;
        let marker = Id::decode(&mut bytes)?;
        let lease = Id::decode(&mut bytes)?;
        let mut ids = HashSet::new();
        let mut tokens = HashSet::new();
        for id in [registry, marker, lease] {
            ensure!(id.1 != 0 && id.0 == registry.0 && ids.insert(id));
        }
        ensure!(v4(record) && tokens.insert(record));
        let mut slot = || -> Result<(Id, Uuid)> {
            let id = Id::decode(&mut bytes)?;
            let token = Uuid::from_bytes(take(&mut bytes)?);
            ensure!(id.1 != 0 && id.0 == registry.0 && ids.insert(id));
            ensure!(v4(token) && tokens.insert(token));
            Ok((id, token))
        };
        let mut dirs = vec![];
        for _ in 0..2 + usize::from(kind == Kind::Ancestor) + kind.chain().len() {
            let (id, token) = slot()?;
            dirs.push(Directory { id, token });
        }
        let terminal = (kind != Kind::Denied).then(slot).transpose()?;
        ensure!(bytes.is_empty());
        Ok(Self {
            kind,
            record,
            registry,
            marker,
            lease,
            dirs,
            terminal,
        })
    }

    fn chain(&self) -> &[Directory] {
        &self.dirs[2 + usize::from(self.kind == Kind::Ancestor)..]
    }

    fn pins(&self) -> Vec<CString> {
        if self.kind.pinned() {
            let token = self.terminal.expect("pinned layout").1;
            [0, 1]
                .map(|i| cstr(format!("proof-{}-{i}", token.simple())))
                .into()
        } else {
            vec![]
        }
    }
}

fn envelope(dir: &File) -> Result<()> {
    let items = entries(dir, &[c"marker", c"lease", c"payload"])?;
    ensure!(items[0].is_some() && items[1].is_some());
    Ok(())
}

struct Record<'a> {
    ops: Ops<'a>,
    registry: &'a File,
    name: CString,
    dir: File,
    marker: File,
    lease: &'a File,
    manifest: Manifest,
}

impl<'a> Record<'a> {
    // The caller holds this exact lease, acquired once and retained through rmdir.
    fn verify(ops: Ops<'a>, registry: &'a File, lease: &'a File) -> Result<Self> {
        let name = cstr(ops.id.to_string());
        let dir = open(registry, &name, DIR)?;
        let record = private(registry, &name, &dir)?;
        envelope(&dir)?;
        let marker = ops.data(&dir, c"marker")?;
        let a = binding(&dir, c"marker", &marker)?;
        let b = binding(&dir, c"lease", lease)?;
        let size = usize::try_from(a.size)?;
        ensure!(size > 0 && size <= LIMIT);
        a.regular(size, 1)?;
        b.regular(size, 1)?;
        let bytes = ops.read(&marker, c"marker", size)?;
        ensure!(bytes == ops.read(lease, c"lease", size)?);
        let manifest = Manifest::decode(&bytes)?;
        ensure!(
            manifest.record == ops.id && manifest.registry == stat(registry, None)?.directory()?
        );
        ensure!(manifest.marker == a.id && manifest.lease == b.id && manifest.dirs[0].id == record);
        let this = Self {
            ops,
            registry,
            name,
            dir,
            marker,
            lease,
            manifest,
        };
        this.check_evidence()?;
        Ok(this)
    }

    fn check_record(&self) -> Result<()> {
        private(self.registry, &self.name, &self.dir)?;
        self.manifest.dirs[0].verify(self.ops, self.registry, &self.name, &self.dir)
    }

    fn check_evidence(&self) -> Result<()> {
        self.check_record()?;
        envelope(&self.dir)?;
        let m = &self.manifest;
        let size = m.encode().len();
        ensure!(binding(&self.dir, c"marker", &self.marker)?.regular(size, 1)? == m.marker);
        ensure!(binding(&self.dir, c"lease", self.lease)?.regular(size, 1)? == m.lease);
        Ok(())
    }

    fn child(&self, parent: &File, name: &CStr, expected: Directory, s: Info) -> Result<File> {
        ensure!(s.directory()? == expected.id && self.manifest.kind.allows(name, s.perms()));
        let flags = if s.perms() & 0o400 == 0 {
            SEARCH | SAFE
        } else {
            DIR
        };
        let dir = open(parent, name, flags)?;
        ensure!(binding(parent, name, &dir)? == s);
        expected.verify(self.ops, parent, name, &dir)?;
        Ok(dir)
    }

    fn terminal(&self, leaf: &File) -> Result<bool> {
        let m = &self.manifest;
        let Some((id, token)) = m.terminal else {
            entries(leaf, &[])?;
            return Ok(false);
        };
        let name = m.kind.terminal();
        if m.kind.pinned() {
            if let Some(info) = lookup(leaf, name)? {
                ensure!(info.pin(3)? == id);
                return Ok(true);
            }
            return Ok(false);
        }
        // Open before checking type, so directory controls exercise the
        // same nonblocking open as regular witnesses, but never a data read.
        let Some(info) = entries(leaf, &[name])?[0] else {
            return Ok(false);
        };
        let file = self.ops.data(leaf, name)?;
        ensure!(binding(leaf, name, &file)? == info && info.regular(16, 1)? == id);
        let mut bytes = self.ops.read(&file, name, 16)?;
        (self.ops.watch)(Point::Bytes(self.ops.id, &mut bytes))?;
        ensure!(bytes == token.as_bytes() && binding(leaf, name, &file)? == info);
        Ok(true)
    }

    fn check_pins(&self, payload: &File, terminal: bool) -> Result<bool> {
        let pins = self.manifest.pins();
        if pins.is_empty() {
            return Ok(false);
        }
        let a = lookup(payload, &pins[0])?;
        let b = lookup(payload, &pins[1])?;
        if !terminal && a.is_none() && b.is_none() {
            return Ok(false);
        }
        let id = self.manifest.terminal.context("missing pin identity")?.0;
        ensure!(a == b && a.context("missing pair")?.pin(2 + u64::from(terminal))? == id);
        Ok(true)
    }

    // One linear branch plus an optional comparison root. Descent and ascent
    // use constant descriptors even when the full path exceeds PATH_MAX.
    fn preflight(&self) -> Result<Option<Tree<'a>>> {
        self.check_evidence()?;
        let m = &self.manifest;
        let Some(info) = lookup(&self.dir, c"payload")? else {
            return Ok(None);
        };
        let payload = self.child(&self.dir, c"payload", m.dirs[1], info)?;
        let names = m.kind.chain();
        let pins = m.pins();
        let mut slots: Vec<&CStr> = pins.iter().map(|p| p.as_c_str()).collect();
        if m.kind == Kind::Ancestor {
            slots.push(c"unrelated");
        }
        slots.push(names.first().copied().unwrap_or(m.kind.terminal()));
        entries(&payload, &slots)?;
        let side = if m.kind == Kind::Ancestor {
            if let Some(s) = lookup(&payload, c"unrelated")? {
                let side = self.child(&payload, c"unrelated", m.dirs[2], s)?;
                entries(&side, &[])?;
                Some(side)
            } else {
                None
            }
        } else {
            None
        };
        let mut leaf = payload.try_clone()?;
        let mut depth = 0;
        let mut restricted = None;
        for (&name, &slot) in names.iter().zip(m.chain()) {
            if depth != 0 {
                entries(&leaf, &[name])?;
            }
            let Some(s) = lookup(&leaf, name)? else { break };
            let dir = self.child(&leaf, name, slot, s)?;
            if s.perms() & 0o400 == 0 {
                restricted = Some(Restoration {
                    ops: self.ops,
                    parent: leaf.try_clone()?,
                    dir: dir.try_clone()?,
                    name,
                    slot,
                    mode: s.perms(),
                    active: false,
                });
            }
            leaf = dir;
            depth += 1;
        }
        let terminal = if depth == names.len() {
            if m.kind == Kind::Deep {
                entries(&leaf, &[m.kind.terminal()])?;
            }
            self.terminal(&leaf)?
        } else {
            false
        };
        let pins = self.check_pins(&payload, terminal)?;
        Ok(Some(Tree {
            payload,
            side,
            leaf,
            depth,
            restricted,
            terminal,
            pins,
        }))
    }

    fn complete(&self) -> Result<Tree<'a>> {
        let tree = self.preflight()?.context("missing payload")?;
        let kind = self.manifest.kind;
        ensure!(tree.depth == kind.chain().len());
        ensure!(tree.side.is_some() == (kind == Kind::Ancestor));
        ensure!(tree.terminal == (kind != Kind::Denied) && tree.pins == kind.pinned());
        Ok(tree)
    }

    fn check_payload(&self, payload: &File) -> Result<()> {
        self.check_record()?;
        self.manifest.dirs[1].verify(self.ops, &self.dir, c"payload", payload)
    }

    fn check_level(&self, tree: &Tree<'_>, dir: &File, depth: usize) -> Result<()> {
        if depth == 0 {
            return self.check_payload(dir);
        }
        let up = if depth == 1 {
            tree.payload.try_clone()?
        } else {
            open(dir, c"..", DIR)?
        };
        let m = &self.manifest;
        let parent = if depth == 1 {
            m.dirs[1]
        } else {
            m.chain()[depth - 2]
        };
        ensure!(stat(&up, None)?.directory()? == parent.id);
        m.chain()[depth - 1].verify(self.ops, &up, m.kind.chain()[depth - 1], dir)
    }

    fn remove_tree(&self, mut tree: Tree<'a>) -> Result<()> {
        let mut rollback = tree.restricted.take();
        if let Some(guard) = &mut rollback {
            let depth = self
                .manifest
                .kind
                .chain()
                .iter()
                .position(|n| *n == guard.name)
                .context("unknown restriction")?;
            self.check_level(&tree, &guard.parent, depth)?;
            guard.restore()?;
            tree = self.preflight()?.context("lost payload")?;
            ensure!(tree.restricted.is_none());
        }
        let ops = self.ops;
        let m = &self.manifest;
        let names = m.kind.chain();
        if tree.terminal {
            self.check_level(&tree, &tree.leaf, tree.depth)?;
            ensure!(self.terminal(&tree.leaf)?);
            self.check_pins(&tree.payload, true)?;
            ops.remove(&tree.leaf, m.kind.terminal(), false)?;
        }
        if tree.pins {
            self.check_payload(&tree.payload)?;
            ensure!(self.check_pins(&tree.payload, false)?);
            let id = m.terminal.context("missing pinned identity")?.0;
            for (i, name) in m.pins().iter().enumerate() {
                self.check_payload(&tree.payload)?;
                ensure!(stat(&tree.payload, Some(name))?.pin(2 - i as u64)? == id);
                ops.remove(&tree.payload, name, false)?;
            }
        }
        while tree.depth > 0 {
            let i = tree.depth - 1;
            // Empty denied has no search permission. Reach its parent
            // directly from payload instead of trying to resolve "..".
            let parent = if i == 0 {
                tree.payload.try_clone()?
            } else {
                open(&tree.leaf, c"..", DIR)?
            };
            self.check_level(&tree, &parent, i)?;
            m.chain()[i].verify(ops, &parent, names[i], &tree.leaf)?;
            ops.remove(&parent, names[i], true)?;
            if let Some(guard) = &mut rollback
                && guard.name == names[i]
            {
                guard.active = false;
            }
            tree.leaf = parent;
            tree.depth = i;
        }
        if let Some(side) = &tree.side {
            self.check_payload(&tree.payload)?;
            m.dirs[2].verify(ops, &tree.payload, c"unrelated", side)?;
            ops.remove(&tree.payload, c"unrelated", true)?;
        }
        self.check_payload(&tree.payload)?;
        ops.remove(&self.dir, c"payload", true)
    }

    fn remove(&self) -> Result<()> {
        let tree = self.preflight()?;
        (self.ops.watch)(Point::Verified(self.ops.id))?;
        if let Some(tree) = tree {
            self.remove_tree(tree)?;
        }
        self.check_evidence()?;
        entries(&self.dir, &[c"marker", c"lease"])?;
        self.ops.remove(&self.dir, c"marker", false)?;
        self.check_record()?;
        ensure!(
            binding(&self.dir, c"lease", self.lease)?.regular(self.manifest.encode().len(), 1)?
                == self.manifest.lease
        );
        self.ops.remove(&self.dir, c"lease", false)?;
        self.check_record()?;
        self.ops.remove(self.registry, &self.name, true)
    }
}

impl Info {
    fn pin(self, links: u64) -> Result<Id> {
        ensure!(matches!(self.perms(), 0 | 0o600));
        Self {
            mode: self.mode | 0o600,
            ..self
        }
        .regular(0, links)
    }
}

struct Tree<'a> {
    payload: File,
    side: Option<File>,
    leaf: File,
    depth: usize,
    restricted: Option<Restoration<'a>>,
    terminal: bool,
    pins: bool,
}

struct Restoration<'a> {
    ops: Ops<'a>,
    parent: File,
    dir: File,
    name: &'static CStr,
    slot: Directory,
    mode: u32,
    active: bool,
}
impl Restoration<'_> {
    fn restore(&mut self) -> Result<()> {
        self.slot
            .verify(self.ops, &self.parent, self.name, &self.dir)?;
        self.set("restore", self.mode, 0o700)?;
        let readable = open(&self.parent, self.name, DIR)?;
        self.slot
            .verify(self.ops, &self.parent, self.name, &readable)
    }

    fn rollback(&mut self) -> Result<()> {
        self.set("rollback", 0o700, self.mode)?;
        self.slot
            .verify(self.ops, &self.parent, self.name, &self.dir)
    }

    fn set(&mut self, op: &'static str, from: u32, to: u32) -> Result<()> {
        // The original search handle pins the proven directory through rollback.
        // Recheck its name and mode even if readable open or attribute proof failed.
        let info = binding(&self.parent, self.name, &self.dir)?;
        ensure!(info.directory()? == self.slot.id && info.perms() == from);
        self.ops.change(op, self.name)?;
        ok(unsafe {
            libc::fchmodat(
                self.parent.as_raw_fd(),
                self.name.as_ptr(),
                to as _,
                NOFOLLOW,
            )
        })?;
        self.active = to == 0o700;
        ensure!(binding(&self.parent, self.name, &self.dir)?.perms() == to);
        Ok(())
    }
}
impl Drop for Restoration<'_> {
    fn drop(&mut self) {
        if self.active
            && let Err(error) = self.rollback()
        {
            eprintln!("fixture rollback failed: {error:#}");
        }
    }
}

// Setup owns only successful exclusive creations. This short-lived journal
// is used before publication, never to infer ownership of an older record.
struct Setup<'a> {
    ops: Ops<'a>,
    registry: &'a File,
    gate: &'a File,
    created: Vec<(Vec<CString>, bool)>,
}
impl Drop for Setup<'_> {
    fn drop(&mut self) {
        for (path, dir) in self.created.iter().rev() {
            let Some((name, parents)) = path.split_last() else {
                continue;
            };
            let result = self
                .registry
                .try_clone()
                .and_then(|root| {
                    parents
                        .iter()
                        .try_fold(root, |fd, component| open(&fd, component, DIR))
                })
                .and_then(|parent| unlink(&parent, name, *dir));
            if let Err(error) = result {
                eprintln!("setup rollback: {error}");
            }
        }
    }
}

impl Setup<'_> {
    fn directory(
        &mut self,
        parent: &File,
        path: &[CString],
        name: &CStr,
    ) -> Result<(File, Directory)> {
        self.ops.change("mkdir", name)?;
        if path.is_empty() {
            (self.ops.watch)(Point::Gate(Phase::Reserve, self.gate))?;
        }
        mkdir(parent, name)?;
        self.note(path, name, true);
        if path.is_empty() {
            (self.ops.watch)(Point::Gate(Phase::Reserved, self.gate))?;
        }
        let file = open(parent, name, DIR)?;
        let slot = Directory {
            id: private(parent, name, &file)?,
            token: Uuid::new_v4(),
        };
        self.ops.change("stamp", name)?;
        stamp(&file, slot.token).context("private directory attribute support required")?;
        slot.verify(self.ops, parent, name, &file)?;
        Ok((file, slot))
    }

    fn note(&mut self, path: &[CString], name: &CStr, dir: bool) {
        let mut p = path.to_vec();
        p.push(name.to_owned());
        self.created.push((p, dir));
    }

    fn file(&mut self, parent: &File, path: &[CString], name: &CStr) -> Result<(File, Id)> {
        self.ops.change("create", name)?;
        let file = open(parent, name, CREATE)?;
        self.note(path, name, false);
        let id = binding(parent, name, &file)?.regular(0, 1)?;
        Ok((file, id))
    }

    fn publish(mut self, kind: Kind) -> Result<File> {
        let ops = self.ops;
        let name = cstr(ops.id.to_string());
        let (dir, record) = self.directory(self.registry, &[], &name)?;
        let base = [name];
        let (lease, lease_id) = self.file(&dir, &base, c"lease")?;
        lease.try_lock()?;
        let (payload, root) = self.directory(&dir, &base, c"payload")?;
        let root_path = [base[0].clone(), c"payload".to_owned()];
        let mut dirs = vec![record, root];
        if kind == Kind::Ancestor {
            dirs.push(self.directory(&payload, &root_path, c"unrelated")?.1);
        }
        let mut path = root_path.to_vec();
        let mut leaf = payload.try_clone()?;
        for &component in kind.chain() {
            let (child, slot) = self.directory(&leaf, &path, component)?;
            dirs.push(slot);
            path.push(component.to_owned());
            leaf = child;
        }
        let terminal = if kind == Kind::Denied {
            None
        } else {
            let (file, id) = self.file(&leaf, &path, kind.terminal())?;
            let token = Uuid::new_v4();
            if !kind.pinned() {
                ops.write(&file, kind.terminal(), token.as_bytes())?;
            }
            Some((id, token))
        };
        let (marker, marker_id) = self.file(&dir, &base, c"marker")?;
        let manifest = Manifest {
            kind,
            record: ops.id,
            registry: stat(self.registry, None)?.directory()?,
            marker: marker_id,
            lease: lease_id,
            dirs,
            terminal,
        };
        for pin in manifest.pins() {
            ops.change("link", &pin)?;
            ok(unsafe {
                libc::linkat(
                    leaf.as_raw_fd(),
                    kind.terminal().as_ptr(),
                    payload.as_raw_fd(),
                    pin.as_ptr(),
                    0,
                )
            })?;
            self.note(&root_path, &pin, false);
        }
        let bytes = manifest.encode();
        ensure!(bytes.len() <= LIMIT);
        for (file, name) in [(&lease, c"lease"), (&marker, c"marker")] {
            (ops.watch)(Point::Gate(Phase::Write, self.gate))?;
            ops.write(file, name, &bytes)?;
        }
        let verified = Record::verify(ops, self.registry, &lease)?;
        ensure!(verified.manifest == manifest);
        verified.complete()?;
        (ops.watch)(Point::Gate(Phase::Published, self.gate))?;
        self.created.clear();
        Ok(lease)
    }
}

struct Registry {
    target: File,
    name: CString,
    path: PathBuf,
    parent: File,
    records: File,
}

fn private_dir(parent: &File, name: &CStr) -> Result<File> {
    if let Err(e) = mkdir(parent, name)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e.into());
    }
    let dir = open(parent, name, DIR)?;
    private(parent, name, &dir)?;
    Ok(dir)
}

impl Registry {
    fn open(name: &str) -> Result<Rc<Self>> {
        let worktree = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .context("workspace")?;
        use std::os::unix::fs::OpenOptionsExt;
        let base = File::options()
            .read(true)
            .custom_flags(DIR)
            .open(worktree)?;
        let target = open(&base, c"target", DIR)?;
        let info = binding(&base, c"target", &target)?;
        info.directory()?;
        ensure!(info.perms() & 0o022 == 0, "unsafe worktree target");
        let path = worktree.join("target").join(name);
        let name = cstr(name);
        let parent = private_dir(&target, &name)?;
        let records = private_dir(&parent, c"records")?;
        Ok(Rc::new(Self {
            target,
            name,
            path,
            parent,
            records,
        }))
    }

    fn gate(&self, wait: Duration) -> Result<File> {
        self.lock(c"gate", wait)
    }

    fn lock(&self, name: &CStr, wait: Duration) -> Result<File> {
        private(&self.target, &self.name, &self.parent)?;
        let file = match open(&self.parent, name, CREATE) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                open(&self.parent, name, SAFE | libc::O_RDWR)?
            },
            result => result?,
        };
        let id = binding(&self.parent, name, &file)?.regular(0, 1)?;
        let start = Instant::now();
        for attempt in 0..=100 {
            match file.try_lock() {
                Ok(()) => {
                    ensure!(binding(&self.parent, name, &file)?.regular(0, 1)? == id);
                    private(&self.target, &self.name, &self.parent)?;
                    private(&self.parent, c"records", &self.records)?;
                    return Ok(file);
                },
                Err(TryLockError::WouldBlock) => {
                    let remaining = wait.saturating_sub(start.elapsed());
                    if attempt == 100 || remaining.is_zero() {
                        break;
                    }
                    std::thread::sleep(remaining.min(Duration::from_millis(100)));
                    if start.elapsed() >= wait {
                        break;
                    }
                },
                Err(e) => return Err(e.into()),
            }
        }
        bail!("admission lock busy")
    }

    fn recover(&self, name: &CStr, watch: &Watch<'_>) -> Result<()> {
        let id = Uuid::parse_str(name.to_str()?)?;
        ensure!(v4(id) && id.to_string().as_bytes() == name.to_bytes());
        let ops = Ops { id, watch };
        let dir = open(&self.records, name, DIR)?;
        private(&self.records, name, &dir)?;
        envelope(&dir)?;
        let lease = ops.data(&dir, c"lease")?;
        let info = binding(&dir, c"lease", &lease)?;
        let size = usize::try_from(info.size)?;
        ensure!(size > 0 && size <= LIMIT);
        info.regular(size, 1)?;
        lease.try_lock()?;
        (watch)(Point::Locked(id, &lease))?;
        Record::verify(ops, &self.records, &lease)?.remove()
    }

    fn construct(self: &Rc<Self>, kind: Kind, watch: &Watch<'_>, wait: Duration) -> Result<Owner> {
        let gate = self.gate(wait)?;
        let names = listing(&self.records, MAX, |count| {
            watch(Point::Gate(count.map_or(Phase::Start, Phase::Count), &gate))
        })?;
        for name in names {
            // A refusal, live owner or incomplete teardown still consumes
            // capacity. Only the fresh census below can release a slot.
            let _ = self.recover(&name, watch);
        }
        let retained = listing(&self.records, MAX, |count| {
            watch(Point::Gate(
                count.map_or(Phase::Recount, Phase::Retained),
                &gate,
            ))
        })?;
        ensure!(retained.len() < MAX, "registry full");
        let id = Uuid::new_v4();
        let setup = Setup {
            ops: Ops { id, watch },
            registry: &self.records,
            gate: &gate,
            created: vec![],
        };
        let lease = setup.publish(kind)?;
        let path = self
            .path
            .join("records")
            .join(id.to_string())
            .join("payload");
        Ok(Owner {
            registry: self.clone(),
            path,
            id,
            lease: Some(lease),
        })
    }

    fn new_owner(self: &Rc<Self>, kind: Kind) -> Owner {
        self.construct(kind, &quiet, WAIT).unwrap()
    }
}

const WAIT: Duration = Duration::from_secs(10);

pub(super) struct Owner {
    registry: Rc<Registry>,
    path: PathBuf,
    id: Uuid,
    lease: Option<File>,
}

pub(super) fn permission_scratch(kind: Kind) -> Owner {
    Registry::open("manifest-path-permissions")
        .unwrap()
        .new_owner(kind)
}

impl Owner {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }
    fn record(&self) -> Result<Record<'_>> {
        Record::verify(
            Ops {
                id: self.id,
                watch: &quiet,
            },
            &self.registry.records,
            self.lease.as_ref().context("released")?,
        )
    }
    pub(super) fn leaf(&self) -> File {
        self.record().unwrap().complete().unwrap().leaf
    }
    pub(super) fn restrict(&self, file: File, mode: u32) -> RestrictedMode {
        let guard = RestrictedMode::new(file, mode);
        // Qualify the exact native observation at the restricted mode, using
        // fresh descriptors. A failure unwinds through the original handle.
        self.record()
            .unwrap()
            .preflight()
            .expect("restricted fixture proof unavailable");
        guard
    }
    fn finish(&mut self) -> Result<()> {
        if let Some(lease) = self.lease.take() {
            let _gate = self.registry.gate(WAIT)?;
            Record::verify(
                Ops {
                    id: self.id,
                    watch: &quiet,
                },
                &self.registry.records,
                &lease,
            )?
            .remove()?;
        }
        Ok(())
    }
    pub(super) fn close(mut self) -> Result<()> {
        self.finish()
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        if let Err(error) = self.finish() {
            if std::thread::panicking() {
                eprintln!("could not remove permission fixture: {error:#}");
            } else {
                panic!("could not remove permission fixture: {error:#}");
            }
        }
    }
}

// A control deliberately releases leases between assertions. Serialize whole
// runs of that case separately from the gate so another run cannot reclaim
// those samples. Only the anchors persist after a successful run.
struct Controls {
    case: &'static str,
    run: File,
}

impl Controls {
    fn name(case: &str, slot: usize) -> String {
        format!("permission-control-{case}-{slot}")
    }

    fn open(case: &'static str) -> Result<Self> {
        let first = Registry::open(&Self::name(case, 0))?;
        Ok(Self {
            case,
            run: first.lock(c"run", WAIT)?,
        })
    }

    fn registry(&self, watch: &Watch<'_>) -> Result<Option<Rc<Registry>>> {
        // Malformed controls, fillers and incomplete publications must survive
        // a restart. Use only an empty slot for new controls, but revisit every
        // existing slot even when an earlier one has become available again.
        let mut ready: Option<Rc<Registry>> = None;
        for slot in 0..CONTROL_SLOTS {
            let name = Self::name(self.case, slot);
            if let Some(clean) = &ready
                && lookup(&clean.target, &cstr(&name))?.is_none()
            {
                continue;
            }
            let reg = Registry::open(&name)?;
            if slot == 0 {
                let run = stat(&self.run, None)?.regular(0, 1)?;
                drop(lock_probe(&reg.path.join("run"), run, true));
            }
            // Only the ordinary constructor can reclaim a previous run. A
            // full or overflowing slot cannot admit the probe or the test.
            let Ok(probe) = reg.construct(Kind::Denied, watch, WAIT) else {
                continue;
            };
            probe.close()?;
            let _gate = reg.gate(WAIT)?;
            if ready.is_none()
                && entries(&reg.records, &[]).is_ok()
                && entries(&reg.parent, &[c"records", c"gate", c"run"]).is_ok()
            {
                ready = Some(reg);
            }
        }
        Ok(ready)
    }
}

fn sandbox(census: Census, case: &'static str, body: impl FnOnce(&Rc<Registry>)) {
    let baseline = census.inventory();
    let controls = Controls::open(case).unwrap();
    let reg = controls
        .registry(&quiet)
        .unwrap()
        .expect("no clean permission control registry");
    body(&reg);
    assert_eq!(Rc::strong_count(&reg), 1);
    entries(&reg.records, &[]).unwrap();
    entries(&reg.parent, &[c"records", c"gate", c"run"]).unwrap();
    restart(&controls, reg);
    drop(controls);
    census.restored(&baseline, &[]);
}

fn lock_probe(path: &Path, expected: Id, busy: bool) -> File {
    use std::os::unix::fs::OpenOptionsExt;
    let file = File::options()
        .read(true)
        .custom_flags(SAFE)
        .open(path)
        .unwrap();
    let info = stat(&file, None).unwrap();
    assert_eq!(info.regular(info.size as usize, 1).unwrap(), expected);
    match file.try_lock() {
        Ok(()) => assert!(!busy, "expected lock contention"),
        Err(TryLockError::WouldBlock) => assert!(busy, "expected released lock"),
        Err(error) => panic!("independent probe failed: {error}"),
    }
    file
}

type Picture = BTreeMap<PathBuf, (Info, Vec<u8>)>;

fn picture(reg: &Registry, root: &str) -> Picture {
    use std::io::Read;
    let mut out = Picture::new();
    let mut stack = vec![(reg.records.try_clone().unwrap(), cstr(root), PathBuf::new())];
    while let Some((parent, name, path)) = stack.pop() {
        assert!(out.len() < DEPTH + 20);
        let info = stat(&parent, Some(&name)).unwrap();
        let mut data = vec![];
        if info.directory().is_ok() {
            let readable = info.perms() & 0o400 != 0;
            let dir = open(&parent, &name, if readable { DIR } else { SEARCH | SAFE }).unwrap();
            let mut buf = [0; 4096];
            let n = attributes(&parent, &name, &dir, &mut buf).unwrap();
            data.extend(&buf[..n]);
            let children = if readable {
                listing(&dir, 8, |_| Ok(())).unwrap()
            } else {
                // Observe known names under the restriction without relaxing it.
                [c"plugin.py", c"nested", c"extra"]
                    .into_iter()
                    .filter(|n| lookup(&dir, n).unwrap().is_some())
                    .map(CStr::to_owned)
                    .collect()
            };
            for child in children {
                let next = path.join(child.to_str().unwrap());
                stack.push((dir.try_clone().unwrap(), child, next));
            }
        } else if info.perms() & 0o400 != 0 {
            assert_eq!(info.mode as libc::mode_t & libc::S_IFMT, libc::S_IFREG);
            open(&parent, &name, SAFE)
                .unwrap()
                .take((LIMIT + 1) as u64)
                .read_to_end(&mut data)
                .unwrap();
            assert_eq!(data.len(), info.size as usize);
        }
        assert!(out.insert(path, (info, data)).is_none());
    }
    out
}

struct Sample {
    id: Uuid,
    root: PathBuf,
    manifest: Manifest,
    initial: Picture,
}
impl Sample {
    fn published(owner: &Owner) -> Self {
        let root = owner.path.parent().unwrap().to_owned();
        let initial = picture(&owner.registry, &owner.id.to_string());
        let (marker, bytes) = &initial[Path::new("marker")];
        let (lease, copy) = &initial[Path::new("lease")];
        assert_eq!(bytes, copy);
        let manifest = Manifest::decode(bytes).unwrap();
        assert_eq!(manifest.record, owner.id);
        assert_eq!(manifest.marker, marker.id);
        assert_eq!(manifest.lease, lease.id);
        let mut paths = vec![PathBuf::new(), PathBuf::from("payload")];
        if manifest.kind == Kind::Ancestor {
            paths.push("payload/unrelated".into());
        }
        let mut leaf = PathBuf::from("payload");
        for name in manifest.kind.chain() {
            leaf.push(name.to_str().unwrap());
            paths.push(leaf.clone());
        }
        assert_eq!(manifest.dirs.len(), paths.len());
        for (slot, path) in manifest.dirs.iter().zip(&paths) {
            let (info, raw) = &initial[path];
            assert_eq!((info.id, info.perms()), (slot.id, 0o700));
            assert!(raw
                .split(|b| *b == 0)
                .any(|n| n == attribute(slot.token).as_bytes()));
        }
        if let Some((id, token)) = manifest.terminal {
            let (info, bytes) = &initial[&leaf.join(manifest.kind.terminal().to_str().unwrap())];
            assert_eq!(info.id, id);
            if manifest.kind.pinned() {
                assert_eq!(info.links, 3);
                for pin in manifest.pins() {
                    assert_eq!(
                        initial[&Path::new("payload").join(pin.to_str().unwrap())].0,
                        *info
                    );
                }
            } else {
                assert_eq!(bytes, token.as_bytes());
            }
        }
        assert_eq!(
            initial.len(),
            paths.len() + 2 + usize::from(manifest.terminal.is_some()) + manifest.pins().len()
        );
        let this = Self {
            id: owner.id,
            root,
            manifest,
            initial,
        };
        drop(this.probe(true));
        this
    }

    fn probe(&self, busy: bool) -> File {
        lock_probe(&self.root.join("lease"), self.manifest.lease, busy)
    }

    fn picture(&self, reg: &Registry) -> Picture {
        picture(reg, &self.id.to_string())
    }

    fn state(&self, reg: &Registry) -> Picture {
        let now = self.picture(reg);
        for (path, (info, bytes)) in &now {
            let (old, data) = &self.initial[path];
            assert_eq!(info.id, old.id);
            assert_eq!(bytes, data);
        }
        now
    }

    fn absent(&self) {
        assert_eq!(
            self.root.symlink_metadata().unwrap_err().raw_os_error(),
            Some(libc::ENOENT)
        );
    }

    // Remove only this control's explicit slots, including test substitutions.
    fn discard(self, reg: &Registry) {
        let _gate = reg.gate(WAIT).unwrap();
        let p = self.root.join("payload");
        let remove = |path: &Path| match path.symlink_metadata() {
            Ok(m) if m.is_dir() => fs::remove_dir(path).unwrap(),
            Ok(_) => fs::remove_file(path).unwrap(),
            Err(e) => assert_eq!(e.raw_os_error(), Some(libc::ENOENT)),
        };
        for name in ["search-only", "repo/team", "denied"] {
            let path = p.join(name);
            if path.is_dir() {
                fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        for pin in self.manifest.pins() {
            remove(&p.join(pin.to_str().unwrap()));
        }
        for name in [
            "search-only/plugin.py",
            "search-only/extra",
            "search-only",
            "denied",
            "repo/team/nested/plugin.py",
            "repo/team/nested",
            "repo/team",
            "repo",
            "unrelated",
            "restore-on-error",
            "extra",
        ] {
            remove(&p.join(name));
        }
        for name in ["payload", "extra", "lease", "marker"] {
            remove(&self.root.join(name));
        }
        remove(&self.root);
    }
}

fn interrupt(mut owner: Owner) {
    drop(owner.lease.take());
}

fn leave_restricted(owner: &Owner, kind: Kind, mode: u32) {
    let target = match kind {
        Kind::Denied => owner.path.join("denied"),
        Kind::Search => owner.path.join("search-only"),
        Kind::Ancestor => owner.path.join("repo/team"),
        Kind::Early => owner.path.join("restore-on-error"),
        Kind::Deep => owner.path.clone(),
    };
    let file = if kind == Kind::Deep {
        open(&owner.leaf(), c"plugin.py", SAFE).unwrap()
    } else {
        File::open(&target).unwrap()
    };
    let mut guard = owner.restrict(file, mode);
    let strict = std::env::var("YINZ_REQUIRE_MANIFEST_PATH_FIXTURES").as_deref() == Ok("1");
    if strict {
        assert_ne!(unsafe { libc::geteuid() }, 0);
    }
    if strict || unsafe { libc::geteuid() } != 0 {
        let error = match kind {
            Kind::Denied => fs::metadata(target.join("missing")).unwrap_err(),
            Kind::Deep => open(&owner.leaf(), c"plugin.py", SAFE).unwrap_err(),
            _ => File::open(&target).unwrap_err(),
        };
        assert_eq!(error.raw_os_error(), Some(libc::EACCES));
    }
    guard.saved = None;
}

fn usable(fresh: Owner) {
    let sample = Sample::published(&fresh);
    fresh.close().unwrap();
    sample.absent();
}

fn recover_sample(reg: &Rc<Registry>, sample: &Sample, admission: &Watch<'_>) -> Owner {
    drop(sample.probe(false));
    let before = sample.state(reg);
    let locked = Cell::new(false);
    let verified = Cell::new(false);
    let child_proof = Cell::new(false);
    let mutations = RefCell::new(vec![]);
    let probe = RefCell::new(None);
    let observe = |point: Point<'_>| {
        match point {
            Point::Locked(id, file) if id == sample.id => {
                assert!(!locked.replace(true));
                assert_eq!(stat(file, None)?.id, sample.manifest.lease);
                assert_eq!(sample.picture(reg), before);
                *probe.borrow_mut() = Some(sample.probe(true));
            },
            Point::Bytes(id, bytes) if id == sample.id => {
                assert!(locked.get());
                assert_eq!(bytes, sample.manifest.terminal.unwrap().1.as_bytes());
                child_proof.set(true);
                admission(Point::Bytes(id, bytes))?;
            },
            Point::Verified(id) if id == sample.id => {
                assert!(locked.get() && !verified.replace(true));
                if !sample.manifest.kind.pinned() {
                    assert_eq!(
                        child_proof.get(),
                        before.keys().any(|p| p.ends_with("plugin.py"))
                    );
                }
                assert_eq!(sample.picture(reg), before);
            },
            Point::Change(id, op, name) if id == sample.id => {
                assert!(verified.get());
                assert!(matches!(
                    probe.borrow().as_ref().unwrap().try_lock(),
                    Err(TryLockError::WouldBlock)
                ));
                mutations.borrow_mut().push((op, name.to_owned()));
            },
            _ => admission(point)?,
        }
        Ok(())
    };
    let fresh = reg.construct(Kind::Denied, &observe, WAIT).unwrap();
    sample.absent();
    probe.borrow().as_ref().unwrap().try_lock().unwrap();
    let events = mutations.into_inner();
    let n = events.len();
    assert_eq!(events[n - 3], ("unlink", c"marker".to_owned()));
    assert_eq!(events[n - 2], ("unlink", c"lease".to_owned()));
    assert_eq!(events[n - 1].0, "rmdir");
    if before
        .values()
        .any(|(i, _)| matches!(i.perms(), 0o100 | 0o300))
    {
        assert_eq!(events[0].0, "restore");
    }
    fresh
}

fn positive(reg: &Rc<Registry>, kind: Kind, mode: u32, partial: &str) {
    let owner = reg.new_owner(kind);
    let sample = Sample::published(&owner);
    let p = owner.path();
    match partial {
        "child" => fs::remove_file(p.join("search-only/plugin.py")).unwrap(),
        "branch" | "payload" => {
            fs::remove_dir(p.join("denied")).unwrap();
            if partial == "payload" {
                fs::remove_dir(p).unwrap();
            }
        },
        "search" => {
            fs::remove_file(p.join("search-only/plugin.py")).unwrap();
            fs::remove_dir(p.join("search-only")).unwrap();
        },
        "empty" => fs::remove_file(p.join("repo/team/nested/plugin.py")).unwrap(),
        "suffix" => {
            let leaf = owner.leaf();
            let up = open(&leaf, c"..", DIR).unwrap();
            unlink(&leaf, c"plugin.py", false).unwrap();
            unlink(&up, COMPONENT, true).unwrap();
        },
        "pair" | "gone" => {
            fs::remove_file(p.join("restore-on-error")).unwrap();
            if partial == "gone" {
                for pin in sample.manifest.pins() {
                    fs::remove_file(p.join(pin.to_str().unwrap())).unwrap();
                }
            }
        },
        "" => (),
        _ => unreachable!(),
    }
    if matches!(partial, "" | "child" | "empty") {
        leave_restricted(&owner, kind, mode);
        if kind == Kind::Search {
            let file = fs::symlink_metadata(p.join("search-only/plugin.py"));
            if partial.is_empty() {
                let info = file.unwrap();
                assert_eq!(
                    Id(info.dev(), info.ino()),
                    sample.manifest.terminal.unwrap().0
                );
            } else {
                assert_eq!(file.unwrap_err().raw_os_error(), Some(libc::ENOENT));
            }
        }
    }
    let before = sample.state(reg);
    if matches!(partial, "" | "child" | "empty") {
        let restricted = match kind {
            Kind::Early | Kind::Deep => sample.manifest.terminal.unwrap().0,
            Kind::Ancestor => sample.manifest.chain()[1].id,
            _ => sample.manifest.chain()[0].id,
        };
        assert!(before
            .values()
            .any(|(s, _)| s.id == restricted && s.perms() == mode));
    }
    usable(reg.new_owner(Kind::Early));
    assert_eq!(sample.picture(reg), before);
    drop(sample.probe(true));
    interrupt(owner);
    assert_eq!(sample.picture(reg), before);
    usable(recover_sample(reg, &sample, &quiet));
}

fn census_names(reg: &Registry) -> Vec<String> {
    let mut names = fs::read_dir(reg.path.join("records"))
        .unwrap()
        .take(MAX + 2)
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    names.sort();
    names
}

fn restart(controls: &Controls, reg: Rc<Registry>) {
    // Keep only the independent run lock. Reopen via the same bounded startup
    // path with no registry, owner or payload handle carried across the break.
    let owner = reg.new_owner(Kind::Search);
    let sample = Sample::published(&owner);
    let other = reg.new_owner(Kind::Denied);
    let malformed = Sample::published(&other);
    interrupt(other);
    fs::write(malformed.root.join("marker"), b"incomplete").unwrap();
    let keep = malformed.picture(&reg);
    leave_restricted(&owner, Kind::Search, 0o100);
    interrupt(owner);
    let name = reg.name.clone();
    drop(reg);
    drop(sample.probe(false));
    let locked = Cell::new(false);
    let next = controls
        .registry(&|point| {
            if let Point::Locked(id, lease) = point
                && id == sample.id
            {
                assert!(!locked.replace(true));
                assert_eq!(stat(lease, None)?.id, sample.manifest.lease);
                drop(sample.probe(true));
                let dir = sample.root.join("payload/search-only");
                assert_eq!(dir.symlink_metadata()?.mode() & 0o7777, 0o100);
                let child = dir.join("plugin.py").symlink_metadata()?;
                assert_eq!(
                    Id(child.dev(), child.ino()),
                    sample.manifest.terminal.unwrap().0
                );
            }
            Ok(())
        })
        .unwrap();
    assert!(locked.get());
    sample.absent();
    assert!(next.is_none_or(|fresh| fresh.name != name));
    let reg = Registry::open(name.to_str().unwrap()).unwrap();
    assert_eq!(malformed.picture(&reg), keep);
    malformed.discard(&reg);
    entries(&reg.records, &[]).unwrap();
}

fn capacity(reg: &Rc<Registry>, refusal: bool) {
    use Phase::*;
    let live = reg.new_owner(Kind::Search);
    let live_name = live.id.to_string();
    let live_sample = Sample::published(&live);
    leave_restricted(&live, Kind::Search, 0o100);
    let root = reg.path.join("records");
    let incomplete = root.join(Uuid::new_v4().to_string());
    let filler = |i| root.join(format!("ordinary-{i}"));
    {
        let _gate = reg.gate(WAIT).unwrap();
        fs::create_dir(&incomplete).unwrap();
        fs::write(incomplete.join("marker"), b"incomplete").unwrap();
        for i in 0..61 {
            fs::write(filler(i), format!("keep {i}")).unwrap();
        }
    }
    let siblings = || {
        census_names(reg)
            .into_iter()
            .filter(|n| n.starts_with("ordinary-") || root.join(n) == incomplete || *n == live_name)
            .map(|n| (n.clone(), picture(reg, &n)))
            .collect::<BTreeMap<_, _>>()
    };
    let mut saved = siblings();
    assert_eq!(saved.len(), 63);
    let gate = reg.path.join("gate");
    let m = gate.symlink_metadata().unwrap();
    let gate_id = Id(m.dev(), m.ino());
    let phases = RefCell::new(vec![]);
    let fd = Cell::new(None);
    let check = |point: Point<'_>| -> Result<()> {
        if let Point::Gate(phase, file) = point {
            match phase {
                Count(n) | Retained(n) => assert_eq!(census_names(reg).len(), n),
                Reserve => assert_eq!(census_names(reg).len(), 63),
                Reserved | Write | Published => assert_eq!(census_names(reg).len(), 64),
                _ => (),
            }
            assert_eq!(stat(file, None)?.id, gate_id);
            if let Some(old) = fd.replace(Some(file.as_raw_fd())) {
                assert_eq!(old, file.as_raw_fd());
            }
            drop(lock_probe(&gate, gate_id, true));
            phases.borrow_mut().push(phase);
            if refusal && phase == Retained(63) {
                let second = reg.construct(
                    Kind::Denied,
                    &|_| panic!("contender passed gate"),
                    Duration::ZERO,
                );
                assert_eq!(second.err().unwrap().to_string(), "admission lock busy");
                assert_eq!(siblings(), saved);
                assert_eq!(census_names(reg).len(), 63);
            }
        }
        Ok(())
    };
    let done = |expected: &[Phase], n| {
        assert_eq!(phases.take(), expected);
        fd.set(None);
        drop(lock_probe(&gate, gate_id, false));
        drop(live_sample.probe(true));
        assert_eq!(census_names(reg).len(), n);
        assert_eq!(siblings(), saved);
    };
    drop(lock_probe(&gate, gate_id, false));
    let last = reg.construct(Kind::Search, &check, WAIT).unwrap();
    let sample = Sample::published(&last);
    leave_restricted(&last, Kind::Search, 0o100);
    done(
        &[
            Start,
            Count(63),
            Recount,
            Retained(63),
            Reserve,
            Reserved,
            Write,
            Write,
            Published,
        ],
        64,
    );
    let before = sample.state(reg);
    assert_eq!(before[Path::new("payload/search-only")].0.perms(), 0o100);
    assert!(before.contains_key(Path::new("payload/search-only/plugin.py")));
    if refusal {
        let full = reg.construct(
            Kind::Denied,
            &|point| {
                assert!(!matches!(point, Point::Change(..)));
                check(point)
            },
            WAIT,
        );
        assert_eq!(full.err().unwrap().to_string(), "registry full");
        done(&[Start, Count(64), Recount, Retained(64)], 64);
        assert_eq!(sample.picture(reg), before);
        interrupt(last);
        let failed = Cell::new(false);
        let full = reg.construct(
            Kind::Denied,
            &|point| {
                if let Point::Change(id, "unlink", _) = point {
                    assert_eq!(id, sample.id);
                    failed.set(true);
                    bail!("retained slot");
                }
                check(point)
            },
            WAIT,
        );
        assert!(failed.get());
        assert_eq!(full.err().unwrap().to_string(), "registry full");
        done(&[Start, Count(64), Recount, Retained(64)], 64);
        assert_eq!(sample.picture(reg), before);
        sample.discard(reg);
    } else {
        interrupt(last);
        assert_eq!(sample.picture(reg), before);
        let fresh = recover_sample(reg, &sample, &check);
        done(
            &[
                Start,
                Count(64),
                Recount,
                Retained(63),
                Reserve,
                Reserved,
                Write,
                Write,
                Published,
            ],
            64,
        );
        usable(fresh);
    }
    assert_eq!(siblings(), saved);
    // Never strand a valid publication beyond the restart scan bound.
    // Exercise deliberate overflow only with unreclaimable controls.
    live.close().unwrap();
    if refusal {
        {
            let _gate = reg.gate(WAIT).unwrap();
            fs::write(filler(61), b"full").unwrap();
            fs::write(filler(62), b"another").unwrap();
        }
        for n in [64, 65] {
            if n == 65 {
                let _gate = reg.gate(WAIT).unwrap();
                fs::write(filler(63), b"overflow").unwrap();
            }
            let names = census_names(reg);
            let full = reg.construct(
                Kind::Denied,
                &|point| {
                    assert!(!matches!(point, Point::Change(..)));
                    check(point)
                },
                WAIT,
            );
            if n == 64 {
                assert_eq!(full.err().unwrap().to_string(), "registry full");
                assert_eq!(phases.take(), [Start, Count(64), Recount, Retained(64)]);
            } else {
                assert_eq!(full.err().unwrap().to_string(), "directory overflow");
                assert_eq!(phases.take(), [Start]);
            }
            fd.set(None);
            assert_eq!(names.len(), n);
            assert_eq!(census_names(reg), names);
            assert_eq!(fs::read(filler(61)).unwrap(), b"full");
        }
        let _gate = reg.gate(WAIT).unwrap();
        assert_eq!(fs::read(filler(63)).unwrap(), b"overflow");
        for i in [61, 62, 63] {
            fs::remove_file(filler(i)).unwrap();
        }
    }
    saved.remove(&live_name).unwrap();
    assert_eq!(siblings(), saved);
    {
        let _gate = reg.gate(WAIT).unwrap();
        for i in 0..61 {
            fs::remove_file(filler(i)).unwrap();
        }
        fs::remove_file(incomplete.join("marker")).unwrap();
        fs::remove_dir(incomplete).unwrap();
    }
}

pub(super) fn recovery(census: Census) {
    sandbox(census, "recovery", |reg| {
        for (kind, mode, partial) in [
            (Kind::Denied, 0o600, ""),
            (Kind::Search, 0o300, ""),
            (Kind::Search, 0o100, ""),
            (Kind::Search, 0o300, "child"),
            (Kind::Search, 0o100, "child"),
            (Kind::Denied, 0, "branch"),
            (Kind::Search, 0, "search"),
            (Kind::Denied, 0, "payload"),
            (Kind::Early, 0, ""),
            (Kind::Early, 0, "pair"),
            (Kind::Early, 0, "gone"),
            (Kind::Deep, 0, ""),
            (Kind::Deep, 0, "suffix"),
            (Kind::Ancestor, 0o100, ""),
            (Kind::Ancestor, 0o100, "empty"),
        ] {
            positive(reg, kind, mode, partial);
        }
        capacity(reg, false);
        let count = Cell::new(0);
        let failure = reg.construct(
            Kind::Deep,
            &|point| {
                if let Point::Change(_, "stamp", name) = point
                    && name == COMPONENT
                {
                    count.set(count.get() + 1);
                    ensure!(count.get() < DEPTH / 2, "partial setup");
                }
                Ok(())
            },
            WAIT,
        );
        assert_eq!(failure.err().unwrap().to_string(), "partial setup");
        assert!(census_names(reg).is_empty());

        let owner = reg.new_owner(Kind::Search);
        let sample = Sample::published(&owner);
        let target = owner.path.join("search-only");
        let unwind = std::panic::catch_unwind(|| {
            let _guard = owner.restrict(File::open(&target).unwrap(), 0o100);
            std::panic::resume_unwind(Box::new("fixture unwind"));
        });
        assert!(unwind.is_err());
        assert_eq!(sample.picture(reg), sample.initial);
        leave_restricted(&owner, Kind::Search, 0o100);
        interrupt(owner);
        let before = sample.state(reg);
        let unwind = std::panic::catch_unwind(|| {
            let _ = reg.construct(
                Kind::Early,
                &|point| {
                    if let Point::Change(id, "unlink", name) = point
                        && id == sample.id
                        && name == c"plugin.py"
                    {
                        std::panic::resume_unwind(Box::new("cleanup unwind"));
                    }
                    Ok(())
                },
                WAIT,
            );
        });
        assert!(unwind.is_err());
        assert_eq!(sample.picture(reg), before);
        let failed = Cell::new(false);
        let retry = reg
            .construct(
                Kind::Denied,
                &|point| {
                    if let Point::Change(id, "unlink", name) = point
                        && id == sample.id
                        && name == c"plugin.py"
                    {
                        failed.set(true);
                        bail!("simulated unlink failure");
                    }
                    Ok(())
                },
                WAIT,
            )
            .unwrap();
        assert!(failed.get());
        assert_eq!(sample.picture(reg), before);
        usable(retry);
        usable(recover_sample(reg, &sample, &quiet));
    });
}

fn refused(reg: &Rc<Registry>, sample: &Sample, watch: &Watch<'_>, rollback: bool) {
    let before = sample.picture(reg);
    let sibling = "ordinary-sibling";
    {
        let _gate = reg.gate(WAIT).unwrap();
        drop(open(&reg.records, &cstr(sibling), CREATE).unwrap());
        fs::write(reg.path.join("records").join(sibling), b"unrelated").unwrap();
    }
    let keep = picture(reg, sibling);
    let names = census_names(reg);
    let changes = RefCell::new(vec![]);
    let fresh = reg
        .construct(
            Kind::Denied,
            &|point| {
                if let Point::Change(id, op, name) = &point
                    && *id == sample.id
                {
                    if *op == "rollback" {
                        assert_eq!(
                            sample.picture(reg)[Path::new("payload/search-only")]
                                .0
                                .perms(),
                            0o700
                        );
                    }
                    changes.borrow_mut().push((*op, (*name).to_owned()));
                }
                watch(point)
            },
            WAIT,
        )
        .unwrap();
    assert_eq!(sample.picture(reg), before);
    if rollback {
        assert_eq!(
            changes.into_inner(),
            [
                ("restore", c"search-only".to_owned()),
                ("rollback", c"search-only".to_owned())
            ]
        );
    } else {
        assert!(changes.borrow().is_empty());
    }
    usable(fresh);
    assert_eq!(census_names(reg), names);
    assert_eq!(sample.picture(reg), before);
    assert_eq!(picture(reg, sibling), keep);
    let _gate = reg.gate(WAIT).unwrap();
    unlink(&reg.records, &cstr(sibling), false).unwrap();
}

fn contrast(reg: &Rc<Registry>, kind: Kind, mode: u32, target: &CStr, absent: bool) {
    let owner = reg.new_owner(kind);
    let sample = Sample::published(&owner);
    if absent {
        match kind {
            Kind::Search => fs::remove_file(owner.path.join("search-only/plugin.py")).unwrap(),
            Kind::Ancestor => fs::remove_dir(owner.path.join("unrelated")).unwrap(),
            _ => unreachable!(),
        }
    }
    leave_restricted(&owner, kind, mode);
    interrupt(owner);
    let changed = Cell::new(false);
    refused(
        reg,
        &sample,
        &|point| {
            match point {
                Point::Names(id, name, raw) if id == sample.id && name == target => {
                    let new = attribute(Uuid::new_v4());
                    let start = raw
                        .windows(PREFIX.len())
                        .position(|w| w == PREFIX.as_bytes())
                        .unwrap();
                    let slot = &mut raw[start..start + new.as_bytes().len()];
                    assert_ne!(slot, new.as_bytes());
                    slot.copy_from_slice(new.as_bytes());
                },
                Point::Bytes(id, bytes) if id == sample.id && target == c"plugin.py" => {
                    assert_eq!(bytes, sample.manifest.terminal.unwrap().1.as_bytes());
                    bytes.copy_from_slice(Uuid::new_v4().as_bytes());
                },
                _ => return Ok(()),
            }
            assert!(!changed.replace(true));
            Ok(())
        },
        false,
    );
    assert!(changed.get());
    usable(recover_sample(reg, &sample, &quiet));
}

fn failed_readable_proof(reg: &Rc<Registry>, mode: u32) {
    let owner = reg.new_owner(Kind::Search);
    let sample = Sample::published(&owner);
    leave_restricted(&owner, Kind::Search, mode);
    interrupt(owner);
    let target = sample.root.join("payload/search-only");
    assert_eq!(target.symlink_metadata().unwrap().mode() & 0o7777, mode);
    let failed = Cell::new(false);
    refused(
        reg,
        &sample,
        &|point| {
            match point {
                Point::Names(id, name, _) if id == sample.id && name == c"search-only" => {
                    // Keep failing every readable observation, including any
                    // repeated by the rollback guard during error handling.
                    if target.symlink_metadata()?.mode() & 0o7777 == 0o700 {
                        failed.set(true);
                        bail!("readable directory attributes unavailable");
                    }
                },
                Point::Change(id, "rollback", _) if id == sample.id => {
                    assert!(failed.get());
                    drop(sample.probe(true));
                },
                _ => (),
            }
            Ok(())
        },
        true,
    );
    assert!(failed.get());
    usable(recover_sample(reg, &sample, &quiet));
}

fn replacement(reg: &Rc<Registry>, kind: Kind, mode: u32, file: bool, missing: bool) {
    let owner = reg.new_owner(kind);
    let sample = Sample::published(&owner);
    let path = owner.path.join(if file {
        "search-only/plugin.py"
    } else if kind == Kind::Search {
        "search-only"
    } else {
        "denied"
    });
    if !file && kind == Kind::Search {
        fs::remove_file(path.join("plugin.py")).unwrap();
    }
    let other = reg.path.join("replacement");
    if file {
        fs::write(&other, Uuid::new_v4().as_bytes()).unwrap();
        fs::set_permissions(&other, fs::Permissions::from_mode(0o600)).unwrap();
    } else {
        fs::create_dir(&other).unwrap();
        fs::set_permissions(&other, fs::Permissions::from_mode(0o700)).unwrap();
        if !missing {
            stamp(&File::open(&other).unwrap(), Uuid::new_v4()).unwrap();
        }
    }
    let replacement = super::named_stat(&other);
    assert_ne!(super::named_stat(&path), replacement);
    leave_restricted(&owner, kind, mode);
    interrupt(owner);
    if file {
        fs::rename(other, &path).unwrap();
    } else {
        fs::remove_dir(&path).unwrap();
        fs::rename(other, &path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    }
    assert_eq!(super::named_stat(&path), replacement);
    refused(reg, &sample, &quiet, false);
    sample.discard(reg);
}

fn evidence_controls(reg: &Rc<Registry>) {
    for case in [
        "unmarked",
        "missing",
        "empty",
        "short",
        "malformed",
        "limit",
        "oversize",
        "mismatch",
        "swapped",
        "unsafe",
        "alias",
        "extra",
        "payload extra",
        "hidden",
        "wrong",
        "truncated",
        "duplicate",
        "unknown",
        "no payload",
        "no token",
        "two tokens",
    ] {
        let owner = reg.new_owner(Kind::Search);
        let sample = Sample::published(&owner);
        let root = &sample.root;
        let marker = root.join("marker");
        let lease = root.join("lease");
        let payload = owner.path.clone();
        let child = payload.join("search-only/plugin.py");
        match case {
            "hidden" => fs::write(payload.join("search-only/extra"), b"keep").unwrap(),
            "no payload" | "no token" => {
                fs::remove_file(&child).unwrap();
                fs::remove_dir(payload.join("search-only")).unwrap();
                fs::remove_dir(&payload).unwrap();
            },
            _ => (),
        }
        if payload.exists() {
            leave_restricted(&owner, Kind::Search, 0o100);
        }
        interrupt(owner);
        let both = |bytes: &[u8]| {
            fs::write(&marker, bytes).unwrap();
            fs::write(&lease, bytes).unwrap();
        };
        let mut bytes = sample.manifest.encode();
        match case {
            "unmarked" => fs::remove_file(&marker).unwrap(),
            "missing" => fs::remove_file(&lease).unwrap(),
            "empty" => both(&[]),
            "short" => both(&bytes[..bytes.len() - 1]),
            "malformed" | "no payload" => both(b"malformed"),
            "limit" => both(&vec![0; LIMIT]),
            "oversize" => both(&vec![0; LIMIT + 1]),
            "mismatch" => {
                bytes[0] ^= 1;
                fs::write(&marker, bytes).unwrap();
            },
            "duplicate" => {
                let mut m = Manifest::decode(&bytes).unwrap();
                m.dirs[2].token = m.dirs[1].token;
                both(&m.encode());
            },
            "unknown" => {
                bytes.push(0);
                both(&bytes);
            },
            "swapped" => {
                let temp = root.join("other");
                fs::rename(&marker, &temp).unwrap();
                fs::rename(&lease, &marker).unwrap();
                fs::rename(&temp, &lease).unwrap();
            },
            "unsafe" => fs::set_permissions(&child, fs::Permissions::from_mode(0o640)).unwrap(),
            "alias" => fs::hard_link(&child, reg.path.join("alias")).unwrap(),
            "extra" => fs::write(root.join("extra"), b"keep").unwrap(),
            "wrong" => fs::write(&child, Uuid::new_v4().as_bytes()).unwrap(),
            "truncated" => fs::write(&child, b"short").unwrap(),
            "two tokens" => stamp(&File::open(root).unwrap(), Uuid::new_v4()).unwrap(),
            "no token" => {
                // Keep the original, now childless record and both inventories.
                // Remove only its private name so a stat match cannot suffice.
                let dir = File::open(root).unwrap();
                let name = attribute(sample.manifest.dirs[0].token);
                #[cfg(target_os = "linux")]
                let rc = unsafe { libc::fremovexattr(dir.as_raw_fd(), name.as_ptr()) };
                #[cfg(target_os = "macos")]
                let rc = unsafe { libc::fremovexattr(dir.as_raw_fd(), name.as_ptr(), 0) };
                ok(rc).unwrap();
            },
            "payload extra" => fs::write(payload.join("extra"), b"keep").unwrap(),
            "hidden" => (),
            _ => unreachable!(),
        }
        let requested = Cell::new(0);
        refused(
            reg,
            &sample,
            &|point| {
                if let Point::Read(id, name, _, n) = point
                    && id == sample.id
                    && name == c"marker"
                {
                    requested.set(requested.get() + n);
                }
                Ok(())
            },
            case == "hidden",
        );
        match case {
            "limit" => assert_eq!(requested.get(), LIMIT + 1),
            "oversize" | "extra" => assert_eq!(requested.get(), 0),
            "alias" => fs::remove_file(reg.path.join("alias")).unwrap(),
            _ => (),
        }
        sample.discard(reg);
    }
}

fn broken_pins(reg: &Rc<Registry>) {
    for (terminal, substitute) in [(false, false), (false, true), (true, false), (true, true)] {
        let owner = reg.new_owner(Kind::Early);
        let sample = Sample::published(&owner);
        if terminal {
            leave_restricted(&owner, Kind::Early, 0);
        } else {
            fs::remove_file(owner.path.join("restore-on-error")).unwrap();
        }
        let pin = owner.path.join(sample.manifest.pins()[0].to_str().unwrap());
        interrupt(owner);
        fs::remove_file(&pin).unwrap();
        if substitute {
            fs::write(pin, []).unwrap();
        }
        refused(reg, &sample, &quiet, false);
        sample.discard(reg);
    }
}

pub(super) fn refusal(census: Census) {
    sandbox(census, "refusal", |reg| {
        capacity(reg, true);
        failed_readable_proof(reg, 0o100);
        failed_readable_proof(reg, 0o300);
        let owner = reg.new_owner(Kind::Denied);
        let sample = Sample::published(&owner);
        leave_restricted(&owner, Kind::Denied, 0o600);
        refused(reg, &sample, &quiet, false);
        interrupt(owner);
        let scan = reg.construct(
            Kind::Search,
            &|point| {
                if matches!(point, Point::Gate(Phase::Start, _)) {
                    bail!("enumeration failure");
                }
                panic!("failed scan continued");
            },
            WAIT,
        );
        assert_eq!(scan.err().unwrap().to_string(), "enumeration failure");
        for fault in ["unavailable", "oversize", "missing", "unterminated"] {
            let hit = Cell::new(false);
            refused(
                reg,
                &sample,
                &|point| {
                    if let Point::Names(id, name, bytes) = point
                        && id == sample.id
                        && name == c"denied"
                    {
                        hit.set(true);
                        match fault {
                            "unavailable" => bail!("unavailable"),
                            "oversize" => {
                                return Err(io::Error::from_raw_os_error(libc::ERANGE).into())
                            },
                            "missing" => {
                                let i = bytes
                                    .windows(PREFIX.len())
                                    .position(|w| w == PREFIX.as_bytes())
                                    .unwrap();
                                bytes[i] = b'x';
                            },
                            _ => *bytes.last_mut().unwrap() = b'x',
                        }
                    }
                    Ok(())
                },
                false,
            );
            assert!(hit.get());
        }
        usable(recover_sample(reg, &sample, &quiet));
        contrast(reg, Kind::Denied, 0o600, c"denied", false);
        contrast(reg, Kind::Search, 0o100, c"search-only", true);
        contrast(reg, Kind::Search, 0o300, c"plugin.py", false);
        contrast(reg, Kind::Ancestor, 0o100, c"plugin.py", true);
        contrast(reg, Kind::Ancestor, 0o100, c"nested", false);
        replacement(reg, Kind::Denied, 0o600, false, false);
        replacement(reg, Kind::Search, 0o100, false, false);
        replacement(reg, Kind::Search, 0o300, true, false);
        replacement(reg, Kind::Denied, 0o600, false, true);
        evidence_controls(reg);
        broken_pins(reg);
    });
}

pub(super) fn native_opens(census: Census) {
    sandbox(census, "opens", |reg| {
        for name in [c"marker", c"lease", c"plugin.py"] {
            for directory in [true, false] {
                let owner = reg.new_owner(Kind::Search);
                let sample = Sample::published(&owner);
                let target = if name == c"plugin.py" {
                    owner.path.join("search-only/plugin.py")
                } else {
                    sample.root.join(name.to_str().unwrap())
                };
                leave_restricted(&owner, Kind::Search, 0o300);
                interrupt(owner);
                if directory {
                    fs::remove_file(&target).unwrap();
                    fs::create_dir(&target).unwrap();
                }
                let target_id = super::named_stat(&target);
                let flags = RefCell::new(vec![]);
                let reads = RefCell::new(vec![]);
                let observe = |point: Point<'_>| {
                    match point {
                        Point::Open(id, n, f, opened) if id == sample.id && n == name => {
                            assert_eq!(super::held(opened.unwrap().as_raw_fd()), target_id);
                            flags.borrow_mut().push(f);
                        },
                        Point::Read(id, n, file, size) if id == sample.id => {
                            let same = super::held(file.as_raw_fd()) == target_id;
                            assert_eq!(same, n == name);
                            if same {
                                reads.borrow_mut().push(size);
                            }
                        },
                        _ => (),
                    }
                    Ok(())
                };
                if directory {
                    refused(reg, &sample, &observe, false);
                    assert!(reads.borrow().is_empty());
                    sample.discard(reg);
                } else {
                    usable(recover_sample(reg, &sample, &observe));
                    let reads = reads.into_inner();
                    let size = if name == c"plugin.py" {
                        16
                    } else {
                        sample.manifest.encode().len()
                    };
                    assert!(!reads.is_empty() && reads.len() <= 6);
                    assert!(reads.chunks(2).all(|pair| pair == [size, 1]));
                }
                let flags = flags.into_inner();
                assert!(!flags.is_empty() && flags.len() <= 3);
                for f in flags {
                    assert_ne!(f & libc::O_NONBLOCK, 0);
                    assert_ne!(f & libc::O_NOFOLLOW, 0);
                    assert_ne!(f & libc::O_CLOEXEC, 0);
                    assert_eq!(
                        f & (libc::O_ACCMODE | libc::O_CREAT | libc::O_TRUNC),
                        libc::O_RDONLY
                    );
                }
            }
        }
    });
}
