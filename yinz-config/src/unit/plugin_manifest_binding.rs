//! Stationary directory fixtures. Only the exact child tests change cwd or permissions.
#[cfg(target_os = "linux")]
use super::super::paths::binding::physical;
use super::super::paths::binding::{
    bind, Binding, Completion, Directory, Event, Gap, Initial, Mode, Operands, Pass, Probe,
    Refusal, Relation, Role, Source,
};
use super::*;
#[cfg(target_os = "linux")]
use nix::sched::{unshare, CloneFlags};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    Arc, Mutex,
};

#[cfg(target_os = "linux")]
const PRIVATE: Source = Source::PrivateCwd {
    proc_errno: libc::ENOENT,
};
#[cfg(target_os = "linux")]
const PRIMARY: Source = Source::Proc;
#[cfg(target_os = "macos")]
const PRIMARY: Source = Source::GetPath;

fn available(condition: bool, prerequisite: &str) -> bool {
    if !condition {
        eprintln!("binding fixture unavailable: {prerequisite}");
        assert_ne!(
            std::env::var("YINZ_REQUIRE_MANIFEST_PATH_FIXTURES").as_deref(),
            Ok("1")
        );
    }
    condition
}

// Probe prerequisites independently of the implementation. A portable run
// can report a missing route, but a strict run requires every route.
fn sources() -> Vec<Source> {
    #[cfg(target_os = "linux")]
    {
        let mut sources = Vec::new();
        let cwd = File::open(".").unwrap();
        let fd = cwd.as_raw_fd();
        let complete = audit::probe(cwd.as_fd(), c"", libc::AT_EMPTY_PATH, audit::DUAL)
            .is_ok_and(|st| st.stx_mask & 0x101 == 0x101 && audit::mount(&st).is_some());
        if !available(complete, "statx object and mount identity") {
            return sources;
        }
        if available(
            fs::read_link(format!("/proc/thread-self/fd/{fd}")).is_ok(),
            "calling thread procfs",
        ) {
            sources.push(PRIMARY);
        }
        let isolated = std::thread::spawn(|| unshare(CloneFlags::CLONE_FS).is_ok())
            .join()
            .unwrap();
        if available(isolated, "private cwd") {
            sources.push(PRIVATE);
        }
        sources
    }
    #[cfg(target_os = "macos")]
    vec![PRIMARY]
}

fn fixture(name: &str, test: impl FnOnce(Census, Vec<Source>)) {
    isolated(name, |census| {
        let routes = sources();
        if !routes.is_empty() {
            test(census, routes);
        }
    });
}

fn hook(f: impl Fn(Event<'_>) -> Result<(), i32> + Sync + 'static) -> Probe {
    Probe {
        hook: Some(Box::new(f)),
    }
}

#[derive(Default, Debug)]
struct Calls {
    // Record original operand calls separately from reads of the proc fd directory.
    names: Vec<CString>,
    opens: Vec<(CString, RawFd)>,
    identities: Vec<RawFd>,
    liveness: Vec<RawFd>,
    searches: Vec<RawFd>,
    paths: Vec<RawFd>,
    #[cfg(target_os = "linux")]
    proc_probes: usize,
    #[cfg(target_os = "linux")]
    links: Vec<RawFd>,
    #[cfg(target_os = "linux")]
    changes: Vec<RawFd>,
    #[cfg(target_os = "linux")]
    cwd: Vec<RawFd>,
}

impl Calls {
    fn trace(source: Source) -> (Probe, Arc<Mutex<Self>>) {
        #[cfg(target_os = "macos")]
        assert_eq!(source, PRIMARY);
        let calls = Arc::new(Mutex::new(Self::default()));
        let log = calls.clone();
        let caller = std::thread::current().id();
        let probe = hook(move |event| {
            let mut log = log.lock().unwrap();
            match event {
                Event::Native(Request { fd, call, .. }, result) => {
                    let fd = fd.as_raw_fd();
                    assert_eq!(std::thread::current().id(), caller);
                    match call {
                        Call::OpenAt { name, flags } => {
                            assert_eq!(fd, libc::AT_FDCWD);
                            let Ok(Reply::Directory(dir)) = result else {
                                panic!("{name:?} {result:?}")
                            };
                            let raw = dir.as_raw_fd();
                            assert!(rustix::io::fcntl_getfd(&*dir)
                                .unwrap()
                                .contains(rustix::io::FdFlags::CLOEXEC));
                            #[cfg(target_os = "linux")]
                            if name == c"/proc/thread-self/fd" {
                                assert_eq!(source, PRIMARY);
                                return Ok(());
                            }
                            assert_eq!(flags, SEARCH & !libc::O_NOFOLLOW);
                            log.opens.push((name.to_owned(), raw));
                        },
                        Call::StatAt { name, flags: 0 } if fd == libc::AT_FDCWD => {
                            log.names.push(name.to_owned())
                        },
                        Call::StatAt { name, flags: 0 } if name == c"." => log.searches.push(fd),
                        Call::Stat => log.identities.push(fd),
                        Call::Liveness => log.liveness.push(fd),
                        #[cfg(target_os = "macos")]
                        Call::Filesystem => {},
                        #[cfg(target_os = "linux")]
                        Call::ReadLink { name, .. } => {
                            log.links.push(name.to_str().unwrap().parse().unwrap())
                        },
                        _ => panic!("unexpected {call:?}"),
                    }
                },
                Event::Spelling(fd, _) => log.paths.push(fd),
                #[cfg(target_os = "linux")]
                Event::ProcOpen => {
                    log.proc_probes += 1;
                    if source == PRIVATE {
                        assert_eq!(log.proc_probes, 1);
                        return Err(libc::ENOENT);
                    }
                },
                #[cfg(target_os = "linux")]
                Event::Change(fd) => log.changes.push(fd),
                #[cfg(target_os = "linux")]
                Event::GetCwd(fd) => log.cwd.push(fd),
                #[cfg(target_os = "linux")]
                Event::Spawn | Event::Joining | Event::Isolate => assert_eq!(source, PRIVATE),
            }
            Ok(())
        });
        (probe, calls)
    }

    fn verify(&self, source: Source, operands: &Operands<'_>, held: &[RawFd]) {
        let names: Vec<_> = std::iter::once(operands.parent.clone())
            .chain(operands.pin.clone())
            .collect();
        assert_eq!(self.names, [names.clone(), names.clone()].concat());
        let mut fds = Vec::new();
        let mut opens = self.opens.iter();
        for (i, name) in names.iter().enumerate() {
            assert_eq!(opens.next(), Some(&(name.clone(), held[i])));
            let (fresh, fd) = opens.next().unwrap();
            assert_eq!(name, fresh);
            assert!(!held.contains(fd));
            fds.extend([held[i], *fd]);
        }
        for (i, name) in names.iter().enumerate() {
            let (fresh, fd) = opens.next().unwrap();
            assert_eq!(name, fresh);
            assert!(!held.contains(fd));
            fds.extend([held[i], *fd]);
        }
        assert_eq!(opens.next(), None);
        assert_eq!(self.identities, fds);
        assert_eq!(self.liveness, fds);
        assert_eq!(self.searches, fds);
        assert_eq!(self.paths, fds);
        #[cfg(target_os = "macos")]
        assert_eq!(source, PRIMARY);
        #[cfg(target_os = "linux")]
        if source == PRIVATE {
            assert_eq!(self.proc_probes, 1);
            assert!(self.links.is_empty());
            assert_eq!(self.changes, fds);
            assert_eq!(self.cwd, fds);
        } else {
            assert_eq!(self.proc_probes, 2);
            assert_eq!(self.links, fds);
            assert!(self.changes.is_empty() && self.cwd.is_empty());
        }
    }
}

#[derive(Debug)]
struct Witness {
    path: PathBuf,
    identity: Metadata,
}

impl Witness {
    fn new(path: &Path) -> Self {
        Self {
            path: path.canonicalize().unwrap(),
            identity: path_stat(path),
        }
    }

    fn directory(&self, dir: &Directory) {
        assert_eq!(dir.identity, Ok(NativeSelection::Complete(self.identity)));
        let (live, links) = dir.live.unwrap();
        assert_eq!(live.object(), self.identity.object());
        assert!(links > 0);
        self.named(dir.search.unwrap());
        assert_eq!(
            dir.spelling.as_deref().unwrap().as_os_str(),
            self.path.as_os_str()
        );
    }

    fn named(&self, actual: NativeSelection) {
        let expected = self.identity;
        #[cfg(target_os = "macos")]
        let expected = Metadata {
            attachment: NativeAttachment::Object,
            ..expected
        };
        assert_eq!(actual, NativeSelection::Complete(expected));
    }

    fn role(&self, role: &Role, fresh: &Self) {
        fresh.named(role.named.unwrap());
        self.directory(role.held.as_ref().unwrap());
        fresh.directory(role.fresh.as_ref().unwrap());
    }
}

fn verify_pass(pass: &Pass, base: &Witness, root: Option<&Witness>, relation: Option<Relation>) {
    base.role(&pass.parent, base);
    assert_eq!(pass.pin.is_some(), root.is_some());
    if let Some(root) = root {
        root.role(pass.pin.as_ref().unwrap(), root);
    }
    assert_eq!(pass.held_relation, relation);
    assert_eq!(pass.fresh_relation, relation);
}

fn exercise<'a>(
    census: &Census,
    source: Source,
    selected: &'a Path,
    pin: Option<&'a Path>,
    base: &Witness,
    root: Option<&Witness>,
    relation: Option<Relation>,
    change: impl FnOnce(),
) -> Completion<'a> {
    let baseline = census.inventory();
    let (probe, calls) = Calls::trace(source);
    let binding = probe
        .bind(selected, pin.map_or(Mode::Local, Mode::Git))
        .unwrap();
    let initial = binding.initial();
    assert_eq!(initial.source, source);
    let raw = selected.as_os_str().as_bytes();
    assert_eq!(initial.operands.selected.as_os_str().as_bytes(), raw);
    let leaf = raw.rsplit(|&b| b == b'/').next().unwrap();
    let dir = &raw[..raw.len() - leaf.len()];
    assert_eq!(
        initial.operands.parent.to_bytes(),
        if dir.is_empty() { b"." } else { dir }
    );
    assert_eq!(initial.operands.leaf.to_bytes(), leaf);
    assert_eq!(
        initial.operands.pin.as_ref().map(|p| p.to_bytes()),
        pin.map(|p| p.as_os_str().as_bytes())
    );
    verify_pass(&initial.pass, base, root, relation);
    let parent_fd = binding.parent().as_raw_fd();
    let root_fd = binding.root().as_raw_fd();
    let mut owners = vec![parent_fd];
    assert_eq!(held(binding.parent()), base.identity);
    if let Some(root) = root {
        assert_ne!(parent_fd, root_fd);
        assert_eq!(held(binding.root()), root.identity);
        owners.push(root_fd);
    } else {
        assert_eq!(parent_fd, root_fd);
    }
    assert_eq!(
        new_directories(&baseline, &census.inventory()).len(),
        owners.len()
    );
    change();
    let result = binding.complete();
    calls
        .lock()
        .unwrap()
        .verify(source, &result.initial.operands, &owners);
    census.restored(&baseline, &owners);
    result
}

fn stationary(
    census: &Census,
    source: Source,
    selected: &Path,
    pin: Option<&Path>,
    base: &Witness,
    root: Option<&Witness>,
    relation: Option<Relation>,
) {
    let done = exercise(census, source, selected, pin, base, root, relation, || {});
    verify_pass(&done.closing, base, root, relation);
    assert!(done.confirmed());
}

fn refused<'a>(result: Result<Binding<'a>, Refusal<'a>>) -> Box<Initial<'a>> {
    match result {
        Err(Refusal::Unproven(initial)) => initial,
        Err(other) => panic!("{other:?}"),
        Ok(_) => panic!("accepted unproven directories"),
    }
}

fn native_error<T: std::fmt::Debug>(result: &Result<T, Gap>, expected: i32) {
    assert!(
        matches!(result, Err(Gap::Native { errno, .. }) if *errno == expected),
        "{result:?}"
    );
}

#[test]
fn ordinary_operands() {
    for raw in [
        b"".as_slice(),
        b"/",
        b"//",
        b"trailing/",
        b"a//.",
        b"..",
        b".",
        b"a/..",
        b"a\0b/c",
        b"a/b\0c",
    ] {
        let path = Path::new(OsStr::from_bytes(raw));
        let Err(Refusal::Invalid {
            selected,
            mode: Mode::Local,
        }) = bind(path, Mode::Local)
        else {
            panic!("{raw:?}")
        };
        assert_eq!(selected.as_os_str().as_bytes(), raw);
    }
    for pin in ["", "pin\0"] {
        assert!(
            matches!(bind(Path::new("file"), Mode::Git(Path::new(pin))), Err(Refusal::Invalid { mode: Mode::Git(p), .. }) if p == Path::new(pin))
        );
    }
}

#[test]
fn ordinary_layouts() {
    fixture("binding::ordinary_layouts", |census, routes| {
        let t = Layout::new();
        let repo = t.dir.path().join("repo");
        let tools = repo.join("tools");
        let alias = t.dir.path().join("alias");
        symlink(&repo, &alias).unwrap();
        symlink("tools/detour", repo.join("link")).unwrap();
        symlink("../../branch", tools.join("plugin.kdl")).unwrap();
        let base = Witness::new(&tools);
        let root = Witness::new(&repo);
        let before = census.inventory();
        let unusual = repo.join(OsStr::from_bytes(b".//tools/./a\\b\xff"));
        let mut prefixed = std::ffi::OsString::from("/");
        prefixed.push(&alias);
        let prefixed = PathBuf::from(prefixed);
        let raw_pin = alias.join(".//");
        let suffix = repo.join("real (deleted)");
        fs::create_dir(&suffix).unwrap();
        for source in routes {
            for dir in ["/", "//"] {
                stationary(
                    &census,
                    source,
                    &Path::new(dir).join("missing.kdl"),
                    None,
                    &Witness::new(Path::new("/")),
                    None,
                    None,
                );
            }
            stationary(&census, source, &unusual, None, &base, None, None);
            stationary(
                &census,
                source,
                &suffix.join("missing"),
                None,
                &Witness::new(&suffix),
                None,
                None,
            );
            stationary(
                &census,
                source,
                &prefixed.join("plugin.kdl"),
                Some(&repo),
                &root,
                Some(&root),
                Some(Relation::Equal),
            );
            for selected in [tools.join("plugin.kdl"), repo.join("link/../missing")] {
                stationary(
                    &census,
                    source,
                    &selected,
                    Some(&raw_pin),
                    &base,
                    Some(&root),
                    Some(Relation::Descendant),
                );
            }
            #[cfg(target_os = "macos")]
            for (parent, pin) in [("/tmp", "/private/tmp"), ("/private/tmp", "/tmp")] {
                let tmp = Witness::new(Path::new("/private/tmp"));
                stationary(
                    &census,
                    source,
                    &Path::new(parent).join("plugin.kdl"),
                    Some(Path::new(pin)),
                    &tmp,
                    Some(&tmp),
                    Some(Relation::Equal),
                );
            }
        }
        let early = bind(&unusual, Mode::Git(&repo)).unwrap();
        let released = [early.parent().as_raw_fd(), early.root().as_raw_fd()];
        drop(early);
        census.restored(&before, &released);
        t.dir.close().unwrap();
    });
}

#[test]
fn ordinary_missing_and_outside() {
    fixture("binding::ordinary_missing_and_outside", |census, _| {
        let t = Layout::new();
        let repo = t.dir.path().join("repo");
        let sibling = t.dir.path().join("repo-other");
        fs::create_dir(&sibling).unwrap();
        let escape = repo.join("escape");
        let branch = t.dir.path().join("branch");
        symlink("../branch", &escape).unwrap();
        let before = census.inventory();
        // Darwin's held attachment belongs to the directory reached via the link.
        for (dir, target) in [(&sibling, &sibling), (&escape, &branch)] {
            let path = dir.join("plugin.kdl");
            let failure = refused(bind(&path, Mode::Git(&repo)));
            verify_pass(
                &failure.pass,
                &Witness::new(target),
                Some(&Witness::new(&repo)),
                Some(Relation::Outside),
            );
            census.restored(&before, &[]);
        }
        for (dir, errno) in [
            ("missing", libc::ENOENT),
            ("missing/..", libc::ENOENT),
            ("tools/plugin.py/.", libc::ENOTDIR),
        ] {
            let bad = repo.join(dir);
            let selected = bad.join("plugin.kdl");
            let good = repo.join("plugin.kdl");
            for (path, pin, is_pin) in [(&selected, &repo, false), (&good, &bad, true)] {
                let failure = refused(bind(path, Mode::Git(pin)));
                let parent = &failure.pass.parent;
                let root = failure.pass.pin.as_ref().unwrap();
                let (failed, other) = if is_pin {
                    (root, parent)
                } else {
                    (parent, root)
                };
                native_error(&failed.named, errno);
                native_error(&failed.held, errno);
                native_error(&failed.fresh, errno);
                let witness = Witness::new(&repo);
                witness.role(other, &witness);
                assert_eq!(failure.pass.fresh_relation, None);
                census.restored(&before, &[]);
            }
        }
        t.dir.close().unwrap();
    });
}

#[test]
fn ordinary_search_permissions() {
    fixture("binding::ordinary_search_permissions", |census, routes| {
        let t = Layout::new();
        let repo = t.dir.path().join("repo");
        let tools = repo.join("tools");
        let witness = Witness::new(&tools);
        let path = tools.join("plugin.kdl");
        let mut mode = RestrictedMode::new(t.tools.try_clone().unwrap(), 0o100);
        if available(
            File::open(&tools).is_err_and(|e| e.raw_os_error() == Some(libc::EACCES)),
            "search-only directory",
        ) {
            for source in routes {
                stationary(
                    &census,
                    source,
                    &path,
                    Some(&tools),
                    &witness,
                    Some(&witness),
                    Some(Relation::Equal),
                );
            }
        }
        mode.restore().unwrap();
        drop(mode);
        let mut mode = RestrictedMode::new(t.tools.try_clone().unwrap(), 0o600);
        let before = census.inventory();
        if available(
            fs::metadata(tools.join(".")).is_err_and(|e| e.raw_os_error() == Some(libc::EACCES)),
            "denied search",
        ) {
            let good = repo.join("plugin.kdl");
            for (selected, pin, is_pin) in [(&path, &repo, false), (&good, &tools, true)] {
                let failure = refused(bind(selected, Mode::Git(pin)));
                let role = if is_pin {
                    failure.pass.pin.as_ref().unwrap()
                } else {
                    &failure.pass.parent
                };
                for open in [&role.held, &role.fresh] {
                    match open {
                        Ok(dir) => native_error(&dir.search, libc::EACCES),
                        Err(_) => native_error(open, libc::EACCES),
                    }
                }
                census.restored(&before, &[]);
            }
        }
        mode.restore().unwrap();
        t.dir.close().unwrap();
    });
}

fn closing_hook(
    f: impl Fn(Event<'_>) -> Result<(), i32> + Sync + 'static,
) -> (Probe, Arc<AtomicBool>) {
    let closing = Arc::new(AtomicBool::new(false));
    let active = closing.clone();
    (
        hook(move |event| {
            if active.load(SeqCst) {
                f(event)
            } else {
                Ok(())
            }
        }),
        closing,
    )
}

#[test]
fn completion_native_failures() {
    fixture("binding::completion_native_failures", |census, _| {
        let t = Layout::new();
        let repo = t.dir.path().join("repo");
        let tools = repo.join("tools");
        let path = tools.join("plugin.kdl");
        let before = census.inventory();
        let base = Witness::new(&tools);
        let root = Witness::new(&repo);
        #[derive(Clone, Copy)]
        enum Perturbation {
            Lost,
            Detached,
            Identity,
            Attachment,
            Partial,
            Search,
        }
        use Perturbation::*;
        for is_pin in [false, true] {
            for fault in [Lost, Detached, Identity, Attachment, Partial, Search] {
                let target = if is_pin { 2 } else { 0 };
                let index = AtomicUsize::new(0);
                let (probe, closing) = closing_hook(move |event| {
                    let Event::Native(Request { fd, call, .. }, reply) = event else {
                        return Ok(());
                    };
                    let matches = match fault {
                        Lost => {
                            matches!(call, Call::OpenAt { flags, .. } if flags & libc::O_NOFOLLOW == 0)
                        },
                        Detached => call == Call::Liveness,
                        Identity => call == Call::Stat,
                        Search => {
                            matches!(call, Call::StatAt { .. }) && fd.as_raw_fd() != libc::AT_FDCWD
                        },
                        #[cfg(target_os = "linux")]
                        Attachment | Partial => call == Call::Stat,
                        #[cfg(target_os = "macos")]
                        Attachment | Partial => call == Call::Filesystem,
                    };
                    let slot = match fault {
                        Lost => usize::from(is_pin),
                        Identity | Attachment => target + 1,
                        _ => target,
                    };
                    if !matches || index.fetch_add(1, SeqCst) != slot {
                        return Ok(());
                    }
                    match (fault, reply.as_mut().unwrap()) {
                        (Lost, _) => return Err(libc::ENOENT),
                        (Search, _) => return Err(libc::EACCES),
                        (Detached, Reply::Liveness(_, n)) => *n = 0,
                        (Identity, Reply::Metadata(m)) => m.inode ^= 1,
                        #[cfg(target_os = "linux")]
                        (
                            Attachment,
                            Reply::Metadata(Metadata {
                                attachment: NativeAttachment::Mount { id, .. },
                                ..
                            }),
                        ) => *id ^= 1,
                        #[cfg(target_os = "linux")]
                        (Partial, Reply::Metadata(m)) => {
                            *reply = Ok(Reply::Partial(super::super::paths::native::PartialStatx {
                                mask: libc::STATX_TYPE | libc::STATX_INO,
                                file_type: Some(m.file_type),
                                device: m.device,
                                inode: Some(m.inode),
                                mount: None,
                            }))
                        },
                        #[cfg(target_os = "macos")]
                        (Attachment, Reply::Filesystem(Some(words))) => words[1] ^= 1,
                        #[cfg(target_os = "macos")]
                        (Partial, Reply::Filesystem(words)) => *words = None,
                        _ => unreachable!(),
                    }
                    Ok(())
                });
                let binding = probe.bind(&path, Mode::Git(&repo)).unwrap();
                closing.store(true, SeqCst);
                let done = binding.complete();
                assert!(!done.confirmed(), "{done:?}");
                verify_pass(
                    &done.initial.pass,
                    &base,
                    Some(&root),
                    Some(Relation::Descendant),
                );
                let parent = &done.closing.parent;
                let pin = done.closing.pin.as_ref().unwrap();
                let (changed, expected) = if is_pin {
                    base.role(parent, &base);
                    (pin, &root)
                } else {
                    root.role(pin, &root);
                    (parent, &base)
                };
                let held = changed.held.as_ref().unwrap();
                assert_eq!(done.closing.held_relation, Some(Relation::Descendant));
                match fault {
                    Lost => {
                        native_error(&changed.fresh, libc::ENOENT);
                        expected.directory(held);
                        assert_eq!(done.closing.fresh_relation, None);
                    },
                    Search => native_error(&held.search, libc::EACCES),
                    Detached => assert_eq!(held.live.unwrap().1, 0),
                    Identity | Attachment => {
                        let fresh = changed.fresh.as_ref().unwrap();
                        assert_eq!(held.spelling, fresh.spelling);
                        assert_ne!(held.identity, fresh.identity);
                        if matches!(fault, Attachment) {
                            assert_eq!(
                                held.identity.unwrap().metadata().unwrap().object(),
                                fresh.identity.unwrap().metadata().unwrap().object()
                            );
                        }
                    },
                    #[cfg(target_os = "linux")]
                    Partial => assert!(
                        matches!(held.identity,Ok(NativeSelection::Partial(p)) if p.mount.is_none() && p.inode==Some(expected.identity.inode))
                    ),
                    #[cfg(target_os = "macos")]
                    Partial => assert!(
                        matches!(held.identity,Err(Gap::Supplemental(EvidenceGap::MissingFilesystem,Some(m))) if m.object()==expected.identity.object())
                    ),
                }
                census.restored(&before, &[]);
            }
        }
        t.dir.close().unwrap();
    });
}

#[test]
fn completion_spelling_and_containment() {
    fixture(
        "binding::completion_spelling_and_containment",
        |census, _| {
            let t = Layout::new();
            let repo = t.dir.path().join("repo");
            let path = repo.join("tools/plugin.kdl");
            let root = Witness::new(&repo);
            let base = Witness::new(&repo.join("tools"));
            let branch = Witness::new(&t.dir.path().join("branch"));
            let other = Witness::new(&branch.path.join("tools"));
            let before = census.inventory();
            // Vary one spelling independently, or both halves of a still-contained
            // pair. Identity is unchanged throughout.
            for slot in 0..=4 {
                for missing in [true, false] {
                    let index = AtomicUsize::new(0);
                    let paths = [other.path.clone(), branch.path.clone()];
                    let (probe, closing) = closing_hook(move |event| {
                        if let Event::Spelling(_, value) = event {
                            let n = index.fetch_add(1, SeqCst);
                            if slot == n || slot == 4 {
                                *value = if missing {
                                    Err(Gap::Truncated)
                                } else {
                                    Ok(paths[n / 2].clone())
                                };
                            }
                        }
                        Ok(())
                    });
                    let binding = probe.bind(&path, Mode::Git(&repo)).unwrap();
                    closing.store(true, SeqCst);
                    let done = binding.complete();
                    assert!(!done.confirmed());
                    verify_pass(
                        &done.initial.pass,
                        &base,
                        Some(&root),
                        Some(Relation::Descendant),
                    );
                    let pass = &done.closing;
                    let changed = if missing {
                        None
                    } else if slot == 4 {
                        Some(Relation::Descendant)
                    } else {
                        Some(Relation::Outside)
                    };
                    for (n, relation) in [pass.held_relation, pass.fresh_relation]
                        .into_iter()
                        .enumerate()
                    {
                        assert_eq!(
                            relation,
                            if slot == 4 || n == slot % 2 {
                                changed
                            } else {
                                Some(Relation::Descendant)
                            }
                        );
                    }
                    for (i, role) in [&pass.parent, pass.pin.as_ref().unwrap()]
                        .into_iter()
                        .enumerate()
                    {
                        let expected = [&base, &root][i];
                        for (j, dir) in [&role.held, &role.fresh].into_iter().enumerate() {
                            let dir = dir.as_ref().unwrap();
                            if slot == 4 || slot == 2 * i + j {
                                assert_eq!(
                                    dir.identity,
                                    Ok(NativeSelection::Complete(expected.identity))
                                );
                                assert_eq!(
                                    dir.spelling,
                                    if missing {
                                        Err(Gap::Truncated)
                                    } else {
                                        Ok([&other, &branch][i].path.clone())
                                    }
                                );
                            } else {
                                expected.directory(dir);
                            }
                        }
                    }
                    census.restored(&before, &[]);
                }
            }
            t.dir.close().unwrap();
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn ordinary_private_cwd_errors() {
    isolated("binding::ordinary_private_cwd_errors", |census| {
        let private = sources().contains(&PRIVATE);
        let t = Layout::new();
        let repo = t.dir.path().join("repo");
        let path = repo.join("tools/plugin.kdl");
        let before = census.inventory();
        for cause in [
            Gap::Spawn(Some(libc::EAGAIN)),
            Gap::Isolate(libc::EPERM),
            Gap::ChangeDirectory(libc::EACCES),
            Gap::GetCwd(libc::ERANGE),
        ] {
            if !private && matches!(cause, Gap::ChangeDirectory(_) | Gap::GetCwd(_)) {
                continue;
            }
            let calls = Arc::new(Mutex::new((Vec::new(), Vec::new())));
            let log = calls.clone();
            let probe = hook(move |event| {
                let mut log = log.lock().unwrap();
                match (event, cause) {
                    (Event::ProcOpen, _) => return Err(libc::ENOENT),
                    (Event::Spawn, Gap::Spawn(Some(e))) | (Event::Isolate, Gap::Isolate(e)) => {
                        return Err(e)
                    },
                    (Event::Change(fd), cause) => {
                        log.0.push(fd);
                        if let Gap::ChangeDirectory(e) = cause
                            && log.0.len() == 3
                        {
                            return Err(e);
                        }
                    },
                    (Event::GetCwd(fd), cause) => {
                        log.1.push(fd);
                        if let Gap::GetCwd(e) = cause
                            && log.1.len() == 3
                        {
                            return Err(e);
                        }
                    },
                    _ => {},
                }
                Ok(())
            });
            let failed = refused(probe.bind(&path, Mode::Git(&repo)));
            assert_eq!(failed.source, PRIVATE);
            let pass = &failed.pass;
            let pin = pass.pin.as_ref().unwrap();
            let mut log = calls.lock().unwrap();
            assert_eq!(pin.held.as_ref().unwrap().spelling, Err(cause));
            if matches!(cause, Gap::Spawn(_) | Gap::Isolate(_)) {
                assert!(log.0.is_empty() && log.1.is_empty());
                for role in [&pass.parent, pin] {
                    assert_eq!(role.held.as_ref().unwrap().spelling, Err(cause));
                    assert_eq!(role.fresh.as_ref().unwrap().spelling, Err(cause));
                }
            } else {
                assert_eq!(log.0.len(), 4);
                if matches!(cause, Gap::ChangeDirectory(_)) {
                    log.0.remove(2);
                }
                assert_eq!(log.0, log.1);
                assert_eq!(pass.held_relation, None);
                assert_eq!(pass.fresh_relation, Some(Relation::Descendant));
            }
            census.restored(&before, &[]);
        }
        for raw in [
            b"".as_slice(),
            b"a",
            b"/a\0b",
            b"(unreachable)/dir",
            b"/a/../b",
            b"//",
        ] {
            assert_eq!(physical(raw), Err(Gap::Malformed));
        }
        t.dir.close().unwrap();
    });
}

#[cfg(target_os = "linux")]
#[test]
fn completion_source_loss() {
    fixture("binding::completion_source_loss", |census, routes| {
        let t = Layout::new();
        let repo = t.dir.path().join("repo");
        let path = repo.join("tools/plugin.kdl");
        let before = census.inventory();
        for source in routes {
            let proc_calls = AtomicUsize::new(0);
            let closing = Arc::new(AtomicBool::new(false));
            let active = closing.clone();
            let probe = hook(move |event| {
                match event {
                    Event::ProcOpen if source == PRIVATE => {
                        assert_eq!(proc_calls.fetch_add(1, SeqCst), 0);
                        return Err(libc::ENOENT);
                    },
                    Event::ProcOpen if active.load(SeqCst) => return Err(libc::ENOENT),
                    Event::Spawn => assert_eq!(source, PRIVATE),
                    Event::GetCwd(_) if active.load(SeqCst) => return Err(libc::EIO),
                    _ => {},
                }
                Ok(())
            });
            let binding = probe.bind(&path, Mode::Git(&repo)).unwrap();
            closing.store(true, SeqCst);
            let done = binding.complete();
            assert!(!done.confirmed());
            for role in [&done.closing.parent, done.closing.pin.as_ref().unwrap()] {
                for dir in [&role.held, &role.fresh] {
                    let spelling = &dir.as_ref().unwrap().spelling;
                    if source == PRIVATE {
                        assert_eq!(spelling, &Err(Gap::GetCwd(libc::EIO)))
                    } else {
                        native_error(spelling, libc::ENOENT)
                    }
                }
            }
            census.restored(&before, &[]);
        }
        t.dir.close().unwrap();
    });
}

struct RestoreCwd(File);

impl Drop for RestoreCwd {
    fn drop(&mut self) {
        nix::unistd::fchdir(&self.0).unwrap();
    }
}

#[test]
fn live_cwd() {
    fixture("binding::live_cwd", |census, routes| {
        let t = Layout::new();
        let before = census.inventory();
        let restore = RestoreCwd(File::open(".").unwrap());
        let repo = Witness::new(&t.dir.path().join("repo"));
        let tools = Witness::new(&repo.path.join("tools"));
        let branch = Witness::new(&t.dir.path().join("branch"));
        let other = Witness::new(&branch.path.join("tools"));
        assert_ne!(repo.identity, branch.identity);
        assert_ne!(tools.identity, other.identity);
        let nested = Path::new("tools//./plugin.kdl");
        let absolute = repo.path.join(nested);
        let dot = Path::new(".");
        for source in routes {
            for (selected, pin) in [
                (Path::new("plugin.kdl"), None),
                (nested, None),
                (nested, Some(dot)),
                (nested, Some(repo.path.as_path())),
                (absolute.as_path(), Some(dot)),
                (absolute.as_path(), Some(repo.path.as_path())),
            ] {
                std::env::set_current_dir(&repo.path).unwrap();
                let bare = selected == Path::new("plugin.kdl");
                let base = if bare { &repo } else { &tools };
                let moved = if bare {
                    &branch
                } else if selected.is_relative() {
                    &other
                } else {
                    base
                };
                let relation = pin.map(|_| Relation::Descendant);
                let done = exercise(
                    &census,
                    source,
                    selected,
                    pin,
                    base,
                    pin.map(|_| &repo),
                    relation,
                    || {
                        std::env::set_current_dir(&branch.path).unwrap();
                    },
                );
                let pass = &done.closing;
                assert_eq!(path_stat("."), branch.identity);
                base.role(&pass.parent, moved);
                assert_eq!(pass.held_relation, relation);
                if let Some(pin) = pin {
                    repo.role(
                        pass.pin.as_ref().unwrap(),
                        if pin.is_relative() { &branch } else { &repo },
                    );
                    assert_eq!(
                        pass.fresh_relation,
                        Some(if selected.is_relative() == pin.is_relative() {
                            Relation::Descendant
                        } else {
                            Relation::Outside
                        })
                    );
                } else {
                    assert!(pass.pin.is_none() && pass.fresh_relation.is_none());
                }
                assert_eq!(
                    done.confirmed(),
                    selected.is_absolute() && pin.is_some_and(Path::is_absolute)
                );
            }
        }
        drop(restore);
        census.restored(&before, &[]);
        t.dir.close().unwrap();
    });
}

#[cfg(target_os = "linux")]
fn private_isolation(census: &Census, repo: &Witness, tools: &Witness) {
    use yinz_test_support::{default_timeout, Watched};
    let before = census.inventory();
    let gate = Watched::new(0);
    let state = gate.clone();
    let caller = repo.identity;
    let worker = tools.identity;
    let probe = hook(move |event| {
        match event {
            Event::ProcOpen => return Err(libc::ENOENT),
            Event::GetCwd(_) if *state.lock() == 0 => {
                assert_eq!(path_stat("."), worker);
                *state.lock() = 1;
                state.wait_until("caller sampled cwd", default_timeout(), |s| {
                    (*s == 2).then_some(())
                });
            },
            Event::Joining if *state.lock() != 2 => {
                state.wait_until("worker entered tools", default_timeout(), |s| {
                    (*s == 1).then_some(())
                });
                let actual = path_stat(".");
                *state.lock() = 2;
                assert_eq!(actual, caller);
            },
            _ => {},
        }
        Ok(())
    });
    let binding = probe
        .bind(Path::new("tools/plugin.kdl"), Mode::Git(Path::new(".")))
        .unwrap();
    assert!(binding.complete().confirmed());
    assert_eq!(*gate.lock(), 2);
    assert_eq!(path_stat("."), caller);
    census.restored(&before, &[]);
}

fn restricted_matrix(census: &Census, control: &Path, ancestor: File) {
    let baseline = census.inventory();
    let repo = Witness::new(Path::new("."));
    let tools = Witness::new(Path::new("tools"));
    let detour = Witness::new(Path::new("tools/detour"));
    let accessible = Witness::new(control);
    let before = || {
        for w in [&repo, &tools, &detour, &accessible] {
            assert_eq!(path_stat(&w.path), w.identity);
        }
    };
    before();
    let routes = sources();
    if routes.is_empty() {
        return;
    }
    let mut guard = RestrictedMode::new(ancestor, 0o600);
    let denied = |path: &Path| {
        let name = cstr(path.as_os_str().as_bytes());
        open_at(nix::fcntl::AT_FDCWD, &name, SEARCH).is_err_and(|e| e == libc::EACCES)
    };
    if !available(denied(&repo.path), "effective absolute search denial") {
        guard.restore().unwrap();
        return;
    }
    let controls = || {
        for w in [&repo, &tools, &detour] {
            assert!(denied(&w.path));
            assert_eq!(
                fs::metadata(&w.path).unwrap_err().raw_os_error(),
                Some(libc::EACCES)
            );
        }
        for (name, w) in [
            (".", &repo),
            ("tools//./", &tools),
            ("tools/detour", &detour),
            ("link/..", &tools),
        ] {
            let fd = open_at(nix::fcntl::AT_FDCWD, &cstr(name), SEARCH).unwrap();
            assert_eq!(held(&fd), w.identity);
        }
        assert_eq!(path_stat(control), accessible.identity);
        assert_eq!(
            fs::metadata("missing/..").unwrap_err().raw_os_error(),
            Some(libc::ENOENT)
        );
    };
    controls();
    let dot = Path::new(".");
    let relative = Path::new("tools//./plugin.kdl");
    let absolute = tools.path.join("plugin.kdl");
    for source in routes {
        #[cfg(target_os = "linux")]
        if source == PRIVATE {
            private_isolation(census, &repo, &tools);
        }
        for (path, pin, base, root, relation) in [
            ("plugin.kdl", None, &repo, None, None),
            ("tools//./plugin.kdl", None, &tools, None, None),
            (
                "plugin.kdl",
                Some(dot),
                &repo,
                Some(&repo),
                Some(Relation::Equal),
            ),
            (
                "tools//./plugin.kdl",
                Some(dot),
                &tools,
                Some(&repo),
                Some(Relation::Descendant),
            ),
            (
                "tools/detour/plugin.kdl",
                Some(Path::new("tools")),
                &detour,
                Some(&tools),
                Some(Relation::Descendant),
            ),
            (
                "link/../plugin.kdl",
                Some(dot),
                &tools,
                Some(&repo),
                Some(Relation::Descendant),
            ),
        ] {
            stationary(census, source, Path::new(path), pin, base, root, relation);
            assert_eq!(path_stat("."), repo.identity);
        }
        stationary(
            census,
            source,
            &control.join("plugin.kdl"),
            None,
            &accessible,
            None,
            None,
        );
        controls();
    }
    for (selected, pin, errno) in [
        (absolute.as_path(), dot, libc::EACCES),
        (relative, repo.path.as_path(), libc::EACCES),
        (Path::new("missing/../plugin.kdl"), dot, libc::ENOENT),
    ] {
        let failed = refused(bind(selected, Mode::Git(pin)));
        let pass = failed.pass;
        let root = pass.pin.as_ref().unwrap();
        let role = if pin.is_absolute() {
            tools.role(&pass.parent, &tools);
            root
        } else {
            repo.role(root, &repo);
            &pass.parent
        };
        native_error(&role.named, errno);
        native_error(&role.held, errno);
        native_error(&role.fresh, errno);
        assert!(pass.fresh_relation.is_none());
    }
    let (probe, closing) = closing_hook(|event| {
        if let Event::Spelling(_, spelling) = event {
            *spelling = Err(Gap::Malformed);
        }
        Ok(())
    });
    let binding = probe.bind(relative, Mode::Git(dot)).unwrap();
    closing.store(true, SeqCst);
    let done = binding.complete();
    assert!(!done.confirmed());
    assert_eq!(
        done.closing.parent.fresh.unwrap().spelling,
        Err(Gap::Malformed)
    );
    controls();
    guard.restore().unwrap();
    before();
    census.restored(&baseline, &[]);
}

#[test]
fn restricted_cwd() {
    const NAME: &str = "plugin_manifest::path_tests::binding::restricted_cwd";
    const CONTROL: &str = "YINZ_BINDING_CONTROL";
    const OWNER: &str = "YINZ_BINDING_ANCESTOR";
    let key = |file: &File| {
        let st = file.metadata().unwrap();
        assert_eq!(st.uid(), nix::unistd::geteuid().as_raw());
        format!("{}:{}", st.dev(), st.ino())
    };
    if std::env::var(CENSUS_MARKER).as_deref() == Ok(NAME) {
        let census = Census::capped();
        let before = census.inventory();
        let ancestor = File::open("..").unwrap();
        assert_eq!(std::env::var(OWNER).unwrap(), key(&ancestor));
        let control = PathBuf::from(std::env::var_os(CONTROL).unwrap());
        restricted_matrix(&census, &control, ancestor);
        census.restored(&before, &[]);
        println!("completed descriptor census for {NAME}");
        return;
    }
    let t = Layout::new();
    let control = tempfile::tempdir().unwrap();
    let repo = t.dir.path().join("repo");
    symlink("tools/detour", repo.join("link")).unwrap();
    // Retain an independent restoration fd in the parent even if the child aborts.
    let file = File::open(t.dir.path()).unwrap();
    let mut restore = RestrictedMode {
        saved: Some(file.metadata().unwrap().permissions()),
        file,
    };
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME, "--nocapture"])
        .env(CENSUS_MARKER, NAME)
        .env(OWNER, key(&restore.file))
        .env(CONTROL, control.path())
        .current_dir(&repo)
        .output()
        .unwrap();
    restore.restore().unwrap();
    assert_eq!(path_stat(&repo), held(&t.repo));
    t.dir.close().unwrap();
    control.close().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success()
            && stdout.contains(&format!("completed descriptor census for {NAME}")),
        "{NAME} child status {}\n{stdout}\n{stderr}",
        output.status
    );
    print!("{stdout}");
    eprint!("{stderr}");
}

#[test]
fn ordinary_initial_disagreement() {
    fixture("binding::ordinary_initial_disagreement", |census, _| {
        let t = Layout::new();
        let repo = t.dir.path().join("repo");
        let tools = repo.join("tools");
        let selected = tools.join("plugin.kdl");
        let root = Witness::new(&repo);
        let base = Witness::new(&tools);
        let baseline = census.inventory();
        // The same spelling for two different objects cannot prove equality.
        // Nor can matching objects rescue contradictory spelling observations.
        for both in [false, true] {
            let index = AtomicUsize::new(0);
            let spelling = root.path.clone();
            let probe = hook(move |event| {
                if let Event::Spelling(_, path) = event {
                    let slot = index.fetch_add(1, SeqCst);
                    if slot == 1 || (both && slot == 0) {
                        *path = Ok(spelling.clone());
                    }
                }
                Ok(())
            });
            let failed = refused(probe.bind(&selected, Mode::Git(&repo)));
            let pass = failed.pass;
            assert_eq!(pass.fresh_relation, Some(Relation::Equal));
            assert_eq!(
                pass.held_relation,
                Some(if both {
                    Relation::Equal
                } else {
                    Relation::Descendant
                })
            );
            root.role(pass.pin.as_ref().unwrap(), &root);
            for dir in [pass.parent.held, pass.parent.fresh] {
                assert_eq!(
                    dir.unwrap().identity,
                    Ok(NativeSelection::Complete(base.identity))
                );
            }
            census.restored(&baseline, &[]);
        }

        let probe = hook(|event| {
            if let Event::Native(
                Request {
                    fd,
                    call: Call::StatAt { .. },
                    ..
                },
                Ok(Reply::Metadata(m)),
            ) = event
                && fd.as_raw_fd() == libc::AT_FDCWD
            {
                m.inode ^= 1;
            }
            Ok(())
        });
        let failed = refused(probe.bind(&selected, Mode::Git(&repo)));
        for (role, witness) in [
            (&failed.pass.parent, &base),
            (failed.pass.pin.as_ref().unwrap(), &root),
        ] {
            assert_eq!(
                role.named.unwrap().metadata().unwrap().inode,
                witness.identity.inode ^ 1
            );
            witness.directory(role.held.as_ref().unwrap());
            witness.directory(role.fresh.as_ref().unwrap());
        }
        census.restored(&baseline, &[]);
        t.dir.close().unwrap();
    });
}

#[cfg(target_os = "linux")]
#[test]
fn ordinary_proc_thread_table() {
    fixture("binding::ordinary_proc_thread_table", |census, routes| {
        if !routes.contains(&PRIMARY) {
            return;
        }
        let t = Layout::new();
        let repo = Witness::new(&t.dir.path().join("repo"));
        let tools = Witness::new(&repo.path.join("tools"));
        let branch = Witness::new(&t.dir.path().join("branch"));
        let other = Witness::new(&branch.path.join("tools"));
        let selected = other.path.join("plugin.kdl");
        let before = census.inventory();
        // Reserve the next held/fresh parent and pin slots in the leader's
        // table. Its paths would put either selection under repo.
        let controls = [&t.tools, &t.tools, &t.repo, &t.repo].map(|f| f.try_clone().unwrap());
        let slots = controls.each_ref().map(AsRawFd::as_raw_fd);
        let leader = census.inventory();
        let census = std::thread::spawn(move || {
            // Detach only this thread's descriptor table.
            if !available(unshare(CloneFlags::CLONE_FILES).is_ok(), "private fd table") {
                return census;
            }
            for (fd, expected) in slots.into_iter().zip([&tools, &tools, &repo, &repo]) {
                // unshare gave us a separate copy of each owned control. The
                // original File stays live in the leader.
                nix::unistd::close(fd).unwrap();
                assert_eq!(
                    fs::read_link(format!("/proc/self/fd/{fd}")).unwrap(),
                    expected.path
                );
            }
            let baseline = census.inventory();
            let (probe, calls) = Calls::trace(PRIMARY);
            let failed = refused(probe.bind(&selected, Mode::Git(&repo.path)));
            assert_eq!(failed.source, PRIMARY);
            assert_eq!(calls.lock().unwrap().links, slots);
            verify_pass(&failed.pass, &other, Some(&repo), Some(Relation::Outside));
            census.restored(&baseline, &slots);
            stationary(
                &census,
                PRIMARY,
                &selected,
                Some(&branch.path),
                &other,
                Some(&branch),
                Some(Relation::Descendant),
            );
            census
        })
        .join()
        .unwrap();
        census.restored(&leader, &[]);
        drop(controls);
        census.restored(&before, &slots);
        t.dir.close().unwrap();
    });
}

#[cfg(target_os = "linux")]
#[test]
fn ordinary_proc_spelling_errors() {
    fixture(
        "binding::ordinary_proc_spelling_errors",
        |census, routes| {
            if !routes.contains(&PRIMARY) {
                return;
            }
            let t = Layout::new();
            let repo = t.dir.path().join("repo");
            let selected = repo.join("tools/plugin.kdl");
            let root = Witness::new(&repo);
            let baseline = census.inventory();
            for truncated in [false, true] {
                let first = AtomicBool::new(true);
                let probe = hook(move |event| {
                    match event {
                        Event::Native(
                            Request {
                                call: Call::ReadLink { capacity, .. },
                                ..
                            },
                            Ok(Reply::Link(link)),
                        ) if first.swap(false, SeqCst) => {
                            let mut bytes = link.as_bytes().to_vec();
                            if truncated {
                                bytes.resize(capacity, b'x');
                            } else {
                                bytes.remove(0);
                            }
                            link.0 = Arc::new(bytes);
                        },
                        Event::Spawn => {
                            panic!("switched spelling sources after a malformed result")
                        },
                        _ => {},
                    }
                    Ok(())
                });
                let failed = refused(probe.bind(&selected, Mode::Git(&repo)));
                assert_eq!(failed.source, PRIMARY);
                let pass = failed.pass;
                assert_eq!(
                    pass.parent.held.unwrap().spelling,
                    Err(if truncated {
                        Gap::Truncated
                    } else {
                        Gap::Malformed
                    })
                );
                assert_eq!(pass.held_relation, None);
                assert_eq!(pass.fresh_relation, Some(Relation::Descendant));
                root.role(pass.pin.as_ref().unwrap(), &root);
                census.restored(&baseline, &[]);
            }
            t.dir.close().unwrap();
        },
    );
}
