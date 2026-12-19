//! Private, stationary six-case profile. Expectations are constructed from
//! the layout and setup probes before the production call, also in the receiver.
use super::super::super::paths::validation::opaque as proof;
use super::*;
use std::os::unix::fs::DirBuilderExt;
#[path = "plugin_manifest_roster_opaque_controls.rs"]
mod mutations;

fn live(parent: u32) -> Invocation {
    Invocation {
        profile: Profile::Directory,
        origin: Origin::DirectoryChild(parent),
    }
}
const CASES: [(&str, &str); 6] = [
    ("N-provider", "alias"),
    ("N-dir-existing", "existing"),
    ("N-dir-missing", "missing"),
    ("N-outside", "outside"),
    ("N-restricted-success", "allowed"),
    ("N-restricted-unavailable", "denied"),
];
const PROVIDER: &str = "/proc/thread-self/fd";
const DIR: u32 = libc::S_IFDIR;
const LINK: u32 = libc::S_IFLNK;
const REG: u32 = libc::S_IFREG;
const FOLLOW: i32 = SEARCH & !libc::O_NOFOLLOW;
const READER: i32 = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

#[derive(Clone, Copy, Debug, Ord, PartialOrd, PartialEq, Eq, Serialize, Deserialize)]
struct Object(u32, u64, u64, bool, u64);
fn object(m: Metadata) -> Object {
    let NativeAttachment::Mount { kind, id } = m.attachment else {
        panic!("missing mount {m:?}")
    };
    Object(
        m.file_type,
        m.device,
        m.inode,
        kind == MountIdKind::Unique,
        id,
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Node {
    object: Object,
    mask: u32,
    owner: u32,
    mode: u32,
    links: u64,
}

fn node(fd: i32, name: &str, flags: i32) -> Result<Node, i32> {
    let raw = audit::probe(fd, &cstr(name), flags, audit::DUAL)?;
    let st = audit::probe(
        fd,
        &cstr(name),
        flags,
        audit::DUAL | libc::STATX_BASIC_STATS,
    )?;
    assert_eq!(
        (
            raw.stx_ino,
            raw.stx_dev_major,
            raw.stx_dev_minor,
            raw.stx_mode & 0xf000,
            audit::mount(&raw)
        ),
        (
            st.stx_ino,
            st.stx_dev_major,
            st.stx_dev_minor,
            st.stx_mode & 0xf000,
            audit::mount(&st)
        )
    );
    let (kind, id) = audit::mount(&st).expect("missing mount");
    assert_eq!(st.stx_mask & 0x10f, 0x10f, "statx {fd}/{name}");
    let mode = u32::from(st.stx_mode);
    Ok(Node {
        object: Object(
            mode & libc::S_IFMT,
            libc::makedev(st.stx_dev_major, st.stx_dev_minor),
            st.stx_ino,
            kind == MountIdKind::Unique,
            id,
        ),
        mask: raw.stx_mask,
        owner: st.stx_uid,
        mode: mode & 0o7777,
        links: st.stx_nlink.into(),
    })
}

type Slots = BTreeMap<i32, (Object, i32, i32)>;
fn slots(s: &Snapshot) -> Slots {
    s.objects
        .iter()
        .map(|(&fd, &m)| {
            let (a, b) = s.flags[&fd];
            (fd, (object(m), a, b))
        })
        .collect()
}

// NOFILE is an allocation ceiling, not an inventory boundary. Exclude only
// the enumeration fd, identified while still open. Never skip a failed stat.
fn full() -> Snapshot {
    let path = c"/proc/thread-self/fd";
    let stream = unsafe { libc::opendir(path.as_ptr()) };
    assert!(!stream.is_null(), "caller inventory errno {}", errno());
    let own = unsafe { libc::dirfd(stream) };
    assert!(own >= 0);
    let mut fds = Vec::new();
    loop {
        let (p, e) = unsafe {
            *libc::__errno_location() = 0;
            let p = libc::readdir(stream);
            (p, *libc::__errno_location())
        };
        if p.is_null() {
            assert_eq!(e, 0, "incomplete caller inventory");
            break;
        }
        let bytes = unsafe { CStr::from_ptr(std::ptr::addr_of!((*p).d_name).cast()) };
        if !matches!(bytes.to_bytes(), b"." | b"..") {
            fds.push(bytes.to_str().unwrap().parse::<i32>().unwrap())
        }
    }
    assert_eq!(unsafe { libc::closedir(stream) }, 0);
    assert!(fds.contains(&own));
    Snapshot::from_inventory(
        fds.into_iter()
            .filter(|&fd| fd != own)
            .map(|fd| (fd, held(fd)))
            .collect(),
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Access {
    held: Node,
    prefix: Node,
    sibling: Node,
    read: Result<Object, i32>,
    effective: [i32; 2],
    direct: Result<Node, i32>,
    alias: Result<Node, i32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Setup {
    root: i32,
    base: i32,
    target: i32,
    provider: i32,
    parent_pid: u32,
    pid: u32,
    tid: u32,
    uid: u32,
    gid: u32,
    filesystem: [i64; 3],
    nodes: BTreeMap<String, Node>,
    // Preserve slots even for variable readdir order and repeated root observations.
    listing: Vec<(usize, String)>,
    outside: Vec<(usize, Node)>,
    forms: Vec<(i32, String, Result<Node, i32>)>,
    scoped: Vec<(String, Result<Object, i32>)>,
    access: Vec<Access>,
    capacity: Vec<i32>,
    occupied: usize,
    available: usize,
    name_max: usize,
    before: Slots,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Row {
    id: String,
    source: Provenance,
    status: Status,
    operand: String,
    setup: Setup,
    trace: Trace,
    result: OutcomeRecord,
    after: Slots,
    restored: Slots,
    removed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Suite {
    soft: u64,
    hard: u64,
    cap: u64,
    baseline: Slots,
    #[serde(skip)]
    pub(super) rows: Vec<Row>,
    final_slots: Slots,
    final_limits: (u64, u64),
}

fn filesystem(path: &Path) -> i64 {
    let mut st = MaybeUninit::<libc::statfs>::uninit();
    assert_eq!(
        unsafe { libc::statfs(cstr(path.as_os_str().as_bytes()).as_ptr(), st.as_mut_ptr()) },
        0
    );
    // libc exposes f_type as unsigned on musl.
    unsafe { st.assume_init() }.f_type as _
}
fn operand(i: usize, n: i32) -> String {
    let leaf = CASES[i].1;
    if i == 1 {
        format!("detour/../detour/../via/{n}/loop/../{leaf}")
    } else {
        format!("./via/{n}/{leaf}")
    }
}

fn access(set: &Setup, leaf: &str) -> Access {
    let d = set.target;
    let prefix = format!("./via/{d}");
    let effective = [libc::R_OK, libc::X_OK].map(|mode| {
        if unsafe { libc::faccessat(set.root, c"team".as_ptr(), mode, libc::AT_EACCESS) } == 0 {
            0
        } else {
            errno()
        }
    });
    Access {
        held: node(d, "", libc::AT_EMPTY_PATH).unwrap(),
        prefix: node(set.base, &prefix, 0).unwrap(),
        sibling: node(set.root, "base/control", 0).unwrap(),
        read: open_at(set.root, c"team", READER).map(|owner| object(held(owner.as_raw_fd()))),
        effective,
        direct: node(d, leaf, 0),
        alias: node(set.base, &format!("{prefix}/{leaf}"), 0),
    }
}

struct Restore<'a>(&'a File);
impl Drop for Restore<'_> {
    fn drop(&mut self) {
        self.0
            .set_permissions(Permissions::from_mode(0o700))
            .expect("restore team")
    }
}

fn layout(i: usize, set: &Setup) -> Vec<(&'static str, i32, String, u32)> {
    let (b, r, d) = (set.base, set.root, set.target);
    let pid = format!("/proc/{}", set.pid);
    let tid = format!("{pid}/task/{}", set.tid);
    let mut names = vec![
        ("repo", r, ".".into(), DIR),
        ("base", r, "base".into(), DIR),
        ("control", b, "control".into(), REG),
        (
            "team",
            r,
            if i == 3 { "../outside" } else { "team" }.into(),
            DIR,
        ),
        ("via", b, "via".into(), LINK),
        ("slash", b, "/".into(), DIR),
        ("proc", b, "/proc".into(), DIR),
        ("thread", b, "/proc/thread-self".into(), LINK),
        ("pid", b, pid.clone(), DIR),
        ("task", b, format!("{pid}/task"), DIR),
        ("tid", b, tid.clone(), DIR),
        ("provider", b, format!("{tid}/fd"), DIR),
        ("magic", set.provider, d.to_string(), LINK),
    ];
    if i != 2 {
        names.push(("leaf", d, CASES[i].1.into(), if i == 1 { DIR } else { REG }));
    }
    if i == 1 {
        names.extend([
            ("detour", b, "detour".into(), DIR),
            ("loop", d, "loop".into(), DIR),
        ])
    }
    names
}

fn forms(i: usize, s: &Setup) -> Vec<(i32, String, &'static str)> {
    let n = s.target;
    let leaf = CASES[i].1;
    vec![
        (s.base, format!("{PROVIDER}/{n}"), "team"),
        (s.base, format!("{PROVIDER}/{n}/{leaf}"), "leaf"),
        (s.provider, n.to_string(), "team"),
        (s.provider, format!("{n}/{leaf}"), "leaf"),
        (s.base, format!("./via/{n}"), "team"),
        (s.base, operand(i, n), "leaf"),
    ]
}

fn measure(i: usize, path: &Path) -> (Setup, Trace, OutcomeRecord, Slots) {
    let repo = path.join("repo");
    let base = repo.join("base");
    let team = if i == 3 {
        path.join("outside")
    } else {
        repo.join("team")
    };
    let target = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("target");
    assert_eq!(target.canonicalize().unwrap(), target);
    assert!(path
        .canonicalize()
        .unwrap()
        .starts_with(target.join("issue-731-fixtures")));
    for dir in [&repo, &base, &team] {
        fs::DirBuilder::new().mode(0o700).create(dir).unwrap();
    }
    symlink(PROVIDER, base.join("via")).unwrap();
    File::create(base.join("control")).unwrap();
    let leaf = CASES[i].1;
    if i == 1 {
        for dir in [base.join("detour"), team.join("loop"), team.join(leaf)] {
            fs::create_dir(dir).unwrap()
        }
    } else if i != 2 {
        File::create(team.join(leaf)).unwrap();
    }
    let root = File::open(&repo).unwrap();
    let parent = File::open(&base).unwrap();
    let directory = File::open(&team).unwrap();
    let provider = File::open(PROVIDER).unwrap();
    let mut set = Setup {
        root: root.as_raw_fd(),
        base: parent.as_raw_fd(),
        target: directory.as_raw_fd(),
        provider: provider.as_raw_fd(),
        parent_pid: unsafe { libc::getppid() } as u32,
        pid: std::process::id(),
        tid: unsafe { libc::syscall(libc::SYS_gettid) } as u32,
        uid: unsafe { libc::geteuid() },
        gid: unsafe { libc::getegid() },
        filesystem: [
            filesystem(&target),
            filesystem(path),
            filesystem(Path::new(PROVIDER)),
        ],
        nodes: BTreeMap::new(),
        listing: Vec::new(),
        outside: Vec::new(),
        forms: Vec::new(),
        scoped: Vec::new(),
        access: Vec::new(),
        capacity: Vec::new(),
        occupied: 0,
        available: 0,
        name_max: name_max(directory.as_raw_fd()).unwrap(),
        before: slots(&full()),
    };
    let cap = Census::limits().unwrap().rlim_cur as usize;
    set.occupied = set.before.keys().filter(|&&fd| (fd as usize) < cap).count();
    set.available = cap - set.occupied;
    for (label, dir) in [("worktree", &target), ("fixture", &path.to_path_buf())] {
        let fd = File::open(dir).unwrap();
        set.nodes.insert(
            label.into(),
            node(fd.as_raw_fd(), "", libc::AT_EMPTY_PATH).unwrap(),
        );
    }
    for (label, fd, name, kind) in layout(i, &set) {
        let named =
            node(fd, &name, NOFOLLOW).unwrap_or_else(|e| panic!("{label} {name} errno {e}"));
        assert_eq!(named.object.0, kind);
        let owner = open_at(
            fd,
            &cstr(&name),
            libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
        .unwrap();
        assert_eq!(
            node(owner.as_raw_fd(), "", libc::AT_EMPTY_PATH).unwrap(),
            named,
            "held {label}"
        );
        set.nodes.insert(label.into(), named);
    }
    let n = set.target;
    for (fd, name, _) in forms(i, &set) {
        set.forms.push((fd, name.clone(), node(fd, &name, 0)));
    }
    let route = if i == 3 { "base" } else { "team" };
    set.scoped.push((
        route.into(),
        audit::scoped_probe(set.root, &cstr(route)).map(object),
    ));
    let probe = format!("{n}/.");
    set.scoped.push((
        probe.clone(),
        audit::scoped_probe(set.provider, &cstr(&probe)).map(object),
    ));
    let prefix = format!("./via/{n}");
    let how = [
        (libc::O_PATH | libc::O_CLOEXEC) as u64,
        0,
        libc::RESOLVE_NO_MAGICLINKS,
    ];
    let raw = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            set.base,
            cstr(&prefix).as_ptr(),
            how.as_ptr(),
            24usize,
        )
    };
    let result = if raw < 0 {
        Err(errno())
    } else {
        let fd = unsafe { OwnedFd::from_raw_fd(raw as i32) };
        Ok(object(held(fd.as_raw_fd())))
    };
    set.scoped.push((prefix, result));
    if i == 3 {
        let mut cursor = directory.try_clone().unwrap();
        for _ in 0..256 {
            let next = open_at(cursor.as_raw_fd(), c"..", SEARCH).unwrap();
            let m = node(next.as_raw_fd(), "", libc::AT_EMPTY_PATH).unwrap();
            let same = m.object == object(held(cursor.as_raw_fd()));
            set.outside.push((set.outside.len(), m));
            if same {
                break;
            }
            cursor = next.into();
        }
    } else {
        set.listing = listing(&root).into_iter().enumerate().collect();
    }
    let restore = Restore(&directory);
    if i >= 4 {
        set.access.push(access(&set, leaf));
        directory
            .set_permissions(Permissions::from_mode(if i == 4 { 0o100 } else { 0o400 }))
            .unwrap();
        set.access.push(access(&set, leaf));
    }
    let probes: Vec<_> = (0..REQUIRED_SLOTS)
        .map(|_| open_at(set.root, c".", SEARCH).expect("3 + 8 spares"))
        .collect();
    set.capacity = probes.iter().map(AsRawFd::as_raw_fd).collect();
    drop(probes);
    assert_eq!(slots(&full()), set.before);
    // Reject ineffective restrictions before asking production to validate.
    prerequisites(i, &set, cap as u64, false).unwrap();
    let expected = expectations(i, &set).unwrap();
    let path = operand(i, n);
    TRACE.with_borrow_mut(|t| *t = Some(CaptureLog::default()));
    let report = proof::validate(
        Declaration::entrypoint(Path::new(LABEL), &path),
        parent.as_fd(),
        root.as_fd(),
    )
    .unwrap()
    .unwrap();
    let trace = TRACE.with_borrow_mut(|t| t.take().unwrap().finish());
    let result = outcome(&report);
    let after = slots(&full());
    drop(restore);
    assert_eq!(node(n, "", libc::AT_EMPTY_PATH).unwrap(), set.nodes["team"]);
    if i >= 4 {
        set.access.push(access(&set, leaf));
    }
    check_trace(i, &expected, &trace, &result).unwrap();
    (set, trace, result, after)
}

fn listing(root: &File) -> Vec<String> {
    let fd = open_at(root.as_raw_fd(), c".", READER).unwrap();
    use std::os::fd::IntoRawFd;
    let dir = unsafe { libc::fdopendir(fd.into_raw_fd()) };
    assert!(!dir.is_null());
    let mut names = vec![];
    loop {
        let p = unsafe {
            *libc::__errno_location() = 0;
            libc::readdir(dir)
        };
        if p.is_null() {
            assert_eq!(errno(), 0);
            break;
        }
        let name = unsafe { CStr::from_ptr(std::ptr::addr_of!((*p).d_name).cast()) };
        names.push(name.to_str().unwrap().to_owned());
    }
    assert_eq!(unsafe { libc::closedir(dir) }, 0);
    names
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct At(Stage, String, usize, String);

fn at(s: &Site) -> At {
    At(
        if s.stage == Initial {
            Stage::Initial
        } else {
            Stage::Closing
        },
        format!("{:?}", s.side),
        s.position,
        format!("{:?}", s.operation),
    )
}

type Handle = (i32, usize, Object);
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Action {
    Stat(Handle, String, i32, Result<(Object, u32), i32>),
    Live(Handle, u64),
    FilesystemType(Handle, i64),
    Open(Handle, String, i32, String, Result<Handle, i32>),
    Link(Handle, String, usize, String),
    Adopt(Handle),
    Entry(Handle, String),
    Release(Handle, bool),
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Event(usize, At, Action);
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Trace {
    events: Vec<Event>,
    work: Vec<(At, usize, bool, usize)>,
    peak: usize,
    directory_peak: usize,
    acquired: usize,
    released: usize,
    transfers: usize,
    closed: usize,
}

impl Trace {
    fn push(&mut self, site: At, action: Action) {
        self.events.push(Event(self.events.len(), site, action));
    }
}

#[derive(Default)]
struct CaptureLog {
    trace: Trace,
    owners: BTreeMap<i32, Handle>,
    stream: Option<i32>,
    closing: Option<Handle>,
    mask: Option<u32>,
}
thread_local! {static TRACE:RefCell<Option<CaptureLog>>=const{RefCell::new(None)};}
fn capture<T>(f: impl FnOnce(&mut CaptureLog) -> T) -> Option<T> {
    TRACE.with_borrow_mut(|log| log.as_mut().map(f))
}
impl CaptureLog {
    fn handle(&self, fd: i32) -> Handle {
        let id = object(held(fd));
        if let Some(&h) = self.owners.get(&fd) {
            assert_eq!(h.2, id);
            h
        } else {
            (fd, 0, id)
        }
    }
    fn acquire(&mut self, fd: i32) -> Handle {
        self.trace.acquired += 1;
        let h = (fd, self.trace.acquired, object(held(fd)));
        assert!(self.owners.insert(fd, h).is_none());
        self.trace.peak = self.trace.peak.max(self.owners.len());
        self.trace.directory_peak = self
            .trace
            .directory_peak
            .max(self.owners.values().filter(|h| h.2 .0 == DIR).count());
        h
    }
    fn action(&mut self, action: Action) {
        let at = self.trace.work.last().unwrap().0.clone();
        self.trace.push(at, action);
    }
    fn finish(self) -> Trace {
        assert!(self.owners.is_empty() && self.stream.is_none() && self.closing.is_none());
        self.trace
    }
}

pub(in super::super::super) fn boundary(flags: u64, resolve: u64, mode: u64, size: usize) {
    capture(|_| {
        assert_eq!(
            (flags, resolve, mode, size),
            (
                (libc::O_PATH | libc::O_CLOEXEC) as u64,
                libc::RESOLVE_NO_MAGICLINKS,
                0,
                24
            )
        );
    });
}
pub(in super::super::super) fn scoped_boundary(flags: u64, resolve: u64) {
    capture(|_| {
        assert_eq!(
            (flags, resolve),
            (
                SEARCH as u64,
                libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS
            )
        )
    });
}
pub(in super::super::super) fn request_mask(mask: u32) {
    capture(|_| assert_eq!(mask, audit::DUAL));
}
pub(in super::super::super) fn mask(mask: u32) {
    capture(|c| assert!(c.mask.replace(mask).is_none()));
}
pub(in super::super::super) fn payment(s: &Site, cost: usize, paid: bool) {
    capture(|c| {
        assert!(paid, "{s:?}");
        if s.operation == Op::WholeStat {
            assert!(c.owners.is_empty())
        }
        c.trace.work.push((at(s), cost, false, c.trace.work.len()))
    });
}
pub(in super::super::super) fn comparison(s: &Site) {
    capture(|c| {
        let last = c.trace.work.last_mut().unwrap();
        assert_eq!(last.0, at(s));
        assert!(!last.2);
        last.2 = true;
    });
}
pub(in super::super::super) fn closing(fd: i32, before: bool) {
    capture(|c| {
        if before {
            assert!(c.closing.replace(c.handle(fd)).is_none());
        } else {
            let h = c.owners.remove(&fd).unwrap();
            assert_eq!(c.closing.take(), Some(h));
            assert_eq!(unsafe { libc::fcntl(fd, libc::F_GETFD) }, -1);
            assert_eq!(errno(), libc::EBADF);
            let stream = c.stream == Some(fd);
            if stream {
                c.stream = None;
                c.trace.closed += 1
            }
            c.trace.released += 1;
            c.action(Action::Release(h, stream));
        }
    });
}
pub(in super::super::super) fn adopted(fd: i32) {
    capture(|c| {
        assert!(c.stream.replace(fd).is_none());
        c.trace.transfers += 1;
        c.action(Action::Adopt(c.handle(fd)));
    });
}
pub(in super::super::super) fn entry(name: &CStr) {
    capture(|c| {
        c.action(Action::Entry(
            c.handle(c.stream.unwrap()),
            name.to_str().unwrap().into(),
        ))
    });
}

/// `nlink_t` is 32 bits on some targets and 64 on others.
fn link_count(count: impl Into<u64>) -> u64 {
    count.into()
}

pub(in super::super) fn dispatch(site: &Site, r: Request<'_>) -> Option<NativeResult> {
    let parent = capture(|c| c.handle(r.fd))?;
    let result = native::dispatch(r);
    capture(|c| {
        let name = |n: &CStr| n.to_str().unwrap().to_owned();
        let mut stat = || match &result {
            Ok(Reply::Metadata(m)) => Ok((object(*m), c.mask.take().unwrap())),
            Err(e) => Err(*e),
            _ => panic!("incomplete {site:?}"),
        };
        let action = match r.call {
            Call::Stat => Action::Stat(parent, String::new(), libc::AT_EMPTY_PATH, stat()),
            Call::StatAt { name: n, flags } => Action::Stat(parent, name(n), flags, stat()),
            Call::FilesystemType => {
                let Ok(Reply::FilesystemType(kind)) = &result else {
                    panic!("{site:?}")
                };
                Action::FilesystemType(parent, *kind)
            },
            Call::Liveness => {
                let Ok(Reply::Liveness(m, count)) = &result else {
                    panic!("{site:?}")
                };
                assert_eq!(m.object(), held(r.fd).object());
                Action::Live(parent, link_count(*count))
            },
            Call::ReadLink { name: n, capacity } => {
                let Ok(Reply::Link(t)) = &result else {
                    panic!("{site:?}")
                };
                Action::Link(
                    parent,
                    name(n),
                    capacity,
                    std::str::from_utf8(t.as_bytes()).unwrap().into(),
                )
            },
            call => {
                let (kind, n, flags) = match call {
                    Call::OpenAt { name, flags } => ("open", name, flags),
                    Call::Qualify(n) => ("qualify", n, libc::O_PATH | libc::O_CLOEXEC),
                    Call::Scoped(n) => ("scoped", n, SEARCH),
                    _ => panic!("unexpected {call:?}"),
                };
                let opened = match &result {
                    Ok(Reply::Directory(fd) | Reply::Qualified(fd)) => {
                        Ok(c.acquire(fd.as_raw_fd()))
                    },
                    Err(e) => Err(*e),
                    _ => panic!("{site:?}"),
                };
                Action::Open(parent, name(n), flags, kind.into(), opened)
            },
        };
        c.trace.push(at(site), action);
    });
    Some(result)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PassRecord {
    whole: Result<Object, i32>,
    selected: Option<Object>,
    ascent: Vec<(Object, Object)>,
    names: Vec<String>,
    endpoint: Option<(Object, String, Option<Object>)>,
}
type StopRecord = (
    At,
    String,
    Option<i32>,
    Option<Object>,
    Option<Object>,
    String,
);
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct OutcomeRecord {
    passes: Vec<PassRecord>,
    outside: Option<(Object, Object)>,
    stop: Option<StopRecord>,
    scoped: Vec<(Stage, usize, String, Option<i32>)>,
    work: usize,
}

fn outcome(report: &proof::Report) -> OutcomeRecord {
    let relation = |r: &ManifestParentRelation| (object(r.child), object(r.parent));
    let passes = std::iter::once(&report.initial)
        .chain(report.closing.iter())
        .map(|h| {
            let whole = match h.whole.as_ref().unwrap() {
                Ok(NativeSelection::Complete(m)) => Ok(object(*m)),
                Err(s) => {
                    assert_eq!(s.native, Some(NativeOperation::Statx));
                    Err(s.errno.unwrap())
                },
                _ => panic!("partial selection"),
            };
            PassRecord {
                whole,
                selected: h.selected.map(object),
                ascent: h.ascent.iter().map(relation).collect(),
                names: h.names.iter().map(|n| n.to_str().unwrap().into()).collect(),
                endpoint: h.endpoint.as_ref().map(|(p, n, m)| {
                    (
                        object(*p),
                        n.as_c_str().to_str().unwrap().into(),
                        m.map(object),
                    )
                }),
            }
        })
        .collect();
    OutcomeRecord {
        passes,
        outside: report.outside.as_ref().map(relation),
        stop: report.stop.as_ref().map(|s| {
            (
                at(s),
                format!("{:?}", s.reason),
                s.errno,
                s.from.map(object),
                s.observed.map(object),
                format!(
                    "{:?}",
                    report.closing.as_ref().unwrap_or(&report.initial).role
                ),
            )
        }),
        scoped: report
            .scoped
            .iter()
            .map(|s| {
                (
                    if s.stage == Initial {
                        Stage::Initial
                    } else {
                        Stage::Closing
                    },
                    s.position,
                    s.name.to_str().unwrap().into(),
                    s.errno,
                )
            })
            .collect(),
        work: LIMIT - report.remaining,
    }
}

// Fixed syscall itinerary. These are fixture roles, not validation cursors.
// Names, directory order and outside depths come only from setup witnesses.
// Slot allocation is the lowest available number, including on immediate reuse.
struct ExpectedRun<'a> {
    s: &'a Setup,
    i: usize,
    trace: Trace,
    result: OutcomeRecord,
    stage: Stage,
    side: ValidationSide,
    pos: usize,
    component: bool,
    live: BTreeSet<i32>,
    seen: BTreeSet<Object>,
    edges: BTreeMap<(Object, String), usize>,
    parents: BTreeMap<Object, usize>,
}
use Action::*;
impl ExpectedRun<'_> {
    fn site(&self, op: Op) -> At {
        At(
            self.stage,
            format!("{:?}", self.side),
            self.pos,
            format!("{op:?}"),
        )
    }
    fn position(&mut self, side: ValidationSide, pos: usize, component: bool) {
        self.side = side;
        self.pos = pos;
        self.component = component
    }
    fn bill(&mut self, op: Op, n: usize, cmp: bool) {
        self.trace
            .work
            .push((self.site(op), n, cmp, self.trace.work.len()));
    }
    fn pay(&mut self, op: Op, n: usize) {
        self.bill(op, n, false);
    }
    fn cmp(&mut self, op: Op) {
        self.bill(op, 1, true)
    }
    fn action(&mut self, a: Action) {
        self.trace
            .push(self.trace.work.last().unwrap().0.clone(), a);
    }
    fn fact(&mut self, op: Op, tuple: bool) {
        self.pay(op, 1);
        if self.stage == Stage::Closing {
            self.bill(op, 1 + usize::from(self.component), true);
            if tuple {
                self.cmp(op)
            }
        }
    }
    fn observe(&mut self, op: Op, obj: Object) {
        self.pay(op, 1);
        if !self.seen.insert(obj) {
            self.cmp(op)
        }
    }
    fn relation(&mut self, op: Op, obj: Object) {
        self.pay(op, 1);
        let count = self.parents.entry(obj).or_default();
        *count += 1;
        for _ in 1..*count {
            self.cmp(op)
        }
    }
    fn obj(&self, key: &str) -> Object {
        self.s.nodes[key].object
    }
    fn node(&self, h: Handle) -> &Node {
        self.s
            .nodes
            .values()
            .chain(self.s.outside.iter().map(|(_, node)| node))
            .find(|n| n.object == h.2)
            .unwrap()
    }
    fn stat(&mut self, op: Op, h: Handle, name: &str, flags: i32, want: Result<Object, i32>) {
        self.pay(op, 1);
        let m = want.map(|o| (o, self.node((0, 0, o)).mask));
        self.action(Stat(h, name.into(), flags, m));
    }
    fn live(&mut self, h: Handle) {
        self.pay(Op::Liveness, 1);
        self.action(Live(h, self.node(h).links));
        self.cmp(Op::Liveness);
    }
    fn held(&mut self, h: Handle, op: Op, join: bool) {
        self.stat(op, h, "", libc::AT_EMPTY_PATH, Ok(h.2));
        self.observe(op, h.2);
        self.fact(op, true);
        if join {
            self.cmp(op)
        }
        if op != Op::ParentHeldStat {
            self.live(h);
        }
    }
    fn named(&mut self, op: Op, h: Handle, name: &str, key: &str) {
        let entry = op == Op::EntryNamedStat;
        self.pay(op, 5);
        if key == "leaf" && self.i == 2 {
            self.stat(op, h, name, NOFOLLOW, Err(libc::ENOENT));
            self.fact(op, false);
            return;
        }
        let object = self.obj(key);
        self.stat(op, h, name, NOFOLLOW, Ok(object));
        if entry && key == "team" && self.stage == Stage::Closing {
            let last = self.trace.work.last_mut().unwrap();
            last.1 = 2;
            last.2 = true;
        }
        let count = self.edges.entry((h.2, name.into())).or_default();
        *count += 1;
        for _ in 1..*count {
            self.cmp(op)
        }
        self.observe(op, object);
        if !entry {
            self.fact(op, true);
        }
        if object.0 == DIR && name != "." {
            self.relation(op, object)
        }
    }
    fn open(&mut self, op: Op, h: Handle, name: &str, flags: i32, target: Object) -> Handle {
        let kind = match op {
            Op::QualificationOpen => "qualify",
            Op::ForwardSearchOpen if self.side == Rooted => "scoped",
            _ => "open",
        };
        if kind == "scoped" {
            self.pay(Op::CopyScopedName, 1);
            self.result
                .scoped
                .push((self.stage, self.pos, name.into(), None));
        }
        let fd = self
            .s
            .capacity
            .iter()
            .find(|fd| !self.live.contains(fd))
            .copied()
            .unwrap();
        self.live.insert(fd);
        self.trace.acquired += 1;
        let next = (fd, self.trace.acquired, target);
        self.trace.peak = self.trace.peak.max(self.live.len());
        self.trace.directory_peak = self.trace.peak;
        self.pay(op, 2);
        self.action(Open(h, name.into(), flags, kind.into(), Ok(next)));
        next
    }
    fn close(&mut self, h: Handle, stream: bool) {
        if h.1 == 0 {
            return;
        }
        assert!(self.live.remove(&h.0));
        self.trace.released += 1;
        self.trace.closed += usize::from(stream);
        self.action(Release(h, stream));
    }
    fn down(&mut self, h: Handle, name: &str, key: &str) -> Handle {
        let next = self.open(Op::ForwardSearchOpen, h, name, SEARCH, self.obj(key));
        self.held(next, Op::ForwardHeldStat, true);
        next
    }
    fn up(&mut self, h: Handle, parent: Object) -> Handle {
        let next = self.open(Op::ParentSearchOpen, h, "..", SEARCH, parent);
        self.held(next, Op::ParentHeldStat, false);
        self.relation(Op::ParentHeldStat, h.2);
        self.live(next);
        next
    }
    fn forward(&mut self, h: Handle, name: &str, key: &str) -> Handle {
        self.pay(Op::TargetComponent, 7);
        self.named(Op::ForwardNamedStat, h, name, key);
        if name == "." {
            self.cmp(Op::ForwardNamedStat)
        }
        let next = self.down(h, name, key);
        self.close(h, false);
        self.pos += 1;
        next
    }
    fn link(
        &mut self,
        h: Handle,
        path: &str,
        key: &str,
        target: &str,
        text: Option<&str>,
    ) -> Handle {
        let name = path.rsplit('/').next().unwrap();
        let base = if key == "thread" {
            h
        } else {
            (self.s.base, 0, self.obj("base"))
        };
        let dest = self.obj(target);
        self.pay(Op::TargetComponent, 7);
        self.named(Op::ForwardNamedStat, h, name, key);
        if key != "thread" {
            self.pay(Op::QualificationOpen, 3)
        }
        let flags = libc::O_PATH | libc::O_CLOEXEC;
        if text.is_some() {
            let q = self.open(Op::QualificationOpen, base, path, flags, dest);
            self.fact(Op::QualificationOpen, false);
            self.held(q, Op::QualificationHeldStat, false);
            self.close(q, false);
        } else {
            self.pay(Op::QualificationOpen, 2);
            self.action(Open(
                base,
                path.into(),
                flags,
                "qualify".into(),
                Err(libc::ELOOP),
            ));
            self.fact(Op::QualificationOpen, false);
            self.pay(Op::QualificationOpen, 2);
            self.pay(Op::QualificationOpen, 1);
            self.action(FilesystemType(h, self.s.filesystem[2]));
        }
        let q = self.open(Op::ForwardSearchOpen, base, path, FOLLOW, dest);
        self.held(q, Op::ForwardHeldStat, text.is_some());
        self.close(q, false);
        let local = self.open(Op::ForwardSearchOpen, h, name, FOLLOW, dest);
        self.held(local, Op::ForwardHeldStat, true);
        self.named(Op::LinkRecheck, h, name, key);
        if let Some(bytes) = text {
            self.pay(Op::LinkRead, 5);
            self.action(Link(h, name.into(), 256, bytes.into()));
            self.fact(Op::LinkRead, false);
            if self.stage == Stage::Closing {
                self.cmp(Op::LinkRead)
            }
            self.named(Op::LinkRecheck, h, name, key);
            self.pay(Op::PushTarget, 2);
            self.close(local, false);
        }
        local
    }
    fn prefix(&mut self, mut h: Handle) -> Handle {
        self.position(Original, 0, true);
        let path = if self.i == 1 {
            for _ in 0..2 {
                h = self.forward(h, "detour", "detour");
                self.pay(Op::TargetComponent, 7);
                let next = self.up(h, self.obj("base"));
                self.close(h, false);
                h = next;
                self.pos += 1;
            }
            "detour/../detour/../via"
        } else {
            h = self.forward(h, ".", "base");
            "./via"
        };
        self.link(h, path, "via", "provider", Some(PROVIDER));
        let slash = self.open(Op::RestartOpen, h, "/", SEARCH, self.obj("slash"));
        self.held(slash, Op::RestartHeldStat, false);
        self.close(h, false);
        self.pos += 1;
        h = self.forward(slash, "proc", "proc");
        let (pid, tid) = (self.s.pid, self.s.tid);
        self.link(
            h,
            "thread-self",
            "thread",
            "tid",
            Some(&format!("{pid}/task/{tid}")),
        );
        self.pos += 1;
        h = self.forward(h, &pid.to_string(), "pid");
        h = self.forward(h, "task", "task");
        h = self.forward(h, &tid.to_string(), "tid");
        self.pay(Op::Resume, 1);
        self.cmp(Op::Resume);
        self.pos += 1;
        h = self.forward(h, "fd", "provider");
        self.pay(Op::Resume, 1);
        self.cmp(Op::Resume);
        self.pos += 1;
        let d = self.link(
            h,
            &format!("{path}/{}", self.s.target),
            "magic",
            "team",
            None,
        );
        self.close(h, false);
        self.pos += 1;
        d
    }
    fn suffix(&mut self, d: Handle, side: ValidationSide, index: usize) {
        self.position(side, index, true);
        let mut h = d;
        if self.i == 1 {
            self.pay(Op::Suffix, 7);
            self.named(Op::ForwardNamedStat, h, "loop", "loop");
            h = self.down(h, "loop", "loop");
            if side == Rooted {
                let back = self.up(h, d.2);
                self.close(back, false);
                self.cmp(Op::ForwardNamedStat);
            }
            self.pos += 1;
            self.pay(Op::Suffix, 7);
            let back = self.up(h, d.2);
            self.close(h, false);
            h = back;
            self.pos += 1;
        }
        let leaf = CASES[self.i].1;
        let op = Op::TerminalNamedStat;
        self.pay(Op::Suffix, 7);
        self.live(h);
        if side == Rooted {
            self.cmp(op);
            self.pay(op, 2);
        }
        self.named(op, h, leaf, "leaf");
        if self.i == 2 {
            self.named(op, h, leaf, "leaf");
            self.live(h);
        } else {
            self.cmp(op);
            if self.i == 1 {
                let last = self.down(h, leaf, "leaf");
                self.close(h, false);
                if side == Rooted {
                    let back = self.up(last, h.2);
                    self.close(back, false);
                    self.cmp(op);
                }
                self.close(last, false);
            }
        }
    }
    fn recover(&mut self, d: Handle, root: Handle) {
        self.position(Recovery, 0, false);
        self.pay(Op::ParentHeldStat, 1);
        let parent = self.up(d, root.2);
        self.pos = 1;
        self.pay(Op::ParentHeldStat, 1);
        self.close(parent, false);
        self.pos = 0;
        let p = self.up(d, root.2);
        self.cmp(Op::ParentSearchOpen);
        let reader = self.open(Op::ReadableOpen, p, ".", READER, p.2);
        self.pay(Op::Adopt, 1);
        self.trace.transfers += 1;
        self.action(Adopt(reader));
        self.held(reader, Op::ForwardHeldStat, true);
        for (_, name) in &self.s.listing {
            self.pay(Op::Read, 1);
            self.pay(Op::ScanEntry, 1);
            self.pay(Op::CopyEntry, 1);
            self.action(Entry(reader, name.clone()));
            self.pay(Op::MatchEntry, 3);
            if matches!(name.as_str(), "." | "..") {
                continue;
            }
            self.named(Op::EntryNamedStat, p, name, name);
            self.pay(Op::EntryNamedStat, 1);
            if name == "team" {
                break;
            }
        }
        self.close(reader, true);
        self.fact(Op::CopyRecovered, false);
        if self.stage == Stage::Closing {
            self.pay(Op::CopyRecovered, 1)
        }
        let matched = self.down(p, "team", "team");
        self.close(matched, false);
        self.close(d, false);
        self.close(p, false);
    }
    fn pass(&mut self, stage: Stage) {
        self.stage = stage;
        self.edges.clear();
        self.parents.clear();
        self.seen.clear();
        assert!(self.live.is_empty());
        let base = (self.s.base, 0, self.obj("base"));
        let root = (self.s.root, 0, self.obj("repo"));
        self.position(Original, 0, false);
        let whole = match self.i {
            2 => Err(libc::ENOENT),
            5 => Err(libc::EACCES),
            _ => Ok(self.obj("leaf")),
        };
        self.stat(
            Op::WholeStat,
            base,
            &operand(self.i, self.s.target),
            0,
            whole,
        );
        let mut record = PassRecord {
            whole,
            selected: None,
            ascent: vec![],
            names: vec![],
            endpoint: None,
        };
        if self.i == 5 {
            self.result.stop = Some((
                self.site(Op::WholeStat),
                "Native".into(),
                Some(libc::EACCES),
                None,
                None,
                "ManifestParent".into(),
            ));
            self.result.passes.push(record);
            return;
        }
        if let Ok(m) = whole {
            self.observe(Op::WholeStat, m)
        }
        self.fact(Op::WholeStat, whole.is_ok());
        self.pay(Op::DeclarationBytes, 2);
        self.held(base, Op::BaseHeldStat, false);
        self.side = Rooted;
        self.held(root, Op::RootHeldStat, false);
        let d = self.prefix(base);
        let index = self.pos;
        self.suffix(d, Original, index);
        record.selected = Some(d.2);
        record.endpoint = Some((d.2, CASES[self.i].1.into(), whole.ok()));
        if self.i == 3 {
            let mut h = d;
            for (i, m) in &self.s.outside {
                self.position(Recovery, *i, false);
                self.pay(Op::ParentHeldStat, 1);
                let next = self.up(h, m.object);
                record.ascent.push((h.2, next.2));
                if h.2 == next.2 {
                    self.result.outside = Some((h.2, next.2));
                    self.result.stop = Some((
                        self.site(Op::ParentHeldStat),
                        "Changed".into(),
                        None,
                        Some(h.2),
                        Some(next.2),
                        "Parent".into(),
                    ));
                    self.close(next, false);
                }
                if h != d {
                    self.close(h, false);
                }
                h = next;
            }
            self.close(d, false);
        } else {
            record.names.push("team".into());
            record.ascent.push((d.2, root.2));
            self.recover(d, root);
            self.position(Rooted, 0, false);
            self.held(root, Op::RootHeldStat, true);
            self.named(Op::ForwardNamedStat, root, "team", "team");
            self.cmp(Op::ForwardNamedStat);
            let team = self.down(root, "team", "team");
            let back = self.up(team, root.2);
            self.close(back, false);
            self.cmp(Op::ForwardNamedStat);
            self.pos = index;
            self.cmp(Op::Join(Join::RecoveredBase));
            self.suffix(team, Rooted, index);
            if stage == Stage::Closing {
                self.position(Rooted, index, false);
                self.pay(Op::Join(Join::RecoveredBase), 1);
            }
            self.close(team, false);
        }
        self.result.passes.push(record);
        assert!(self.live.is_empty());
    }
}
fn expectations(i: usize, s: &Setup) -> Check<(Trace, OutcomeRecord)> {
    let mut run = ExpectedRun {
        s,
        i,
        trace: Trace::default(),
        result: OutcomeRecord {
            passes: vec![],
            outside: None,
            stop: None,
            scoped: vec![],
            work: 0,
        },
        stage: Stage::Initial,
        side: Original,
        pos: 0,
        component: false,
        live: BTreeSet::new(),
        seen: BTreeSet::new(),
        edges: BTreeMap::new(),
        parents: BTreeMap::new(),
    };
    run.pass(Stage::Initial);
    if !matches!(i, 3 | 5) {
        run.pass(Stage::Closing)
    }
    run.result.work = run.trace.work.iter().map(|(_, n, _, _)| n).sum();
    ensure!(
        run.result.work <= LIMIT && run.trace.peak <= 3,
        "fixture exceeds limits"
    );
    Ok((run.trace, run.result))
}

fn compare<T: PartialEq + std::fmt::Debug>(what: &str, want: &[T], got: &[T]) -> Check<()> {
    for i in 0..want.len().max(got.len()) {
        ensure!(
            want.get(i) == got.get(i),
            "{what} {i} need {:?} got {:?}",
            want.get(i),
            got.get(i)
        );
    }
    Ok(())
}

fn check_trace(
    i: usize,
    expected: &(Trace, OutcomeRecord),
    t: &Trace,
    out: &OutcomeRecord,
) -> Check<()> {
    let id = CASES[i].0;
    let (want, result) = expected;
    compare(&format!("{id} operation"), &want.events, &t.events)?;
    compare(&format!("{id} charge"), &want.work, &t.work)?;
    ensure!(want == t, "{id} owner, peak or stream counts");
    ensure!(
        result == out,
        "{id} production result need {result:?} got {out:?}"
    );
    Ok(())
}

fn prerequisites(i: usize, s: &Setup, cap: u64, restored: bool) -> Check<()> {
    let [mount, fixture, provider] = s.filesystem;
    ensure!(
        mount == fixture && mount != 0 && provider == libc::PROC_SUPER_MAGIC,
        "filesystem {:?}",
        s.filesystem
    );
    ensure!(
        s.uid != 0,
        "effective UID is {}, run as a non-root fixture owner",
        s.uid
    );
    ensure!(s.pid != 0, "process ID {} must be nonzero", s.pid);
    ensure!(s.tid != 0, "thread ID {} must be nonzero", s.tid);
    let name = CASES[i].1;
    ensure!(
        s.name_max >= name.len(),
        "NAME_MAX is {} bytes, {name:?} requires {} bytes",
        s.name_max,
        name.len()
    );
    let required = layout(i, s);
    let count = required.len() + 2;
    for (label, _, _, kind) in required.into_iter().chain([
        ("worktree", 0, String::new(), DIR),
        ("fixture", 0, String::new(), DIR),
    ]) {
        let n = s
            .nodes
            .get(label)
            .with_context(|| format!("missing {label}"))?;
        ensure!(
            n.object.0 == kind
                && n.links > 0
                && complete_mask(n.mask)
                && n.object.3 == (n.mask & 0x4000 != 0)
                && n.object.2 > 0,
            "{label} {n:?}"
        );
        if !matches!(
            label,
            "slash" | "proc" | "thread" | "pid" | "task" | "tid" | "provider" | "magic"
        ) {
            let w = s.nodes.get("worktree").context("missing worktree")?.object;
            ensure!(
                n.owner == s.uid && (n.object.1, n.object.3, n.object.4) == (w.1, w.3, w.4),
                "{label} owner or attachment {n:?}"
            );
        }
        if matches!(label, "base" | "repo" | "team" | "fixture") {
            ensure!(n.mode == 0o700, "{label} mode {:o}", n.mode)
        }
    }
    ensure!(s.nodes.len() == count, "unexpected object");
    let obj = |name: &str| s.nodes[name].object;
    let mut distinct = BTreeSet::new();
    for (key, n) in &s.nodes {
        ensure!(
            distinct.insert(n.object) && n.object.3 == obj("team").3,
            "duplicate or incomparable {key}"
        );
        if matches!(
            key.as_str(),
            "thread" | "pid" | "task" | "tid" | "provider" | "magic"
        ) {
            ensure!(
                (n.object.1, n.object.4) == (obj("proc").1, obj("proc").4),
                "provider attachment {key}"
            );
        }
    }
    for (fd, key) in [
        (s.base, "base"),
        (s.root, "repo"),
        (s.target, "team"),
        (s.provider, "provider"),
    ] {
        ensure!(
            s.before.get(&fd).is_some_and(|v| v.0 == obj(key)),
            "{key} fd {fd}"
        );
    }
    ensure!(
        s.occupied == s.before.keys().filter(|&&fd| (fd as u64) < cap).count()
            && s.occupied.checked_add(s.available) == Some(cap as usize),
        "occupied and available"
    );
    let free: Vec<_> = (0..cap as i32)
        .filter(|fd| !s.before.contains_key(fd))
        .take(REQUIRED_SLOTS)
        .collect();
    ensure!(free.len() == REQUIRED_SLOTS, "capacity {:?}", s.capacity);
    compare("capacity", &free, &s.capacity)?;
    let expected: Vec<_> = forms(i, s)
        .into_iter()
        .map(|(fd, path, key)| (fd, path, s.nodes.get(key).cloned().ok_or(libc::ENOENT)))
        .collect();
    compare("provider form", &expected, &s.forms)?;
    let route = if i == 3 { "base" } else { "team" };
    compare(
        "scoped",
        &[
            (route.into(), Ok(obj(route))),
            (format!("{}/.", s.target), Err(libc::ELOOP)),
            (format!("./via/{}", s.target), Err(libc::ELOOP)),
        ],
        &s.scoped,
    )?;
    if i == 3 {
        let mut child = obj("team");
        let mut self_parent = None;
        ensure!(s.listing.is_empty(), "unexpected listing");
        for (index, (slot, n)) in s.outside.iter().enumerate() {
            ensure!(*slot == index, "outside parent {index} got slot {slot}");
            ensure!(
                n.object.0 == DIR
                    && n.object != obj("repo")
                    && n.object.3 == obj("team").3
                    && n.links > 0
                    && complete_mask(n.mask)
                    && (index != 0 || n == &s.nodes["fixture"])
                    && (child != n.object || index + 1 == s.outside.len()),
                "outside parent {index} {n:?}"
            );
            if child == n.object {
                self_parent = Some(n);
            }
            child = n.object;
        }
        ensure!(
            self_parent == Some(&s.nodes["slash"]),
            "outside parent {} missing self-parent",
            s.outside.len()
        );
    } else {
        ensure!(s.outside.is_empty(), "unexpected outside route");
        let mut listing = Vec::new();
        for (index, (slot, name)) in s.listing.iter().enumerate() {
            ensure!(*slot == index, "listing {index} got slot {slot}");
            listing.push(name.as_str());
        }
        ensure!(
            listing.len() == 4,
            "listing {} expected four entries",
            listing.len()
        );
        listing.sort();
        ensure!(
            listing == [".", "..", "base", "team"],
            "listing {listing:?}"
        );
    }
    let mut phases = vec![];
    if i >= 4 {
        let baseline = Access {
            held: s.nodes["team"].clone(),
            prefix: s.nodes["team"].clone(),
            sibling: s.nodes["control"].clone(),
            read: Ok(obj("team")),
            effective: [0, 0],
            direct: Ok(s.nodes["leaf"].clone()),
            alias: Ok(s.nodes["leaf"].clone()),
        };
        let mut restricted = baseline.clone();
        let mode = if i == 4 { 0o100 } else { 0o400 };
        restricted.held.mode = mode;
        restricted.prefix.mode = mode;
        if i == 4 {
            restricted.effective[0] = libc::EACCES;
            restricted.read = Err(libc::EACCES);
        } else {
            restricted.effective[1] = libc::EACCES;
            restricted.direct = Err(libc::EACCES);
            restricted.alias = Err(libc::EACCES);
        }
        phases.extend([baseline.clone(), restricted]);
        if restored {
            phases.push(baseline)
        }
    }
    compare("effective access", &phases, &s.access)
}

pub(super) fn verify(suite: &Suite, origin: Origin) -> Check<()> {
    ensure!(
        suite.cap == suite.soft.min(64)
            && suite.hard >= suite.soft
            && suite.final_limits == (suite.soft, suite.hard),
        "limits"
    );
    ensure!(suite.baseline == suite.final_slots, "outer inventory");
    let kind = match origin {
        Origin::Inert => Provenance::Modeled,
        Origin::DirectoryChild(_) => Provenance::Native,
        _ => bail!("wrong origin"),
    };
    let mut pending: BTreeSet<_> = CASES.iter().map(|c| c.0).collect();
    for r in &suite.rows {
        ensure!(pending.remove(r.id.as_str()), "extra or duplicate {}", r.id)
    }
    ensure!(pending.is_empty(), "missing cases {pending:?}");
    // Verify each case on its own before checking order or comparing invocations.
    for r in &suite.rows {
        let id = r.id.as_str();
        let i = CASES
            .iter()
            .position(|case| case.0 == id)
            .context("unknown case")?;
        let setup = &r.setup;
        if let Origin::DirectoryChild(parent) = origin {
            ensure!(
                setup.parent_pid == parent
                    && parent != 0
                    && setup.uid == unsafe { libc::geteuid() }
                    && setup.gid == unsafe { libc::getegid() },
                "{id} wrong directory child"
            );
        }
        prerequisites(i, &r.setup, suite.cap, true)
            .with_context(|| format!("{id} prerequisite"))?;
        ensure!(
            r.after == r.setup.before && r.removed && r.restored == suite.baseline,
            "{id} restoration"
        );
        let mut before = r.setup.before.clone();
        for fd in [r.setup.base, r.setup.root, r.setup.target, r.setup.provider] {
            before.remove(&fd);
        }
        ensure!(before == suite.baseline, "{id} caller inventory");
        check_trace(i, &expectations(i, &r.setup)?, &r.trace, &r.result)?;
    }
    let first = &suite.rows[0].setup;
    for (i, r) in suite.rows.iter().enumerate() {
        let id = CASES[i].0;
        let setup = &r.setup;
        ensure!(
            r.id == id
                && r.source == kind
                && r.status == Status::Complete
                && r.operand == operand(i, setup.target),
            "order, provenance or operand {id}"
        );
        ensure!(
            (
                setup.pid,
                setup.tid,
                setup.uid,
                setup.gid,
                setup.filesystem,
                setup.nodes.get("worktree")
            ) == (
                first.pid,
                first.tid,
                first.uid,
                first.gid,
                first.filesystem,
                first.nodes.get("worktree")
            ),
            "{id} mixed invocations"
        );
    }
    Ok(())
}

fn child() -> Suite {
    let saved = Census::limits().unwrap();
    let before = full();
    let census = Census::cap(saved, saved.rlim_cur.min(64)).unwrap();
    let mut rows = vec![];
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for (i, (id, _)) in CASES.into_iter().enumerate() {
            let effective = Census::limits().unwrap();
            assert_eq!(
                (effective.rlim_cur, effective.rlim_max),
                (census.limit as u64, saved.rlim_max)
            );
            let dir = tempfile::Builder::new()
                .permissions(Permissions::from_mode(0o700))
                .tempdir()
                .unwrap();
            let path = dir.path().to_owned();
            let row = std::panic::catch_unwind(|| measure(i, &path));
            TRACE.with_borrow_mut(|t| *t = None);
            let held_path = if i == 3 {
                path.join("outside")
            } else {
                path.join("repo/team")
            };
            let mode = fs::metadata(&held_path).map(|m| m.mode() & 0o777);
            let cleanup = dir.close();
            let removed = !path.try_exists().unwrap();
            let restored = full();
            before.restored(&restored).unwrap();
            cleanup.expect("remove directory fixture");
            assert!(removed, "{id} removal");
            if let Ok(m) = mode {
                assert_eq!(m, 0o700, "{id} mode restoration")
            }
            let Ok((setup, trace, result, after)) = row else {
                panic!("{id} setup or capture failed")
            };
            rows.push(Row {
                id: id.into(),
                source: Provenance::Native,
                status: Status::Complete,
                operand: operand(i, setup.target),
                setup,
                trace,
                result,
                after,
                removed,
                restored: slots(&restored),
            });
        }
    }));
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &saved) }, 0);
    let end = Census::limits().unwrap();
    let final_slots = full();
    before.restored(&final_slots).unwrap();
    if let Err(payload) = result {
        std::panic::resume_unwind(payload)
    }
    Suite {
        soft: saved.rlim_cur,
        hard: saved.rlim_max,
        cap: census.limit as u64,
        baseline: slots(&before),
        rows,
        final_slots: slots(&final_slots),
        final_limits: (end.rlim_cur, end.rlim_max),
    }
}

pub(in super::super) fn run() {
    assert_eq!(
        std::env::var("YINZ_REQUIRE_MANIFEST_PATH_FIXTURES").as_deref(),
        Ok("1")
    );
    let full = format!("{CASE_PREFIX}linux_opaque_directory_roster");
    let invocation = live(std::process::id());
    let Some(output) = child_process(&full, true) else {
        let preflight = Preflight::Directory(Box::new(child()));
        super::verify(
            live(unsafe { libc::getppid() } as u32),
            &preflight,
            &[],
            &[],
            true,
        )
        .expect("child directory evidence");
        eprint!("{}", encode(&preflight, &[], &[]).unwrap());
        return;
    };
    let report =
        receive(invocation, output.status.success(), &output.stderr).unwrap_or_else(|error| {
            let diagnostics = String::from_utf8_lossy(&output.stderr)
                .lines()
                .filter(|l| !l.starts_with(PREFIX))
                .collect::<Vec<_>>()
                .join("\n");
            panic!("{error:#} {diagnostics}")
        });
    eprint!("{report}");
}
pub(in super::super) fn controls() {
    mutations::run()
}

pub(in super::super) fn omissions(part: usize, parts: usize) {
    mutations::omissions(part, parts)
}

pub(in super::super) fn inventory_control() {
    let case = format!("{CASE_PREFIX}linux_opaque_controls_inventory");
    if let Some(output) = isolated_child(&case) {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("above-cap inventory checked"));
        return;
    }
    let limits = Census::limits().unwrap();
    if limits.rlim_cur <= 64 || !Path::new(PROVIDER).is_dir() {
        assert_ne!(
            std::env::var("YINZ_REQUIRE_MANIFEST_PATH_FIXTURES").as_deref(),
            Ok("1")
        );
        println!("above-cap inventory checked prerequisites unavailable");
        return;
    }
    let initial = full();
    let file = tempfile::tempfile().unwrap();
    let raw = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 64) };
    assert!(raw >= 64);
    let high = unsafe { OwnedFd::from_raw_fd(raw) };
    drop(file);
    let census = Census::cap(limits, 64).unwrap();
    let capped = Snapshot::take(&census);
    let baseline = full();
    let (fd, status) = baseline.flags[&raw];
    assert_eq!(
        unsafe { libc::fcntl(raw, libc::F_SETFD, fd ^ libc::FD_CLOEXEC) },
        0
    );
    capped.restored(&Snapshot::take(&census)).unwrap();
    assert!(baseline.restored(&full()).is_err());
    assert_eq!(unsafe { libc::fcntl(raw, libc::F_SETFD, fd) }, 0);
    assert_eq!(
        unsafe { libc::fcntl(raw, libc::F_SETFL, status ^ libc::O_NONBLOCK) },
        0
    );
    assert!(baseline.restored(&full()).is_err());
    assert_eq!(unsafe { libc::fcntl(raw, libc::F_SETFL, status) }, 0);
    baseline.restored(&full()).unwrap();
    drop(high);
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limits) }, 0);
    initial.restored(&full()).unwrap();
    println!("above-cap inventory checked");
}
