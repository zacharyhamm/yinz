//! Invocation-local evidence for the linked public path. Independent probes
//! use libc directly, outside the validator's payment and dispatch hooks.
use super::super::{
    paths::{
        native,
        validation::{copy_name_fixture, Native},
    },
    validate_manifest_path, AbsenceCheck, LinkComparison, ManifestAbsenceProof,
    ManifestAbsenceUncertainty as Uncertainty, ManifestNativeMiss, ManifestOriginalRoute,
    ManifestPathAbsence as Absence, ManifestPathOrigin as Origin, ManifestPathValidation,
};
use super::*;
use std::{collections::HashSet, ops::Range, sync::Arc};

#[derive(Clone, Copy, Debug)]
enum Edit {
    Prefix,
    Short,
    Text,
    Inode,
    Kind,
    Attachment,
    Error(i32),
    MissError(i32),
    MissPresent(Metadata),
    #[cfg(target_os = "linux")]
    Gap,
    #[cfg(target_os = "linux")]
    Mixed,
    #[cfg(target_os = "linux")]
    Open(i32),
}

#[derive(Default, Clone, Copy)]
struct Control {
    change: Option<(usize, Edit)>,
    order: bool,
    fallback: Option<i32>,
}

#[derive(Debug, PartialEq, Eq, Clone)]
enum ResultAt {
    NameMax(super::super::ManifestNameLimit),
    Liveness(Metadata, libc::nlink_t),
    Tuple(Metadata),
    Open(usize, RawFd, Metadata),
    Bytes(Vec<u8>),
    Error(i32),
    #[cfg(target_os = "macos")]
    Words([i32; 2]),
    #[cfg(target_os = "linux")]
    Partial,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Bill {
    site: Site,
    cost: usize,
    paid: bool,
    request: Option<RequestRecord>,
    parent: Option<Metadata>,
    native: Option<NativeOperation>,
    raw: Option<ResultAt>,
    delivered: Option<ResultAt>,
    compared: bool,
    copied: Option<usize>,
    boundary: bool,
    syscall: Option<(i32, Option<i32>)>,
    cursor: Option<usize>,
    owners: usize,
}
impl Bill {
    fn at(&self, stage: ValidationStage, side: ValidationSide, op: Op) -> bool {
        (self.site.stage, self.site.side, self.site.operation) == (stage, side, op)
    }
    fn fd(&self) -> RawFd {
        self.request.as_ref().unwrap().fd
    }
    fn opened(&self) -> RawFd {
        let Some(ResultAt::Open(_, fd, _)) = self.raw else {
            panic!("{self:?}")
        };
        fd
    }
    fn tuple(&self) -> Metadata {
        let Some(ResultAt::Tuple(m)) = self.raw else {
            panic!("{self:?}")
        };
        m
    }
    // Derive prices from real operands and compared lengths. No production
    // helper, remaining counter or reported total participates in this sum.
    fn units(&self) -> usize {
        let s = &self.site;
        if s.operation == Op::DeclarationBytes {
            return 10;
        }
        // Ordered recovery uses short jump, nested and team entries.
        if s.operation == Op::MatchEntry {
            return 4;
        }
        if s.operation == Op::CopyRecoveredSite {
            return 2;
        }
        if let Some(len) = self.copied {
            return len.div_ceil(64);
        }
        if let Some(r) = &self.request {
            return match &r.call {
                CallRecord::OpenAt(..) => 2,
                #[cfg(target_os = "linux")]
                CallRecord::Qualify(_) => 2,
                CallRecord::ReadLink(_, capacity) => 1 + capacity.div_ceil(64),
                CallRecord::StatAt(_, _)
                    if s.operation == Op::EntryNamedStat && s.original.is_some() =>
                {
                    2
                },
                _ => 1,
            };
        }
        if let Some(target) = &s.expected_target {
            return target.as_bytes().len().div_ceil(64);
        }
        if s.operation == Op::PushTarget {
            let bytes = s.observed_target.as_ref().unwrap().as_bytes();
            return 1 + bytes.chunks(64).count() * if s.stage == Initial { 5 } else { 6 };
        }
        1
    }
}

struct Log {
    census: Census,
    baseline: Inventory,
    live: BTreeMap<RawFd, (usize, Metadata)>,
    acquired: usize,
    released: Vec<(usize, usize)>,
    closing: Option<(RawFd, usize)>,
    stream: Option<RawFd>,
    transfers: usize,
    closed: usize,
    peak: usize,
    base: RawFd,
    root: RawFd,
    path: CString,
    names: HashSet<Vec<u8>>,
    script: Control,
    expected_edit: Option<Box<Bill>>,
    edits: usize,
    bills: Vec<Bill>,
}
thread_local! {
    static LOG: RefCell<Option<Log>> = const { RefCell::new(None) };
}
fn with<T>(f: impl FnOnce(&mut Log) -> T) -> Option<T> {
    LOG.with_borrow_mut(|l| l.as_mut().map(f))
}
impl Log {
    fn inventory(&self) {
        let mut expected = self.baseline.clone();
        for (&fd, &(_, m)) in &self.live {
            assert!(expected.insert(fd, m).is_none());
        }
        assert_eq!(self.census.inventory(), expected);
    }
    fn acquire(&mut self, fd: RawFd, kind: libc::mode_t) -> ResultAt {
        let m = held(fd);
        assert_eq!(m.file_type, kind);
        assert_eq!(unsafe { libc::fcntl(fd, libc::F_GETFD) }, libc::FD_CLOEXEC);
        self.acquired += 1;
        assert!(self.live.insert(fd, (self.acquired, m)).is_none());
        self.inventory();
        assert!(self.live.len() <= 3);
        if self.live.len() > self.peak {
            self.peak = self.live.len();
            let probes: Vec<_> = (0..CALLER_HEADROOM)
                .map(|_| File::open(".").unwrap())
                .collect();
            assert_eq!(
                self.census.inventory().len(),
                self.baseline.len() + self.peak + 8
            );
            drop(probes);
            self.inventory();
        }
        ResultAt::Open(self.acquired, fd, m)
    }
    fn edit(&self) -> Option<Edit> {
        self.script
            .change
            .filter(|(at, _)| *at + 1 == self.bills.len())
            .map(|(_, e)| e)
    }
    fn last(&mut self) -> &mut Bill {
        let b = self.bills.last_mut().unwrap();
        assert!(b.paid);
        b
    }
    fn check(&self, s: &Site, r: Request<'_>) {
        assert!(r.fd == self.base || r.fd == self.root || self.live.contains_key(&r.fd));
        let whole = |n: &CStr| assert_eq!((r.fd, n), (self.base, self.path.as_c_str()));
        let single = |n: &CStr| {
            assert!(self.names.contains(n.to_bytes()), "unexpected {n:?} at {s}");
            assert_eq!(Some(n), self.bills.last().unwrap().site.name.as_deref());
        };
        match r.call {
            Call::StatAt { name, flags: 0 } => whole(name),
            #[cfg(target_os = "linux")]
            Call::Fallback(name) | Call::Qualify(name) => whole(name),
            #[cfg(target_os = "linux")]
            Call::FilesystemType => panic!("private probe in ordinary proof"),
            Call::StatAt { name, flags } => {
                assert_eq!(flags, NOFOLLOW);
                single(name);
            },
            Call::ReadLink { name, .. } => single(name),
            Call::Scoped(n) => {
                assert_eq!(s.side, Rooted);
                single(n);
            },
            Call::OpenAt { name, flags } => match s.operation {
                Op::ReadableOpen => assert_eq!(
                    (name, flags),
                    (
                        c".",
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW
                    )
                ),
                Op::RestartOpen => assert_eq!((name, flags), (c"/", SEARCH)),
                Op::ParentSearchOpen => assert_eq!((name, flags), (c"..", SEARCH)),
                Op::ForwardSearchOpen => {
                    assert_eq!(flags, SEARCH);
                    single(name);
                },
                _ => panic!("{s}"),
            },
            Call::NameMax | Call::Liveness => {
                assert_eq!(held(r.fd), s.from.or(s.expected).unwrap())
            },
            Call::Stat => match s.operation {
                Op::BaseHeldStat => assert_eq!(r.fd, self.base),
                Op::RootHeldStat => assert_eq!(r.fd, self.root),
                _ => assert_eq!(self.bills[self.bills.len() - 2].opened(), r.fd),
            },
            #[cfg(target_os = "macos")]
            Call::Filesystem => assert_eq!(self.bills[self.bills.len() - 2].fd(), r.fd),
        }
    }
    fn observe(&mut self, result: &NativeResult) -> ResultAt {
        match result {
            Ok(Reply::Directory(fd)) => self.acquire(fd.as_raw_fd(), libc::S_IFDIR),
            #[cfg(target_os = "linux")]
            Ok(Reply::Qualified(fd)) => self.acquire(fd.as_raw_fd(), libc::S_IFREG),
            Ok(Reply::Metadata(m)) => ResultAt::Tuple(*m),
            Ok(Reply::NameMax(limit)) => ResultAt::NameMax(*limit),
            Ok(Reply::Liveness(m, n)) => ResultAt::Liveness(*m, *n),
            Ok(Reply::Link(t)) => ResultAt::Bytes(t.as_bytes().to_vec()),
            Err(e) => ResultAt::Error(*e),
            #[cfg(target_os = "macos")]
            Ok(Reply::Filesystem(words)) => ResultAt::Words(words.unwrap()),
            #[cfg(target_os = "linux")]
            Ok(Reply::Partial(_)) => ResultAt::Partial,
            #[cfg(target_os = "linux")]
            Ok(Reply::FilesystemType(_)) => unreachable!(),
        }
    }
}

pub(in super::super) fn payment(s: &Site, cost: usize, paid: bool) {
    #[cfg(target_os = "linux")]
    super::roster::directory::payment(s, cost, paid);
    with(|l| {
        if s.stage == Closing && s.operation == Op::WholeStat {
            assert!(l.live.is_empty());
        }
        assert!(l.bills.last().is_none_or(|b| b.paid));
        let mut site = s.clone();
        if matches!(s.side, Original | Rooted)
            && !matches!(s.operation, Op::TargetComponent | Op::Resume)
            && let Some(position) = &s.original
            && matches!(position.component.origin(), Origin::Link(_))
        {
            // Only the recorder and a final public refusal need an owned
            // diagnostic. Working sites must still share the component.
            assert!(s.name.is_none());
            site.name = Some(position.component.as_c_str().to_owned());
        }
        l.bills.push(Bill {
            site,
            cost,
            paid,
            request: None,
            parent: None,
            native: None,
            raw: None,
            delivered: None,
            compared: false,
            copied: None,
            boundary: false,
            syscall: None,
            cursor: None,
            owners: l.live.len(),
        });
    });
}
pub(in super::super) fn copied_name(name: &CStr) {
    with(|l| {
        let b = l.last();
        assert!(matches!(
            b.site.operation,
            Op::CopyEndpointName | Op::CopyScopedName
        ));
        assert_eq!(b.site.name.as_deref(), Some(name));
        assert!(b.copied.replace(name.to_bytes().len()).is_none());
    });
}
pub(in super::super) fn comparison(s: &Site) {
    #[cfg(target_os = "linux")]
    super::roster::directory::comparison(s);
    with(|l| {
        let b = l.last();
        assert_eq!(s.operation, b.site.operation);
        assert!(!b.compared);
        b.compared = true;
    });
}
pub(in super::super) fn adopted(fd: RawFd) {
    #[cfg(target_os = "linux")]
    super::roster::directory::adopted(fd);
    with(|l| {
        assert!(l.live.contains_key(&fd));
        assert_eq!(l.stream.replace(fd), None);
        l.transfers += 1;
    });
}
pub(in super::super) fn closing(fd: RawFd, before: bool) {
    #[cfg(target_os = "linux")]
    super::roster::directory::closing(fd, before);
    #[cfg(target_os = "linux")]
    super::opaque::closing(fd, false, before);
    with(|l| {
        if before {
            let (id, tuple) = l.live[&fd];
            assert_eq!(held(fd), tuple);
            assert!(l.closing.replace((fd, id)).is_none());
        } else {
            assert_eq!(unsafe { libc::fcntl(fd, libc::F_GETFD) }, -1);
            assert_eq!(errno(), libc::EBADF);
            let (id, _) = l.live.remove(&fd).unwrap();
            assert_eq!(l.closing.take(), Some((fd, id)));
            l.released.push((id, l.bills.len()));
            if l.stream == Some(fd) {
                l.stream = None;
                l.closed += 1;
            }
        }
        l.inventory();
    });
}
pub(in super::super) fn read(s: &Site) -> Option<Result<Option<CString>, i32>> {
    with(|l| {
        assert!(l.stream.is_some());
        if !l.script.order {
            return None;
        }
        let name = match (s.position, s.entry.unwrap()) {
            (0, 0) => c"jump",
            (0, 1) => c"nested",
            (1, 0) => c"team",
            _ => panic!("{s}"),
        };
        Some(Ok(Some(name.to_owned())))
    })
    .flatten()
}

pub(in super::super) fn link_read(fd: RawFd, n: &CStr, capacity: usize, bytes: &[u8]) {
    with(|l| {
        let b = l.last();
        assert_eq!(b.fd(), fd);
        assert_eq!(
            b.request.as_ref().unwrap().call,
            CallRecord::ReadLink(n.to_owned(), capacity)
        );
        assert!(bytes.len() <= capacity);
        b.raw = Some(ResultAt::Bytes(bytes.to_vec()));
        b.boundary = true;
    });
}
#[cfg(target_os = "linux")]
pub(in super::super) fn qualification(
    fd: RawFd,
    n: &CStr,
    how: &libc::open_how,
    size: usize,
) -> Result<(), i32> {
    super::roster::directory::boundary(how.flags, how.resolve, how.mode, size);
    with(|l| {
        assert_eq!((fd, n), (l.base, l.path.as_c_str()));
        assert_eq!(
            (how.flags, how.mode, how.resolve, size),
            (
                (libc::O_PATH | libc::O_CLOEXEC) as u64,
                0,
                2,
                size_of::<libc::open_how>()
            )
        );
        let b = l.last();
        assert_eq!(b.native, Some(NativeOperation::QualificationOpen));
        assert_eq!(
            b.request.as_ref().unwrap().call,
            CallRecord::Qualify(n.to_owned())
        );
        assert!(!b.boundary);
        b.boundary = true;
        if let Some(Edit::Open(e)) = l.edit() {
            l.edits += 1;
            return Err(e);
        }
        Ok(())
    })
    .unwrap_or(Ok(()))
}
pub(super) fn scoped(fd: RawFd, n: &CStr, flags: u64, resolve: u64) -> Result<(), i32> {
    #[cfg(target_os = "linux")]
    super::roster::directory::scoped_boundary(flags, resolve);
    with(|l| {
        let b = l.last();
        assert_eq!(b.fd(), fd);
        assert_eq!(b.site.name.as_deref(), Some(n));
        #[cfg(target_os = "linux")]
        assert_eq!((flags, resolve), (SEARCH as u64, 12));
        #[cfg(target_os = "macos")]
        assert_eq!(
            (flags, resolve),
            ((SEARCH | libc::O_NOFOLLOW_ANY) as u64, 0)
        );
        b.boundary = true;
        l.script.fallback.map_or(Ok(()), Err)
    })
    .unwrap_or(Ok(()))
}
#[cfg(target_os = "linux")]
pub(in super::super) fn statx_request(fd: RawFd, n: &CStr, flags: i32, mask: u32) {
    super::roster::directory::request_mask(mask);
    with(|l| {
        let b = l.last();
        assert!(!b.boundary);
        assert_eq!(b.native, Some(NativeOperation::Statx));
        assert_eq!((b.fd(), mask), (fd, 0x5101));
        match &b.request.as_ref().unwrap().call {
            CallRecord::Stat => assert_eq!((n, flags), (c"", libc::AT_EMPTY_PATH)),
            CallRecord::StatAt(name, f) => assert_eq!((n, flags), (name.as_c_str(), *f)),
            _ => panic!("{b:?}"),
        }
        b.boundary = true;
    });
}
#[cfg(target_os = "linux")]
pub(super) fn statx_reply(st: &libc::statx) {
    with(|l| {
        let b = l.last();
        assert!(b.boundary);
        if let Some(ResultAt::Tuple(m)) = &b.raw {
            assert_eq!(st.stx_mask & 0x101, 0x101);
            assert_ne!(st.stx_mask & 0x5000, 0);
            let kind = if st.stx_mask & 0x4000 != 0 {
                MountIdKind::Unique
            } else {
                MountIdKind::Ordinary
            };
            assert_eq!(
                m.attachment,
                NativeAttachment::Mount {
                    kind,
                    id: st.stx_mnt_id
                }
            );
            assert_eq!(m.inode, st.stx_ino);
        }
    });
}

pub(in super::super) fn fstatat_request(fd: RawFd, name: &CStr, flags: i32) {
    with(|l| {
        let b = l.last();
        assert!(!b.boundary);
        assert_eq!((b.fd(), b.native), (fd, Some(NativeOperation::Fstatat)));
        assert_eq!(
            b.request.as_ref().unwrap().call,
            CallRecord::StatAt(name.to_owned(), flags)
        );
        b.boundary = true;
    });
}

pub(in super::super) fn returned(raw: i32, errno: Option<i32>) {
    with(|l| {
        let b = l.last();
        assert!(b.boundary || b.native == Some(NativeOperation::Fstat));
        assert!(b.syscall.replace((raw, errno)).is_none());
    });
}

fn alter(result: &mut NativeResult, edit: Edit) {
    match edit {
        Edit::MissError(_) | Edit::MissPresent(_) => {
            assert!(matches!(result, Err(libc::ENOENT)));
            *result = match edit {
                Edit::MissError(e) => Err(e),
                Edit::MissPresent(tuple) => Ok(Reply::Metadata(tuple)),
                _ => unreachable!(),
            };
        },
        Edit::Error(e) => {
            assert!(result.is_ok());
            *result = Err(e);
        },
        Edit::Prefix | Edit::Short | Edit::Text => {
            let Ok(Reply::Link(bytes)) = result else {
                panic!()
            };
            let bytes = Arc::make_mut(&mut bytes.0);
            match edit {
                Edit::Prefix => {
                    assert_eq!(bytes.len(), 256);
                    assert_eq!(bytes[255], b'a');
                    bytes[255] = b'b';
                },
                Edit::Short => {
                    assert_eq!(bytes.len(), 257);
                    bytes.truncate(255);
                },
                _ => *bytes.last_mut().unwrap() ^= 1,
            }
        },
        #[cfg(target_os = "linux")]
        Edit::Open(_) => unreachable!(),
        #[cfg(target_os = "linux")]
        Edit::Mixed => {
            let Ok(Reply::Metadata(m)) = result else {
                panic!()
            };
            let NativeAttachment::Mount { kind, .. } = &mut m.attachment else {
                panic!()
            };
            *kind = match kind {
                MountIdKind::Unique => MountIdKind::Ordinary,
                MountIdKind::Ordinary => MountIdKind::Unique,
            };
        },
        #[cfg(target_os = "linux")]
        Edit::Gap => {
            let Ok(Reply::Metadata(m)) = result else {
                panic!()
            };
            *result = Ok(Reply::Partial(super::super::PartialStatx {
                mask: 0x101,
                file_type: Some(m.file_type),
                device: m.device,
                inode: Some(m.inode),
                mount: None,
            }));
        },
        Edit::Inode | Edit::Kind | Edit::Attachment => match result {
            Ok(Reply::Metadata(m)) => match edit {
                Edit::Inode => m.inode ^= 1,
                Edit::Kind => m.file_type = libc::S_IFREG,
                _ => {
                    let NativeAttachment::Mount { id, .. } = &mut m.attachment else {
                        panic!()
                    };
                    *id ^= 1;
                },
            },
            #[cfg(target_os = "macos")]
            Ok(Reply::Filesystem(Some(words))) => words[0] ^= 1,
            _ => panic!(),
        },
    }
}

pub(in super::super) fn dispatch(site: &Site, r: Request<'_>) -> Option<NativeResult> {
    with(|l| {
        l.check(site, r);
        let cursor = l.live.get(&r.fd).map(|(id, _)| *id);
        let b = l.last();
        b.cursor = cursor;
        assert!(b.request.replace(r.into()).is_none());
        b.parent = Some(held(r.fd));
        b.native = Some(r.call.operation());
        b.raw = match r.call {
            Call::Stat => Some(ResultAt::Tuple(object_stat(held(r.fd)))),
            #[cfg(target_os = "linux")]
            Call::Fallback(name) => Some(match witness_stat(r.fd, Some(name), 0) {
                Ok(m) => ResultAt::Tuple(Metadata {
                    attachment: NativeAttachment::StatxUnavailable {
                        errno: libc::ENOSYS,
                    },
                    ..m
                }),
                Err(e) => ResultAt::Error(e),
            }),
            Call::StatAt { name, flags } => Some(match witness_stat(r.fd, Some(name), flags) {
                Ok(m) => ResultAt::Tuple(object_stat(m)),
                Err(e) => ResultAt::Error(e),
            }),
            #[cfg(target_os = "macos")]
            Call::Filesystem => {
                let NativeAttachment::Filesystem(words) = held(r.fd).attachment else {
                    panic!()
                };
                Some(ResultAt::Words(words))
            },
            _ => None,
        };
    })?;
    let mut reply = native::dispatch(r);
    with(|l| {
        let actual = l.observe(&reply);
        let b = l.last();
        if let Some(expected) = &b.raw {
            assert_eq!(*expected, actual, "{}", b.site);
        }
        if matches!(
            r.call.operation(),
            NativeOperation::Readlinkat
                | NativeOperation::QualificationOpen
                | NativeOperation::Statx
                | NativeOperation::ScopedOpen
        ) {
            assert!(b.boundary);
        }
        if matches!(
            b.native,
            Some(
                NativeOperation::Statx
                    | NativeOperation::Fstatat
                    | NativeOperation::Fstat
                    | NativeOperation::QualificationOpen
            )
        ) {
            let expected = match actual {
                ResultAt::Error(e) => (-1, Some(e)),
                ResultAt::Open(_, fd, _) => (fd, None),
                _ => (0, None),
            };
            #[cfg(target_os = "linux")]
            let injected =
                matches!(l.script.change, Some((i, Edit::Open(_))) if i+1 == l.bills.len());
            #[cfg(target_os = "macos")]
            let injected = false;
            assert_eq!(l.last().syscall, (!injected).then_some(expected));
        }
        let b = l.last();
        b.raw = Some(actual.clone());
        b.delivered = Some(actual);
        if let Some(edit) = l.edit() {
            #[cfg(target_os = "linux")]
            if matches!(edit, Edit::Open(_)) {
                // Forced at the ABI boundary. No actual syscall result exists.
                l.last().raw = None;
                return;
            }
            if let Some(expected) = &l.expected_edit {
                let actual = l.bills.last().unwrap();
                assert_eq!(actual.site, expected.site);
                assert_eq!(actual.request, expected.request);
                assert_eq!(
                    (actual.parent, actual.cursor, actual.native),
                    (expected.parent, expected.cursor, expected.native)
                );
                assert_eq!(
                    (&actual.raw, actual.syscall),
                    (&expected.raw, expected.syscall)
                );
                assert_eq!(actual.cost, expected.cost);
            }
            l.edits += 1;
            alter(&mut reply, edit);
            let delivered = l.observe(&reply);
            assert_ne!(l.last().raw.as_ref(), Some(&delivered));
            l.last().delivered = Some(delivered);
        }
        if site.operation == Op::QualificationHeldStat {
            l.inventory();
        }
    });
    Some(reply)
}

struct Fixture<'a> {
    base: &'a File,
    root: &'a File,
    command: ManifestCommand,
    names: HashSet<Vec<u8>>,
    order: bool,
}
struct Sample<'a> {
    value: ManifestPathValidation<'a, 'a>,
    bills: Vec<Bill>,
    peak: usize,
    released: Vec<(usize, usize)>,
}
impl Sample<'_> {
    fn proof(&self) -> &ManifestPathProof {
        let Verdict::Confirmed(p) = &self.value.outcome else {
            panic!("{}", self.value)
        };
        p
    }
    fn diagnostic(&self) -> &Site {
        match &self.value.outcome {
            Verdict::Insufficient(d) | Verdict::Contradiction(d) | Verdict::OriginalError(d) => d,
            _ => panic!("{}", self.value),
        }
    }
    fn cost(&self, end: usize) -> usize {
        self.bills[..end].iter().map(Bill::units).sum()
    }
    fn index(&self, p: impl Fn(&Bill) -> bool) -> usize {
        self.bills
            .iter()
            .position(p)
            .unwrap_or_else(|| panic!("missing operation in {}", self.value))
    }
    fn calls(&self, stage: ValidationStage, side: ValidationSide, op: Op) -> Vec<&Bill> {
        self.bills
            .iter()
            .filter(|b| {
                b.at(stage, side, op)
                    && b.request.is_some()
                    && b.native != Some(NativeOperation::Fstatfs)
            })
            .collect()
    }
    fn one(&self, stage: ValidationStage, side: ValidationSide, op: Op) -> &Bill {
        let calls = self.calls(stage, side, op);
        assert_eq!(calls.len(), 1, "{stage:?} {side:?} {op:?}");
        calls[0]
    }
    fn prefix(&self, reference: &Self, count: usize) {
        for (a, b) in self.bills[..count].iter().zip(&reference.bills[..count]) {
            check_site(&a.site, &b.site);
            assert_eq!(a.site.link_comparison, b.site.link_comparison);
            assert_eq!(
                (&a.request, a.native, a.cost, a.owners, a.parent),
                (&b.request, b.native, b.cost, b.owners, b.parent)
            );
            assert_eq!(a.raw, b.raw);
            assert_eq!(
                (a.syscall, a.cursor, a.compared, a.paid),
                (b.syscall, b.cursor, b.compared, b.paid)
            );
            assert_eq!(a.copied, b.copied);
        }
    }
    fn verify(&self, f: &Fixture<'_>, route: &ManifestOriginalRoute, confirmed: bool) {
        assert_eq!(self.value.initial_selection, Some(route.named));
        assert_eq!(route.base, held(f.base.as_raw_fd()));
        let count = route
            .steps
            .iter()
            .filter(|x| matches!(x, Step::Link { .. }))
            .count();
        for stage in [Initial, Closing] {
            let whole = self.one(stage, Original, Op::WholeStat);
            assert_eq!(whole.tuple(), route.named);
            assert_eq!(
                self.one(stage, Original, Op::BaseHeldStat).fd(),
                f.base.as_raw_fd()
            );
            assert_eq!(
                self.one(stage, Rooted, Op::RootHeldStat).fd(),
                f.root.as_raw_fd()
            );
            #[cfg(target_os = "linux")]
            {
                let opens = self.calls(stage, Original, Op::QualificationOpen);
                assert_eq!(opens.len(), usize::from(count > 0));
                if let Some(open) = opens.first() {
                    let stat = self.one(stage, Original, Op::QualificationHeldStat);
                    assert_eq!(open.opened(), stat.fd());
                    assert_eq!(stat.parent, Some(route.named));
                    assert_eq!(stat.tuple(), route.named);
                    let i = self.index(|b| std::ptr::eq(b, *open));
                    assert!(std::ptr::eq(&self.bills[i + 1], stat));
                    assert!(self.bills[i + 2].compared);
                    let next = &self.bills[i + 3];
                    assert!(next.at(stage, Original, Op::LinkRead));
                    assert_eq!(next.owners, open.owners);
                    assert_eq!(open.site.original, next.site.original);
                    assert_eq!(
                        open.site.position,
                        route
                            .steps
                            .iter()
                            .position(|s| matches!(s, Step::Link { .. }))
                            .unwrap()
                    );
                    assert_eq!(self.bills[i + 2].site.expected, Some(route.named));
                    assert_eq!(self.bills[i + 2].site.observed, Some(route.named));
                }
            }
            let mut fd = f.base.as_raw_fd();
            let mut parent = route.base;
            let mut resumes = 0;
            for (i, step) in route.steps.iter().enumerate() {
                let at = |op| {
                    self.calls(stage, Original, op)
                        .into_iter()
                        .find(|b| b.site.position == i)
                        .unwrap()
                };
                let (name, from) = match step {
                    Step::Link { name, from, .. }
                    | Step::Forward { name, from, .. }
                    | Step::Parent { name, from, .. } => (name, from),
                };
                assert_eq!(*from, parent);
                let position = OriginalPosition {
                    index: i,
                    component: name.clone(),
                };
                let mut movement = None;
                match step {
                    Step::Link {
                        named,
                        role,
                        target,
                        restart,
                        ..
                    } => {
                        let first = at(if *role == ManifestPathLinkRole::Terminal {
                            Op::TerminalNamedStat
                        } else {
                            Op::ForwardNamedStat
                        });
                        let after = at(Op::LinkRecheck);
                        for b in [first, after] {
                            assert_eq!((b.fd(), b.parent, b.tuple()), (fd, Some(parent), *named));
                            assert_eq!(b.site.original.as_ref(), Some(&position));
                        }
                        let bytes = target.as_bytes();
                        let reads: Vec<_> = self
                            .calls(stage, Original, Op::LinkRead)
                            .into_iter()
                            .filter(|b| b.site.position == i)
                            .collect();
                        let mut cap = 256;
                        for b in reads {
                            assert!(cap == 256 || cap / 2 <= bytes.len());
                            assert_eq!(b.fd(), fd);
                            assert_eq!(
                                b.request.as_ref().unwrap().call,
                                CallRecord::ReadLink(name.as_c_str().to_owned(), cap)
                            );
                            assert_eq!(
                                b.raw,
                                Some(ResultAt::Bytes(bytes[..bytes.len().min(cap)].to_vec()))
                            );
                            cap *= 2;
                        }
                        assert!(cap / 2 > bytes.len() && cap >= 512);
                        let components = bytes
                            .split(|b| *b == b'/')
                            .filter(|p| !p.is_empty())
                            .count();
                        assert_eq!(
                            self.bills
                                .iter()
                                .filter(|b| b.at(stage, Original, Op::TargetComponent)
                                    && b.site.original.as_ref() == Some(&position))
                                .count(),
                            components
                        );
                        if *role == ManifestPathLinkRole::Intermediate
                            && name.origin() == Origin::Declaration
                        {
                            resumes += 1;
                        }
                        if let Some(root) = restart {
                            movement = Some((Op::RestartOpen, Op::RestartHeldStat, *root));
                        }
                    },
                    Step::Parent { to, .. } => {
                        movement = Some((Op::ParentSearchOpen, Op::ParentHeldStat, *to))
                    },
                    Step::Forward { named, held, .. } => {
                        let b = at(Op::ForwardNamedStat);
                        assert_eq!((b.fd(), b.tuple()), (fd, *named));
                        movement = Some((Op::ForwardSearchOpen, Op::ForwardHeldStat, *held));
                    },
                }
                if let Some((open, stat, to)) = movement {
                    let b = at(open);
                    assert_eq!(b.fd(), fd);
                    assert_eq!(b.site.original.as_ref(), Some(&position));
                    fd = b.opened();
                    parent = to;
                    assert_eq!((at(stat).fd(), at(stat).parent), (fd, Some(parent)));
                }
            }
            assert_eq!(parent, route.terminal_parent);
            assert!(
                self.bills
                    .iter()
                    .filter(|b| b.at(stage, Original, Op::Resume))
                    .count()
                    >= resumes
            );
            let terminal = |side, fd| {
                let b = self
                    .calls(stage, side, Op::TerminalNamedStat)
                    .pop()
                    .unwrap();
                assert_eq!(b.fd(), fd);
                assert_eq!(b.parent, Some(parent));
                assert_eq!(
                    b.site.original,
                    Some(OriginalPosition {
                        index: route.steps.len(),
                        component: route.terminal.clone()
                    })
                );
                assert_eq!(b.tuple(), route.named);
                assert_eq!(
                    b.request.as_ref().unwrap().call,
                    CallRecord::StatAt(route.terminal.as_c_str().to_owned(), NOFOLLOW)
                );
            };
            terminal(Original, fd);
            assert_eq!(self.calls(stage, Original, Op::LinkRecheck).len(), count);
            if confirmed {
                let p = self.proof();
                for b in self.bills.iter().filter(|b| {
                    b.site.stage == stage && b.site.side == Rooted && !b.site.recovered_prefix
                }) {
                    if let Some(pos) = &b.site.original {
                        let component = match route.steps.get(pos.index) {
                            Some(Step::Forward { name, .. }) => name,
                            None if pos.index == route.steps.len() => &route.terminal,
                            _ => panic!("{b:?}"),
                        };
                        assert!(std::ptr::eq(pos.component.as_c_str(), component.as_c_str()));
                    }
                }
                assert!(p.joins.iter().any(|j| j.stage == stage
                    && j.kind == Join::RootArrival
                    && j.observed == p.root));
                assert!(p.joins.iter().any(|j| j.stage == stage
                    && j.kind == Join::TerminalParent
                    && j.expected == parent
                    && j.observed == parent));
                for (prefix, edges) in [(true, &p.recovered), (false, &p.endpoint)] {
                    let mut cursor = f.root.as_raw_fd();
                    let calls = |op| {
                        self.calls(stage, Rooted, op)
                            .into_iter()
                            .filter(|b| b.site.recovered_prefix == prefix)
                            .collect::<Vec<_>>()
                    };
                    let names = calls(Op::ForwardNamedStat);
                    let held = calls(Op::ForwardHeldStat);
                    assert_eq!((names.len(), held.len()), (edges.len(), edges.len()));
                    for (i, e) in edges.iter().enumerate() {
                        assert_eq!(names[i].fd(), cursor);
                        assert_eq!(names[i].parent, Some(e.parent));
                        assert_eq!(names[i].site.name.as_ref(), Some(&e.name));
                        assert_eq!(held[i].parent, Some(e.child));
                        cursor = held[i].fd();
                    }
                    if !prefix {
                        terminal(Rooted, cursor);
                    }
                }
            } else {
                assert!(self.calls(stage, Rooted, Op::TerminalNamedStat).is_empty());
            }
        }
    }
}

impl<'a> Fixture<'a> {
    fn new(base: &'a File, root: &'a File, path: &str, names: &[&[u8]]) -> Self {
        let mut allowed = HashSet::new();
        for bytes in names.iter().copied().chain([path.as_bytes()]) {
            for n in bytes
                .split(|b| *b == b'/')
                .filter(|p| !p.is_empty() && *p != b"." && *p != b"..")
            {
                allowed.insert(n.to_vec());
            }
        }
        Self {
            base,
            root,
            names: allowed,
            order: false,
            command: ManifestCommand {
                program: ManifestProgram::RelativePath(path.into()),
                args: vec!["kept".into()],
            },
        }
    }
    fn run(
        &self,
        limit: usize,
        change: Option<(usize, Edit)>,
        fallback: Option<i32>,
    ) -> Sample<'_> {
        self.checked(limit, change, fallback, None)
    }
    fn checked(
        &self,
        limit: usize,
        change: Option<(usize, Edit)>,
        fallback: Option<i32>,
        expected: Option<&Bill>,
    ) -> Sample<'_> {
        self.checked_decl(
            Declaration::command(Path::new(LABEL), &self.command),
            limit,
            change,
            fallback,
            expected,
        )
    }
    fn checked_decl<'decl>(
        &'decl self,
        decl: Declaration<'decl>,
        limit: usize,
        change: Option<(usize, Edit)>,
        fallback: Option<i32>,
        expected: Option<&Bill>,
    ) -> Sample<'decl> {
        let path = cstr(decl.spelling());
        let base = self.base.as_raw_fd();
        let root = self.root.as_raw_fd();
        let census = Census::capped();
        let baseline = census.inventory();
        let caller_flags = || {
            [base, root].map(|fd| unsafe {
                (
                    libc::fcntl(fd, libc::F_GETFD),
                    libc::fcntl(fd, libc::F_GETFL),
                )
            })
        };
        let flags = caller_flags();
        let selected = witness_stat(base, Some(&path), 0).ok().map(object_stat);
        let log = Log {
            census,
            baseline,
            base,
            root,
            path,
            names: self.names.clone(),
            expected_edit: expected.cloned().map(Box::new),
            script: Control {
                change,
                order: self.order,
                fallback,
            },
            live: BTreeMap::new(),
            acquired: 0,
            released: Vec::new(),
            closing: None,
            stream: None,
            transfers: 0,
            closed: 0,
            peak: 0,
            bills: vec![],
            edits: 0,
        };
        assert!(LOG.replace(Some(log)).is_none());
        let value = if limit == LIMIT {
            validate_manifest_path(decl, self.base.as_fd(), self.root.as_fd())
        } else {
            validate_with(decl, self.base.as_fd(), self.root.as_fd(), limit, &Native)
        }
        .unwrap();
        let l = LOG.take().unwrap();
        assert_eq!(caller_flags(), flags);
        l.inventory();
        assert!(l.live.is_empty());
        assert!(l.closing.is_none());
        let mut ids = l.released.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        ids.sort_unstable();
        assert_eq!(ids, (1..=l.acquired).collect::<Vec<_>>());
        assert_eq!(l.transfers, l.closed);
        assert!(l.stream.is_none());
        assert_eq!(
            l.edits,
            usize::from(change.is_some_and(|(i, _)| {
                l.bills
                    .get(i)
                    .is_some_and(|b| b.paid && b.request.is_some())
            }))
        );
        assert_eq!(value.declaration.field(), Command);
        assert_eq!(value.declaration.source_path(), Path::new(LABEL));
        assert!(std::ptr::eq(
            value.declaration.source_path(),
            decl.source_path()
        ));
        assert!(std::ptr::eq(value.declaration.spelling(), decl.spelling()));
        assert_eq!(value.declaration.spelling(), decl.spelling());
        assert!(std::ptr::eq(
            value.declaration.args().unwrap(),
            decl.args().unwrap()
        ));
        assert_eq!(value.initial_partial, None);
        if l.bills.first().is_some_and(|b| b.paid) {
            let first = &l.bills[0];
            assert_eq!(
                first.raw.as_ref().and_then(|r| match r {
                    ResultAt::Tuple(m) => Some(*m),
                    _ => None,
                }),
                selected
            );
            let delivered = match first.delivered {
                Some(ResultAt::Tuple(m)) => Some(m),
                _ => None,
            };
            assert_eq!(value.initial_selection, delivered);
        }
        for b in l.bills.iter().filter(|b| b.paid) {
            assert_eq!(b.cost, b.units(), "{b:?}");
            if b.request.is_none() && !b.compared && b.copied.is_none() {
                assert!(
                    matches!(
                        b.site.operation,
                        Op::PushTarget
                            | Op::TargetComponent
                            | Op::Resume
                            | Op::Replay
                            | Op::Adopt
                            | Op::DeclarationBytes
                            | Op::Suffix
                            | Op::Read
                            | Op::ScanEntry
                            | Op::CopyEntry
                            | Op::MatchEntry
                            | Op::CopyRecovered
                            | Op::CopyRecoveredSite
                    ),
                    "{b:?}"
                );
            }
        }
        let sample = Sample {
            value,
            bills: l.bills,
            peak: l.peak,
            released: l.released,
        };
        if let Some(b) = sample.bills.last().filter(|b| !b.paid) {
            assert!(b.request.is_none() && !b.compared && b.copied.is_none());
            let d = match (&sample.value.outcome, &sample.value.absence) {
                (Verdict::Insufficient(d), None) => d,
                (
                    Verdict::OriginalError(primary),
                    Some(Absence::Uncertain(Uncertainty::Stopped(d))),
                ) => {
                    assert_eq!(primary.errno, Some(libc::ENOENT));
                    d
                },
                _ => panic!("{}", sample.value),
            };
            assert_eq!((d.reason, d.errno), (Stop::Exhausted, None));
            check_site(d, &b.site);
            let used = sample.cost(sample.bills.len() - 1);
            assert!(used <= limit && used + b.cost > limit);
        } else {
            assert!(sample.cost(sample.bills.len()) <= limit);
        }
        sample
    }
    fn good(&self) -> Sample<'_> {
        let s = self.run(LIMIT, None, None);
        s.verify(self, &s.proof().original, true);
        s
    }
    fn sweep(&self, reference: &Sample<'_>, edit: Option<(usize, Edit)>) {
        let mut total = 0;
        for (i, b) in reference.bills.iter().enumerate() {
            let units = b.units();
            let short = self.run(total + units - 1, edit, None);
            assert_eq!(short.bills.len(), i + 1);
            short.prefix(reference, i);
            let stop = &short.bills[i];
            assert!(!stop.paid);
            check_site(&stop.site, &b.site);
            assert_eq!(stop.cost, units);
            total += units;
        }
        let fit = self.run(total, edit, None);
        assert_eq!(fit.bills.len(), reference.bills.len());
        fit.prefix(reference, fit.bills.len());
        assert_eq!(
            std::mem::discriminant(&fit.value.outcome),
            std::mem::discriminant(&reference.value.outcome)
        );
    }
}

fn strict() -> bool {
    std::env::var("YINZ_REQUIRE_MANIFEST_PATH_FIXTURES").as_deref() == Ok("1")
}

#[cfg(target_os = "linux")]
pub(in super::super) fn probe_qualification(base: &File, operand: &CStr) -> Result<(), i32> {
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_PATH | libc::O_CLOEXEC) as u64;
    how.resolve = 2;
    let raw = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            base.as_raw_fd(),
            operand.as_ptr(),
            &how,
            size_of_val(&how),
        )
    } as RawFd;
    if raw < 0 {
        return Err(errno());
    }
    drop(unsafe { OwnedFd::from_raw_fd(raw) });
    Ok(())
}

fn capable(force: bool) -> bool {
    let (dir, base) = fixture();
    File::create(dir.path().join("dest")).unwrap();
    symlink("dest", dir.path().join("ordinary")).unwrap();
    let operand = c"./ordinary";
    let ok = audit::minimum(&base, operand);
    #[cfg(target_os = "linux")]
    let mut ok = ok;
    let fs = audit::filesystem_name(base.as_raw_fd());
    #[cfg(target_os = "macos")]
    if force {
        assert_eq!(fs, "apfs");
    }
    #[cfg(target_os = "linux")]
    if ok {
        if let Err(e) = probe_qualification(&base, operand) {
            let d = Declaration::entrypoint(Path::new(LABEL), "./ordinary");
            let result = validate_manifest_path(d, base.as_fd(), base.as_fd()).unwrap();
            let Verdict::Insufficient(site) = result.outcome else {
                panic!("{result}")
            };
            assert_eq!(
                (site.operation, site.reason, site.errno),
                (Op::QualificationOpen, Stop::Native, Some(e))
            );
            assert!(matches!(
                super::super::discover_manifest_path(d, base.as_fd())
                    .unwrap()
                    .outcome,
                Outcome::LinkHandoff { .. }
            ));
            eprintln!("measured qualification unavailable errno {e}");
            ok = false;
        }
    }
    assert!(ok || !(strict() || force));
    eprintln!(
        "filesystem {fs}, held {:?}, linked capability {ok}",
        held(base.as_raw_fd()).attachment
    );
    ok
}
fn component_at(name: &ManifestPathComponent, origin: Origin, range: Range<usize>, bytes: &[u8]) {
    assert_eq!(name.origin(), origin);
    assert_eq!(name.range(), range);
    assert_eq!(name.as_bytes(), bytes);
    match origin {
        Origin::Declaration => assert_eq!(name.source_target(), None),
        Origin::Link(_) => assert_eq!(&name.source_target().unwrap()[name.range()], bytes),
    }
}

fn witness_link(parent: &File, name: &str, target: &[u8]) -> Metadata {
    let fd = parent.as_raw_fd();
    let n = cstr(name);
    let m = witness_stat(fd, Some(&n), NOFOLLOW).unwrap();
    assert_eq!(m.file_type, libc::S_IFLNK);
    let mut buffer = vec![0u8; target.len() + 1];
    let read =
        unsafe { libc::readlinkat(fd, n.as_ptr(), buffer.as_mut_ptr().cast(), buffer.len()) };
    assert_eq!(read, target.len() as isize);
    assert_eq!(&buffer[..target.len()], target);
    m
}

pub(super) fn full(bounds: bool) {
    for tail in ["aab", "aa"] {
        let (d, base) = fixture();
        let dir = d.path().join("links");
        fs::create_dir(&dir).unwrap();
        File::create(dir.join("aab")).unwrap();
        fs::hard_link(dir.join("aab"), dir.join("aa")).unwrap();
        let raw = "./".repeat(127) + tail;
        symlink(&raw, dir.join("full")).unwrap();
        let parent = path_stat(&dir);
        let selected = named_stat(dir.join("aa"));
        assert_eq!(selected, named_stat(dir.join("aab")));
        let binding = witness_link(&File::open(&dir).unwrap(), "full", raw.as_bytes());
        let f = Fixture::new(&base, &base, "./links//./full", &[raw.as_bytes()]);
        let s = f.good();
        let route = &s.proof().original;
        let [Step::Forward { .. }, Step::Link {
            name,
            from,
            named,
            target,
            role: ManifestPathLinkRole::Terminal,
            ..
        }] = &route.steps[..]
        else {
            panic!()
        };
        assert_eq!(
            (*from, *named, target.as_bytes()),
            (parent, binding, raw.as_bytes())
        );
        component_at(name, Origin::Declaration, 11..15, b"full");
        assert_eq!((route.terminal_parent, route.named), (parent, selected));
        component_at(
            &route.terminal,
            Origin::Link(1),
            254..raw.len(),
            tail.as_bytes(),
        );
        assert_eq!(route.terminal.declaration_range(), 11..15);
        // Neither the declaration edge nor the shared target terminal
        // needs an additional paid spelling.
        assert!(s.bills.iter().all(|b| b.copied.is_none()));
        assert_eq!(s.peak, if cfg!(target_os = "linux") { 2 } else { 1 });
        for stage in [Initial, Closing] {
            let i = s.index(|b| b.at(stage, Original, Op::LinkRead));
            let prefix = &s.bills[i + 2];
            assert_eq!(
                [s.bills[i].cost, s.bills[i + 1].cost, prefix.cost],
                [5, 9, 4]
            );
            assert!(prefix.compared);
            assert_eq!(
                prefix.site.link_comparison,
                Some(LinkComparison::RetryPrefix)
            );
            // Per pass, 168 fixed units include 128 target components,
            // three read/prefix charges (5+9+4), a push and all native
            // calls, reserves and joins. Darwin replaces the four Linux
            // qualification units with four supplemental fstatfs calls.
            let blocks = raw.len().div_ceil(64);
            let retries = s
                .proof()
                .scoped
                .iter()
                .filter(|a| a.stage == stage && a.errno.is_some())
                .count();
            let extra = if stage == Closing { 2 * blocks + 1 } else { 0 };
            let pass = s
                .bills
                .iter()
                .filter(|b| b.site.stage == stage)
                .map(Bill::units)
                .sum::<usize>();
            assert_eq!(pass, 168 + 5 * blocks + extra + 2 * retries);
            let p = s.cost(i + 1);
            if bounds {
                for extra in [8, 9] {
                    let short = f.run(p + extra, None, None);
                    let paid = i + 1 + usize::from(extra == 9);
                    short.prefix(&s, paid);
                    assert_eq!(short.bills.len(), paid + 1);
                    let d = short.diagnostic();
                    assert_eq!(
                        (d.stage, d.operation, d.position, d.reason),
                        (stage, Op::LinkRead, 1, Stop::Exhausted)
                    );
                    assert_eq!(
                        d.link_comparison,
                        if extra == 9 {
                            Some(LinkComparison::RetryPrefix)
                        } else {
                            None
                        }
                    );
                }
            }
            eprintln!(
                "full {stage:?} 256/256 512/{} terminal {tail}, P={p}, restored",
                raw.len()
            );
        }
        if bounds {
            f.sweep(&s, None);
        }
        if tail == "aa" {
            continue;
        }
        let i = s.index(|b| b.site.operation == Op::LinkRead);
        for (at, edit) in [(i, Edit::Prefix), (i + 1, Edit::Short)] {
            let change = Some((at, edit));
            let bad = f.run(LIMIT, change, None);
            let Verdict::Contradiction(site) = &bad.value.outcome else {
                panic!("{}", bad.value)
            };
            assert_eq!(
                (
                    site.reason,
                    site.link_comparison,
                    site.native,
                    site.errno,
                    site.statx_errno
                ),
                (
                    Stop::Changed,
                    Some(LinkComparison::RetryPrefix),
                    Some(NativeOperation::Readlinkat),
                    None,
                    None
                )
            );
            assert_eq!(
                (site.position, site.from, site.named),
                (1, Some(parent), Some(binding))
            );
            assert_eq!(site.original.as_ref().unwrap().component, *name);
            let mut saved = raw.as_bytes()[..256].to_vec();
            let mut retry = raw.as_bytes();
            if matches!(edit, Edit::Prefix) {
                saved[255] = b'b';
            } else {
                retry = &retry[..255];
            }
            assert_eq!(site.expected_target.as_ref().unwrap().as_bytes(), saved);
            assert_eq!(site.observed_target.as_ref().unwrap().as_bytes(), retry);
            assert_eq!(bad.bills.len(), i + 3);
            bad.prefix(&s, i + 3);
            assert!(bad.bills[i + 2].compared);
            assert_eq!(bad.peak, if cfg!(target_os = "linux") { 2 } else { 1 });
            let q = s.cost(i + 2);
            if bounds {
                let short = f.run(q + 3, change, None);
                short.prefix(&bad, i + 2);
                assert!(!short.bills[i + 2].compared);
                assert_eq!(
                    short.diagnostic().link_comparison,
                    Some(LinkComparison::RetryPrefix)
                );
                let fit = f.run(q + 4, change, None);
                fit.prefix(&bad, i + 3);
                assert!(matches!(fit.value.outcome, Verdict::Contradiction(_)));
            }
            assert_eq!(
                witness_link(&File::open(&dir).unwrap(), "full", raw.as_bytes()),
                binding
            );
            eprintln!("full {edit:?} single delivery edit Q={q}, paid comparison stopped at {} peak {} restored",q+4,bad.peak);
        }
    }
}
pub(super) fn portable(test: impl FnOnce()) {
    if capable(false) {
        test();
    }
}
fn directories() {
    let (d, repo) = fixture();
    let tools = d.path().join("tools");
    fs::create_dir_all(tools.join("dir")).unwrap();
    let base = File::open(&tools).unwrap();
    let parents = [
        held(base.as_raw_fd()),
        held(repo.as_raw_fd()),
        path_stat(tools.join("dir")),
    ];
    assert_eq!(parents.into_iter().collect::<HashSet<_>>().len(), 3);
    let file = tools.join("file");
    File::create(&file).unwrap();
    for p in [d.path(), tools.join("dir").as_path()] {
        fs::hard_link(&file, p.join("file")).unwrap();
        assert_eq!(named_stat(&file), named_stat(p.join("file")));
    }
    assert_eq!(
        held(
            open_at(base.as_raw_fd(), c"..", SEARCH)
                .unwrap()
                .as_raw_fd()
        ),
        parents[1]
    );
    let rows = [
        ("./here/file", ".", 0, 6, 7),
        ("./bare/file", "..", 1, 6, 7),
        ("./up/file", "..//", 1, 4, 5),
        ("./plus/file", "..//.", 1, 6, 7),
        ("./down/file", "dir", 2, 6, 7),
        ("./slash/file", "dir//", 2, 7, 8),
        ("./tail//./file", "dir//.", 2, 6, 10),
    ];
    for (path, raw, _, end, _) in rows {
        symlink(raw, tools.join(&path[2..end])).unwrap();
    }
    let mut done = 0;
    for (path, raw, k, end, start) in rows {
        let n = &path[2..end];
        let binding = witness_link(&base, n, raw.as_bytes());
        let parent = parents[k];
        assert_eq!(
            held(
                open_at(base.as_raw_fd(), &cstr(n), SEARCH & !libc::O_NOFOLLOW)
                    .unwrap()
                    .as_raw_fd()
            ),
            parent
        );
        let f = Fixture::new(&base, &repo, path, &[b"tools/dir"]);
        let s = f.good();
        let p = s.proof();
        let r = &p.original;
        assert_eq!(r.named, named_stat(&file));
        assert_eq!(r.terminal_parent, parent);
        component_at(&r.terminal, Origin::Declaration, start..start + 4, b"file");
        let Step::Link {
            name,
            from,
            named,
            target,
            role: ManifestPathLinkRole::Intermediate,
            restart: None,
        } = &r.steps[0]
        else {
            panic!()
        };
        component_at(name, Origin::Declaration, 2..end, n.as_bytes());
        assert_eq!(
            (*from, *named, target.as_bytes()),
            (parents[0], binding, raw.as_bytes())
        );
        assert_eq!(r.steps.len(), 1 + usize::from(k != 0));
        assert_eq!(p.arrival, (k == 1).then_some(2));
        assert_eq!(p.recovered.len(), usize::from(k != 1));
        assert_eq!(p.endpoint.len(), [1, 0, 2][k]);
        if k != 1 {
            assert_eq!(p.recovered[0].name.as_c_str(), c"tools");
        }
        if k != 0 {
            let component = match &r.steps[1] {
                Step::Parent { name, from, to } if k == 1 => {
                    assert_eq!((*from, *to), (parents[0], parent));
                    name
                },
                Step::Forward {
                    name, from, held, ..
                } if k == 2 => {
                    assert_eq!((*from, *held), (parents[0], parent));
                    name
                },
                _ => panic!(),
            };
            let expected = if k == 1 { b"..".as_slice() } else { b"dir" };
            component_at(component, Origin::Link(0), 0..expected.len(), expected);
            assert_eq!(component.declaration_range(), 2..end);
        }
        for stage in [Initial, Closing] {
            let i = s.index(|b| b.at(stage, Original, Op::Resume));
            assert_eq!(s.bills[i].site.from, Some(parent));
            assert_eq!(s.bills[i + 1].site.operation, Op::TerminalNamedStat);
            assert_eq!(
                s.calls(stage, Original, Op::ParentSearchOpen).len(),
                usize::from(k == 1)
            );
            assert_eq!(
                s.calls(stage, Original, Op::ForwardSearchOpen).len(),
                usize::from(k == 2)
            );
        }
        eprintln!(
            "{path} raw {raw:?}, parent {} file {:?}, original and rooted x2, peak {} restored",
            parent.inode,
            r.terminal.range(),
            s.peak
        );
        done += 1;
    }
    assert_eq!(done, 7);
}

fn jump(conflict: bool, bounds: bool) {
    let tree = Layout::new();
    let team = tree.dir.path().join("repo/team");
    symlink("bin/plugin.py", team.join("jump")).unwrap();
    let binding = witness_link(&File::open(&team).unwrap(), "jump", b"bin/plugin.py");
    let mut f = Fixture::new(
        &tree.nested,
        &tree.repo,
        "../jump",
        &[b"team/nested/bin/plugin.py"],
    );
    f.order = true;
    let s = f.good();
    let p = s.proof();
    let r = &p.original;
    let nested = tree.stat("repo/team/nested");
    let from = path_stat(&team);
    let bin = path_stat(team.join("bin"));
    let [Step::Parent {
        name: up,
        from: child,
        to,
    }, Step::Link {
        name,
        from: parent,
        named,
        target,
        role: ManifestPathLinkRole::Terminal,
        ..
    }, Step::Forward {
        name: down, held, ..
    }] = &r.steps[..]
    else {
        panic!()
    };
    component_at(up, Origin::Declaration, 0..2, b"..");
    component_at(name, Origin::Declaration, 3..7, b"jump");
    component_at(down, Origin::Link(1), 0..3, b"bin");
    component_at(&r.terminal, Origin::Link(1), 4..13, b"plugin.py");
    assert_eq!(
        (*child, *to, *parent, *named, *held),
        (nested, from, from, binding, bin)
    );
    assert_eq!(target.as_bytes(), b"bin/plugin.py");
    assert_eq!(r.terminal_parent, bin);
    assert_eq!(r.named, named_stat(team.join("bin/plugin.py")));
    assert_eq!(p.arrival, None);
    assert_eq!(p.ancestry.len(), 2);
    let names =
        |edges: &[ManifestDirectoryEdge]| edges.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&p.recovered), [cstr("team"), cstr("nested")]);
    assert_eq!(names(&p.endpoint), [cstr("team"), cstr("bin")]);
    // The stationary target supplies one endpoint edge in Initial and a
    // scoped attempt in each pass. The terminal shares its spelling.
    let edge = b"bin";
    let units = edge.chunks(64).count();
    let copies: Vec<_> = s
        .bills
        .iter()
        .enumerate()
        .filter(|(_, b)| b.copied.is_some())
        .collect();
    assert_eq!(copies.len(), 3);
    for ((index, b), (stage, op)) in copies.into_iter().zip([
        (Initial, Op::CopyEndpointName),
        (Initial, Op::CopyScopedName),
        (Closing, Op::CopyScopedName),
    ]) {
        assert!(b.at(stage, Rooted, op));
        assert_eq!((b.site.position, b.site.from), (1, Some(from)));
        assert_eq!(b.site.original.as_ref().unwrap().index, 2);
        assert_eq!(b.site.name.as_deref(), Some(c"bin"));
        assert_eq!((b.copied, b.cost), (Some(edge.len()), units));
        if op == Op::CopyScopedName {
            assert_eq!(s.bills[index + 1].native, Some(NativeOperation::ScopedOpen));
        }
        if bounds {
            let before = s.cost(index);
            let short = f.run(before + units - 1, None, None);
            short.prefix(&s, index);
            assert_eq!(short.bills.len(), index + 1);
            assert!(!short.bills[index].paid);
            check_site(short.diagnostic(), &b.site);
            let fit = f.run(before + units, None, None);
            fit.prefix(&s, index + 1);
            assert_eq!(fit.bills.len(), index + 2);
            check_site(fit.diagnostic(), &s.bills[index + 1].site);
            eprintln!("jump {stage:?} {op:?} at {before} + {units} restored");
        }
    }
    let i = s.index(|b| b.site.operation == Op::EntryNamedStat);
    let bill = &s.bills[i];
    let hit = &bill.site;
    assert!(bill.at(Initial, Recovery, Op::EntryNamedStat));
    assert_eq!(
        (
            hit.position,
            hit.entry,
            hit.from,
            hit.ancestry_witness,
            hit.original_held
        ),
        (0, Some(0), Some(from), false, None)
    );
    assert_eq!(
        hit.original,
        Some(OriginalPosition {
            index: 1,
            component: name.clone()
        })
    );
    assert_eq!(
        hit.recovering,
        Some(ManifestParentRelation {
            child: nested,
            parent: from
        })
    );
    assert_eq!(
        (hit.named, hit.expected, bill.parent, bill.tuple()),
        (Some(binding), Some(binding), Some(from), binding)
    );
    assert_eq!(
        bill.request.as_ref().unwrap().call,
        CallRecord::StatAt(cstr("jump"), NOFOLLOW)
    );
    assert_eq!(
        bill.fd(),
        s.calls(Initial, Recovery, Op::ParentSearchOpen)
            .into_iter()
            .find(|b| !b.site.ancestry_witness)
            .unwrap()
            .opened()
    );
    assert_eq!(
        (bill.owners, bill.units(), bill.compared, s.peak),
        (2, 2, true, 3)
    );
    assert_eq!(s.bills[i - 4].site.operation, Op::Read);
    for (offset, op) in [Op::ScanEntry, Op::CopyEntry, Op::MatchEntry]
        .into_iter()
        .enumerate()
    {
        assert_eq!(s.bills[i - 3 + offset].site.operation, op);
        assert_eq!(s.bills[i + 2 + offset].site.operation, op);
    }
    assert_eq!(s.bills[i + 1].site.operation, Op::Read);
    assert_eq!(s.bills[i + 5].site.name.as_deref(), Some(c"nested"));
    assert_eq!(
        s.calls(Initial, Recovery, Op::ForwardSearchOpen)[0]
            .site
            .name
            .as_deref(),
        Some(c"nested")
    );
    let cost = s.cost(i);
    eprintln!("ordered jump then nested then team, R={cost}, peak 3 restored");
    if !conflict {
        return;
    }
    let change = Some((i, Edit::Inode));
    let bad = f.run(LIMIT, change, None);
    bad.prefix(&s, i + 1);
    assert_eq!(bad.bills.len(), i + 1);
    assert!(bad.bills[i].compared);
    assert_eq!(bad.peak, 2);
    let Verdict::Contradiction(d) = &bad.value.outcome else {
        panic!()
    };
    check_site(d, hit);
    assert_eq!(
        (d.reason, d.native, d.errno, d.statx_errno),
        (Stop::Changed, bill.native, None, None)
    );
    assert_eq!(
        (d.named, d.expected, d.observed),
        (
            Some(binding),
            Some(binding),
            Some(Metadata {
                inode: binding.inode ^ 1,
                ..binding
            })
        )
    );
    if bounds {
        f.sweep(&s, None);
        f.sweep(&bad, change);
        let short = f.run(cost + 2, None, None);
        short.prefix(&s, i + 1);
        assert_eq!(short.diagnostic().operation, Op::Read);
        assert_eq!(short.diagnostic().entry, Some(1));
    }
    eprintln!("jump single inode edit stop {}, peak 2 restored", cost + 2);
}

fn changed_attachment(mut m: Metadata) -> Metadata {
    match &mut m.attachment {
        NativeAttachment::Mount { id, .. } => *id ^= 1,
        NativeAttachment::Filesystem(words) => words[0] ^= 1,
        _ => panic!(),
    }
    m
}
fn ascent(base: &File) -> Vec<ManifestParentRelation> {
    let mut cursor = base.try_clone().unwrap();
    let mut result = vec![];
    loop {
        let up = File::from(open_at(cursor.as_raw_fd(), c"..", SEARCH).unwrap());
        let child = held(cursor.as_raw_fd());
        let parent = held(up.as_raw_fd());
        result.push(ManifestParentRelation { child, parent });
        if child == parent {
            return result;
        }
        cursor = up;
    }
}

fn outside(conflict: bool, bounds: bool) {
    let t = Layout::new();
    let top = t.dir.path().canonicalize().unwrap();
    let outside = top.join("outside");
    fs::create_dir(&outside).unwrap();
    let abs = outside.join("abs-file");
    for path in [outside.join("rel-file"), abs.clone()] {
        fs::hard_link(top.join("repo/tools/plugin.py"), path).unwrap();
    }
    let absolute = abs.as_os_str().as_bytes();
    let ancestors = ascent(&t.tools);
    assert_eq!(ancestors[0].parent, t.stat("repo"));
    assert_eq!(ancestors[1].parent, path_stat(&top));
    assert!(ancestors.len() > 2);
    let root = path_stat("/");
    let rows = [
        (
            "./rel",
            b"../../outside/rel-file".as_slice(),
            &t.repo,
            Original,
            2,
        ),
        ("../abs", absolute, &t.repo, Recovery, 0),
        ("./local-link", b"plugin.py", &t.unrelated, Recovery, 1),
    ];
    for (path, raw, _, _, _) in rows {
        symlink(OsStr::from_bytes(raw), top.join("repo/tools").join(path)).unwrap();
    }
    for (path, raw, containment, side, index) in rows {
        let f = Fixture::new(&t.tools, containment, path, &[raw]);
        let s = f.run(LIMIT, None, None);
        let Verdict::Outside {
            original: r,
            witness,
            joins,
            root: held_root,
        } = &s.value.outcome
        else {
            panic!("{}", s.value)
        };
        assert_eq!(*held_root, held(containment.as_raw_fd()));
        s.verify(&f, r, false);
        assert_eq!(r.named, t.stat("repo/tools/plugin.py"));
        let link = usize::from(path == "../abs");
        let Step::Link {
            name,
            target,
            restart,
            ..
        } = &r.steps[link]
        else {
            panic!()
        };
        component_at(
            name,
            Origin::Declaration,
            2 + link..path.len(),
            &path.as_bytes()[2 + link..],
        );
        assert_eq!(target.as_bytes(), raw);
        let end = raw.iter().rposition(|c| *c == b'/').map_or(0, |i| i + 1);
        component_at(&r.terminal, Origin::Link(link), end..raw.len(), &raw[end..]);
        assert_eq!(
            r.terminal_parent,
            if path == "./local-link" {
                held(t.tools.as_raw_fd())
            } else {
                path_stat(&outside)
            }
        );
        match witness {
            Outside::Departure {
                arrival: 2,
                departure: 2,
            } if path == "./rel" => {
                let Step::Parent { name, from, to } = &r.steps[2] else {
                    panic!()
                };
                component_at(name, Origin::Link(0), 3..5, b"..");
                assert_eq!((*from, *to), (t.stat("repo"), path_stat(&top)));
                for stage in [Initial, Closing] {
                    assert!(joins.iter().any(|j| j.kind == Join::RootArrival
                        && j.stage == stage
                        && j.position == 2));
                }
            },
            Outside::SelfParent { ancestry } => {
                if path == "../abs" {
                    assert_eq!(*restart, Some(root));
                    assert_eq!(
                        ancestry,
                        &[ManifestParentRelation {
                            child: root,
                            parent: root
                        }]
                    );
                    assert!(matches!(r.steps[0],Step::Parent{to,..} if to==t.stat("repo")));
                } else {
                    assert_eq!(*ancestry, ancestors);
                    assert_eq!(s.peak, 2);
                }
                for stage in [Initial, Closing] {
                    let mut fd = if restart.is_some() {
                        let b = s.one(stage, Recovery, Op::RestartHeldStat);
                        assert_eq!(b.parent, Some(root));
                        b.fd()
                    } else {
                        s.one(stage, Recovery, Op::BaseHeldStat).fd()
                    };
                    let hops = s.calls(stage, Recovery, Op::ParentSearchOpen);
                    assert_eq!(hops.len(), ancestry.len());
                    for (i, hop) in hops.iter().enumerate() {
                        assert_eq!(hop.fd(), fd);
                        assert_eq!(hop.parent, Some(ancestry[i].child));
                        fd = hop.opened();
                        let stat = s.calls(stage, Recovery, Op::ParentHeldStat)[i];
                        assert_eq!((stat.fd(), stat.parent), (fd, Some(ancestry[i].parent)));
                    }
                }
            },
            _ => panic!(),
        }
        eprintln!(
            "{path} Outside x2 {side:?} peak {} restored, {} units",
            s.peak,
            s.cost(s.bills.len())
        );
        if !conflict {
            continue;
        }
        let i = s.index(|b| {
            b.at(Closing, side, Op::ParentHeldStat)
                && b.site.position == index
                && b.native == Some(held_native())
        });
        let m = s.bills[i].parent.unwrap();
        let change = Some((i, Edit::Attachment));
        let bad = f.run(LIMIT, change, None);
        bad.prefix(&s, i + 1);
        let Verdict::Contradiction(d) = &bad.value.outcome else {
            panic!("{}", bad.value)
        };
        check_site(d, &s.bills[i].site);
        assert_eq!(
            (d.reason, d.native, d.errno, d.statx_errno),
            (Stop::Changed, Some(held_native()), None, None)
        );
        assert_eq!(
            (
                d.expected,
                d.observed,
                d.ancestry_witness,
                d.name.as_deref()
            ),
            (
                Some(m),
                Some(changed_attachment(m)),
                side == Recovery,
                Some(c"..")
            )
        );
        assert_eq!(bad.bills.len(), i + 1 + usize::from(side == Recovery));
        if bounds {
            f.sweep(&s, None);
            f.sweep(&bad, change);
        }
        eprintln!("{path} single Closing {side:?} hop {index} attachment edit stopped, restored");
    }
}
fn held_native() -> NativeOperation {
    if cfg!(target_os = "linux") {
        NativeOperation::Statx
    } else {
        NativeOperation::Fstatfs
    }
}

pub(super) fn routes() {
    other_routes(false, false);
    directories();
    jump(false, false);
    outside(false, false);
}
fn other_routes(conflicts: bool, bounds: bool) {
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path().canonicalize().unwrap();
    let base = top.join("repo");
    fs::create_dir_all(base.join("tools/inner")).unwrap();
    fs::create_dir(base.join("shared")).unwrap();
    fs::create_dir(top.join("outside")).unwrap();
    let root = File::open(&base).unwrap();
    let tools = File::open(base.join("tools")).unwrap();
    let file = base.join("shared/one");
    File::create(&file).unwrap();
    for alias in ["shared/ond", "tools/one", "shared/back\\slash"] {
        fs::hard_link(&file, base.join(alias)).unwrap();
    }
    let absolute = top.join("outside/../repo/shared/one");
    let reset = top.join("repo/tools/abs");
    for (n, target) in [("abs", absolute.as_path()), ("reset", reset.as_path())] {
        symlink(target, base.join("tools").join(n)).unwrap();
    }
    for (n, target) in [
        ("hop", "inner"),
        ("again", "hop//./../hop/../../shared/one"),
        ("leave", "../../outside/../repo/shared/one"),
        ("literal", "../shared/back\\slash"),
    ] {
        symlink(target, base.join("tools").join(n)).unwrap();
    }
    for path in ["./again", "./leave", "./literal", "./abs", "./reset"] {
        let raw = fs::read_link(base.join("tools").join(path)).unwrap();
        let f = Fixture::new(
            &tools,
            &root,
            path,
            &[
                raw.as_os_str().as_bytes(),
                absolute.as_os_str().as_bytes(),
                b"inner",
            ],
        );
        let s = f.good();
        let r = &s.proof().original;
        assert_eq!(r.named, named_stat(&file));
        assert_eq!(r.terminal_parent, path_stat(base.join("shared")));
        let basename = if path == "./literal" {
            b"back\\slash".as_slice()
        } else {
            b"one"
        };
        assert_eq!(r.terminal.as_bytes(), basename);
        assert_eq!(r.terminal.declaration_range(), 2..path.len());
        let Step::Link { target, .. } = &r.steps[0] else {
            panic!()
        };
        assert_eq!(target.as_bytes(), raw.as_os_str().as_bytes());
        assert_eq!(
            r.steps
                .iter()
                .filter(|x| matches!(
                    x,
                    Step::Link {
                        restart: Some(_),
                        ..
                    }
                ))
                .count(),
            match path {
                "./abs" => 1,
                "./reset" => 2,
                _ => 0,
            }
        );
        if path == "./again" {
            assert_eq!(
                s.bills
                    .iter()
                    .filter(|b| b.site.link_comparison == Some(LinkComparison::Repeated))
                    .count(),
                1
            );
        }
        if conflicts {
            if bounds && path == "./again" {
                f.sweep(&s, None);
            }
            let mut edits = vec![];
            if path == "./again" {
                let named = s.calls(Initial, Original, Op::ForwardNamedStat);
                let repeat = named
                    .iter()
                    .filter(|b| b.site.name.as_deref() == Some(c"hop"))
                    .nth(1)
                    .unwrap();
                let repeat_read = s.calls(Initial, Original, Op::LinkRead)[2];
                let at = s.index(|b| std::ptr::eq(b, *repeat));
                let gone = f.run(LIMIT, Some((at, Edit::Error(libc::ENOENT))), None);
                gone.prefix(&s, at + 1);
                assert_eq!(gone.bills.len(), at + 1);
                assert!(
                    matches!(&gone.value.outcome,Verdict::Contradiction(d) if d.reason==Stop::LostBinding && d.named==Some(repeat.tuple()))
                );
                edits.push((at, Edit::Inode));
                edits.push((s.index(|b| std::ptr::eq(b, repeat_read)), Edit::Text));
                edits.push((
                    s.index(|b| {
                        b.at(Closing, Original, Op::ForwardNamedStat)
                            && b.site.name.as_deref() == Some(c"inner")
                    }),
                    Edit::Inode,
                ));
                edits.push((
                    s.index(|b| {
                        b.at(Closing, Original, Op::ParentHeldStat)
                            && b.native == Some(held_native())
                    }),
                    Edit::Attachment,
                ));
            }
            if path == "./abs" {
                edits.push((
                    s.index(|b| {
                        b.at(Closing, Original, Op::RestartHeldStat)
                            && b.native == Some(held_native())
                    }),
                    Edit::Attachment,
                ));
            }
            if path == "./leave" {
                edits.push((
                    s.index(|b| b.at(Closing, Original, Op::LinkRead) && b.request.is_some()),
                    Edit::Text,
                ));
                edits.push((
                    s.index(|b| b.at(Closing, Rooted, Op::TerminalNamedStat)),
                    Edit::Inode,
                ));
            }
            for (index, edit) in edits {
                let bad = f.run(LIMIT, Some((index, edit)), None);
                let Verdict::Contradiction(d) = &bad.value.outcome else {
                    panic!("{}", bad.value)
                };
                assert_eq!(d.reason, Stop::Changed);
                bad.prefix(&s, index + 1);
                assert_eq!(bad.bills.last().unwrap().site.operation, d.operation);
                assert_eq!(d.position, s.bills[index].site.position);
                if matches!(edit, Edit::Text) {
                    assert_eq!(
                        d.link_comparison,
                        Some(if d.stage == Closing {
                            LinkComparison::Closing
                        } else {
                            LinkComparison::Repeated
                        })
                    );
                }
            }
        }
    }
    let invalid = OsStr::from_bytes(b"bad-\xff");
    match fs::hard_link(&file, base.join(invalid)) {
        Ok(()) => {
            symlink(invalid, base.join("native")).unwrap();
            let f = Fixture::new(&root, &root, "./native", &[invalid.as_bytes()]);
            let s = f.good();
            assert_eq!(s.proof().original.terminal.as_bytes(), invalid.as_bytes());
            let i = s.index(|b| b.at(Closing, Rooted, Op::TerminalNamedStat));
            let bad = f.run(LIMIT, Some((i, Edit::Inode)), None);
            for view in [
                format!("{:#?}", bad.value),
                bad.value.to_string(),
                format!("{:#?}", s.value),
            ] {
                assert!(view.len() <= 5120 && !view.contains("kept"));
            }
        },
        Err(e) => assert_eq!(e.raw_os_error(), Some(libc::EILSEQ)),
    }
    eprintln!("nested repeats, relative reentry, literal, absolute and multiple resets restored");
}

pub(super) fn conflicts() {
    full(false);
    jump(true, false);
    outside(true, false);
    other_routes(true, false);
    let (d, base) = fixture();
    File::create(d.path().join("dest")).unwrap();
    symlink("dest", d.path().join("link")).unwrap();
    let f = Fixture::new(&base, &base, "./link", &[b"dest"]);
    let s = f.good();
    let binding = named_stat(d.path().join("link"));
    for (stage, op, edit, reason) in [
        (
            Initial,
            Op::LinkRead,
            Edit::Error(libc::EINVAL),
            Stop::LostBinding,
        ),
        (
            Initial,
            Op::LinkRead,
            Edit::Error(libc::ENOENT),
            Stop::LostBinding,
        ),
        (
            Initial,
            Op::LinkRead,
            Edit::Error(libc::EACCES),
            Stop::Native,
        ),
        (Initial, Op::LinkRecheck, Edit::Kind, Stop::Changed),
        (
            Closing,
            Op::LinkRecheck,
            Edit::Error(libc::ENOENT),
            Stop::LostBinding,
        ),
        (
            Closing,
            Op::WholeStat,
            Edit::Error(libc::ENOENT),
            Stop::Native,
        ),
    ] {
        let i = s.index(|b| b.at(stage, Original, op) && b.request.is_some());
        let bad = f.run(LIMIT, Some((i, edit)), None);
        bad.prefix(&s, i + 1);
        assert_eq!(bad.bills.len(), i + 1);
        let site = bad.diagnostic();
        assert_eq!(
            (site.stage, site.operation, site.reason, site.native),
            (stage, op, reason, s.bills[i].native)
        );
        if let Edit::Error(e) = edit {
            assert_eq!(site.errno, Some(e));
        }
        if op == Op::WholeStat {
            assert!(matches!(bad.value.outcome, Verdict::OriginalError(_)));
        } else {
            assert_eq!(site.named, Some(binding));
            assert_eq!(
                matches!(bad.value.outcome, Verdict::Contradiction(_)),
                reason != Stop::Native
            );
        }
        eprintln!("{stage:?} {op:?} single delivered {edit:?} {reason:?}, restored");
    }
    #[cfg(target_os = "linux")]
    {
        let i = s.index(|b| b.site.operation == Op::QualificationHeldStat);
        let bad = f.run(LIMIT, Some((i, Edit::Gap)), None);
        assert!(matches!(
            bad.diagnostic().reason,
            Stop::Evidence(EvidenceGap::Partial(_))
        ));
    }
}

fn optional(f: &Fixture<'_>) {
    for errno in [libc::ENOSYS, libc::EINVAL, libc::EOPNOTSUPP] {
        let sample = f.run(LIMIT, None, Some(errno));
        let p = sample.proof();
        assert!(!p.scoped.is_empty());
        assert!(p.scoped.iter().all(|a| a.errno == Some(errno)));
        for stage in [Initial, Closing] {
            let opens = sample.calls(stage, Rooted, Op::ForwardSearchOpen);
            for pair in opens.chunks(2) {
                assert_eq!(pair[0].native, Some(NativeOperation::ScopedOpen));
                assert_eq!(pair[0].raw, Some(ResultAt::Error(errno)));
                assert_eq!(pair[0].request, pair[1].request);
                assert_eq!(pair[1].native, Some(NativeOperation::OpenAt));
                pair[1].opened();
            }
        }
    }
}

fn qualification_case(faults: bool) {
    let (d, repo) = fixture();
    let tools = d.path().join("tools");
    fs::create_dir_all(tools.join("links/dest")).unwrap();
    File::create(tools.join("links/dest/present")).unwrap();
    symlink("dest/present", tools.join("links/live")).unwrap();
    let base = File::open(&tools).unwrap();
    let f = Fixture::new(&base, &repo, "./links//./live", &[b"tools/dest/present"]);
    let s = f.good();
    assert_eq!(
        s.proof().original.named,
        named_stat(tools.join("links/dest/present"))
    );
    eprintln!(
        "linked real qualification and closing success, native scopes {:?}, peak {} restored",
        s.proof().scoped.iter().map(|a| a.errno).collect::<Vec<_>>(),
        s.peak
    );
    if !faults {
        return;
    }
    #[cfg(target_os = "linux")]
    for stage in [Initial, Closing] {
        let open = s.index(|b| b.at(stage, Original, Op::QualificationOpen));
        let parent = path_stat(tools.join("links"));
        assert_eq!(s.bills[open].owners, 1);
        assert_eq!(s.bills[open + 1].owners, 2);
        assert_eq!((s.bills[open].cost, s.bills[open + 1].cost), (2, 1));
        for edit in [
            Edit::Open(libc::ENOSYS),
            Edit::Open(libc::EINVAL),
            Edit::Open(libc::EOPNOTSUPP),
            Edit::Attachment,
            Edit::Error(libc::ENOSYS),
        ] {
            let failed_open = matches!(edit, Edit::Open(_));
            let mismatch = matches!(edit, Edit::Attachment);
            let i = open + usize::from(!failed_open);
            let bad = f.run(LIMIT, Some((i, edit)), None);
            bad.prefix(&s, i + usize::from(!failed_open));
            assert_eq!(bad.bills.len(), i + 1 + usize::from(mismatch));
            let site = bad.diagnostic();
            let (op, native) = if failed_open {
                (Op::QualificationOpen, NativeOperation::QualificationOpen)
            } else {
                (Op::QualificationHeldStat, NativeOperation::Statx)
            };
            assert_eq!(
                (
                    site.stage,
                    site.side,
                    site.position,
                    site.operation,
                    site.native
                ),
                (stage, Original, 1, op, Some(native))
            );
            assert_eq!(site.from, Some(parent));
            assert_eq!(site.statx_errno, None);
            if failed_open {
                assert_eq!(bad.bills[i].request, s.bills[i].request);
                assert_eq!(bad.bills[i].cost, 2);
            }
            assert_eq!(site.named, Some(named_stat(tools.join("links/live"))));
            let original = site.original.as_ref().unwrap();
            assert_eq!(original.index, 1);
            component_at(&original.component, Origin::Declaration, 11..15, b"live");
            if mismatch {
                assert!(matches!(bad.value.outcome, Verdict::Contradiction(_)));
                assert_eq!((site.reason, site.errno), (Stop::Changed, None));
                assert_eq!(site.expected, s.value.initial_selection);
                assert_eq!(
                    site.observed,
                    s.value.initial_selection.map(changed_attachment)
                );
                assert!(bad.bills.last().unwrap().compared);
            } else {
                let (Edit::Open(e) | Edit::Error(e)) = edit else {
                    panic!()
                };
                assert!(matches!(bad.value.outcome, Verdict::Insufficient(_)));
                assert_eq!(
                    (site.reason, site.errno, site.observed),
                    (Stop::Native, Some(e), None)
                );
                assert_eq!(bad.bills[i].delivered, Some(ResultAt::Error(e)));
            }
            assert_eq!(
                site.scoped,
                s.proof()
                    .scoped
                    .iter()
                    .filter(|a| stage == Closing && a.stage == Initial)
                    .cloned()
                    .collect::<Vec<_>>()
            );
            eprintln!(
                "{stage:?} {op:?} {edit:?}, raw {:?} delivered {:?}, stop {} peak {} restored",
                bad.bills[i].raw,
                bad.bills[i].delivered,
                bad.cost(bad.bills.len()),
                bad.peak
            );
        }
    }
    optional(&f);
    optional(&Fixture::new(
        &base,
        &repo,
        "./links/dest/present",
        &[b"tools"],
    ));
    eprintln!("linked and plain optional scope fallbacks restored");
}

pub(super) fn strict_child(case: &str, mask: bool) {
    let full = format!("{CASE_PREFIX}{case}");
    if std::env::var(CENSUS_MARKER).as_deref() == Ok(&full) {
        if mask {
            assert!(fs::read_dir("/proc").unwrap().next().is_none());
            assert!(!Path::new("/proc/self/fd").exists());
        }
        Census::capped();
        assert!(capable(true));
        qualification_case(!mask);
        super::outputs::linked(&Census::capped());
        negative_control(DANGLING);
        negative_control(SUFFIX);
        other_routes(false, false);
        println!("completed strict {full} masked={mask}");
        return;
    }
    let exe = std::env::current_exe().unwrap().canonicalize().unwrap();
    let mut command = if mask {
        let mut cmd = Command::new("bwrap");
        cmd.args([
            "--die-with-parent",
            "--unshare-user",
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--tmpfs",
            "/proc",
            "--tmpfs",
            "/tmp",
            "--setenv",
            "TMPDIR",
            "/tmp",
        ])
        .arg(exe);
        cmd
    } else {
        Command::new(exe)
    };
    let output = command
        .args(["--ignored", "--exact", &full, "--nocapture"])
        .env(CENSUS_MARKER, &full)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success()
            && stdout.contains(&format!("completed strict {full} masked={mask}")),
        "{stdout}\n{stderr}"
    );
    assert!(stderr.contains("closing success") && stderr.contains("multiple resets restored"));
    assert!(stderr.contains("plain, linked, dangling and outside build outputs restored"));
    for path in [DANGLING, SUFFIX] {
        assert!(stderr.contains(&format!("{path} native absence x2 restored")));
    }
    if !mask {
        assert!(stderr.contains("linked and plain optional scope fallbacks restored"));
        #[cfg(target_os = "linux")]
        for stage in ["Initial", "Closing"] {
            for marker in [
                "QualificationOpen Open(38)",
                "QualificationOpen Open(22)",
                "QualificationOpen Open(95)",
                "QualificationHeldStat Attachment",
                "QualificationHeldStat Error(38)",
            ] {
                assert!(stderr.contains(&format!("{stage} {marker},")), "{stderr}");
            }
        }
    }
    eprint!("{stderr}");
    print!("{stdout}");
}
pub(super) fn length() {
    full(false);
    #[cfg(target_os = "linux")]
    {
        let (dir, base) = fixture();
        let dest = dir.path().join("dir");
        fs::create_dir(&dest).unwrap();
        File::create(dest.join("end")).unwrap();
        let raw = "./".repeat(1500) + "dir";
        let suffix = "./".repeat(1000) + "end";
        let flat = format!("{raw}/{suffix}");
        let path = format!("./big/{suffix}");
        symlink(&raw, dir.path().join("big")).unwrap();
        assert_eq!(
            witness_stat(base.as_raw_fd(), Some(&cstr(&flat)), 0),
            Err(libc::ENAMETOOLONG)
        );
        let gap = path.replace("end", "gap");
        assert_eq!(
            witness_stat(base.as_raw_fd(), Some(&cstr(flat.replace("end", "gap"))), 0),
            Err(libc::ENAMETOOLONG)
        );
        super::outputs::output(&base, &base, &gap, &File::open(&dest).unwrap(), "gap");
        eprintln!("expanded length build gap restored");
        let f = Fixture::new(&base, &base, &path, &[raw.as_bytes()]);
        let s = f.good();
        let r = &s.proof().original;
        assert_eq!(r.terminal_parent, path_stat(&dest));
        assert_eq!(r.named, named_stat(dest.join("end")));
        component_at(
            &r.terminal,
            Origin::Declaration,
            path.len() - 3..path.len(),
            b"end",
        );
        eprintln!(
            "{} native success, {} flattened ENAMETOOLONG, {} bytes retained",
            path.len(),
            flat.len(),
            raw.len()
        );
    }
}

fn original_failure(base: &File, path: &str, e: i32) {
    let f = Fixture::new(base, base, path, &[b"missing/folder"]);
    let s = f.run(LIMIT, None, None);
    if e == libc::ENOENT {
        assert!(matches!(
            (&s.value.absence, path),
            (Some(Absence::Dangling { link: 0, .. }), "./dangling")
                | (Some(Absence::Missing(_)), "./dir/missing")
        ));
    } else {
        assert!(s.value.absence.is_none());
        assert_eq!(s.bills.len(), 1);
        assert_eq!(s.peak, 0);
    }
    assert_eq!(s.bills[0].raw, Some(ResultAt::Error(e)));
    let Verdict::OriginalError(d) = &s.value.outcome else {
        panic!("{}", s.value)
    };
    assert_eq!(
        (d.stage, d.operation, d.native, d.errno),
        (Initial, Op::WholeStat, s.bills[0].native, Some(e))
    );
    eprintln!(
        "{} bytes original errno {e}, {} bills",
        path.len(),
        s.bills.len()
    );
}

pub(super) fn errors() {
    let (dir, base) = fixture();
    let top = dir.path();
    File::create(top.join("file")).unwrap();
    fs::create_dir(top.join("folder")).unwrap();
    for (name, target) in [
        ("loop", "loop"),
        ("dangling", "missing"),
        ("slash", "file/"),
        ("leaf", "file"),
        ("dir", "folder"),
    ] {
        symlink(target, top.join(name)).unwrap();
    }
    for (path, e) in [
        ("./loop", libc::ELOOP),
        ("./dangling", libc::ENOENT),
        ("./dir/missing", libc::ENOENT),
        ("./slash", libc::ENOTDIR),
        ("./leaf/name", libc::ENOTDIR),
    ] {
        original_failure(&base, path, e);
    }
    let long = "./".repeat(libc::PATH_MAX as usize / 2) + "leaf";
    original_failure(&base, &long, libc::ENAMETOOLONG);
    let nonregular = Fixture::new(&base, &base, "./dir", &[]);
    let sample = nonregular.run(LIMIT, None, None);
    assert!(matches!(sample.value.outcome, Verdict::Nonregular));
    assert_eq!(sample.bills.len(), 1);
    let mut lookup = Fixture::new(&base, &base, "./unused", &[]);
    lookup.command.program = ManifestProgram::Lookup("not-on-path".into());
    let s = lookup.run(LIMIT, None, None);
    assert!(matches!(s.value.outcome, Verdict::Lookup));
    assert!(s.bills.is_empty());

    #[cfg(target_os = "linux")]
    {
        let missing = Fixture::new(&base, &base, "./dangling", &[b"missing"]);
        // One reached statx denial followed by real fstatat ENOENT.
        let control = missing.run(LIMIT, None, None);
        let fallback = missing.edited(&control, 0, Edit::MissError(libc::ENOSYS));
        assert_eq!(&fallback.bills[2..], &control.bills[1..]);
        let Verdict::OriginalError(d) = &fallback.value.outcome else {
            panic!()
        };
        assert_eq!(
            (d.native, d.statx_errno, d.errno),
            (
                Some(NativeOperation::Fstatat),
                Some(libc::ENOSYS),
                Some(libc::ENOENT)
            )
        );
        assert_eq!(
            fallback.bills[0].delivered,
            Some(ResultAt::Error(libc::ENOSYS))
        );
        assert_eq!(fallback.bills[1].native, Some(NativeOperation::Fstatat));
        assert_eq!(fallback.bills[1].raw, Some(ResultAt::Error(libc::ENOENT)));
        assert!(matches!(
            fallback.value.absence,
            Some(Absence::Dangling { link: 0, .. })
        ));
        eprintln!("Initial fallback ENOENT, dangling restored");
    }
    let denied = permission_scratch(Kind::Denied);
    let target = denied.path().join("denied").canonicalize().unwrap();
    symlink(&target, top.join("blocked")).unwrap();
    let mut guard = denied.restrict(File::open(&target).unwrap(), 0o600);
    if witness_stat(base.as_raw_fd(), Some(c"./blocked/plugin.py"), 0) == Err(libc::EACCES) {
        original_failure(&base, "./blocked/plugin.py", libc::EACCES);
    } else {
        assert!(!strict());
    }
    guard.restore().unwrap();
    drop(guard);
    denied.close().unwrap();

    let unreadable = permission_scratch(Kind::Early);
    let root = File::open(unreadable.path()).unwrap();
    let file = unreadable
        .path()
        .join("restore-on-error")
        .canonicalize()
        .unwrap();
    symlink(&file, top.join("unreadable")).unwrap();
    let mut guard = unreadable.restrict(File::open(&file).unwrap(), 0);
    assert!(read_denied(open_at(base.as_raw_fd(), c"./unreadable", libc::O_RDONLY)) || !strict());
    let f = Fixture::new(&base, &root, "./unreadable", &[file.as_os_str().as_bytes()]);
    assert_eq!(f.good().proof().original.named, named_stat(&file));
    guard.restore().unwrap();
    drop((guard, root));
    unreadable.close().unwrap();
    eprintln!("denied search and unreadable linked terminal controls restored");
}

pub(super) fn bounds() {
    // Exercise the actual copy debit across block boundaries in memory.
    // The native jump control below uses a three-byte edge.
    for (length, price) in [(64, 1), (65, 2), (128, 2), (129, 3)] {
        let name = cstr(vec![b'a'; length]);
        let short = copy_name_fixture(&name, price - 1).unwrap_err();
        assert_eq!((short.reason, short.errno), (Stop::Exhausted, None));
        assert_eq!(copy_name_fixture(&name, price).unwrap(), name);
    }
    other_routes(true, true);
    full(true);
    jump(true, true);
    outside(true, true);
    let (dir, base) = fixture();
    let deep = "d/".repeat(100);
    fs::create_dir_all(dir.path().join(&deep)).unwrap();
    File::create(dir.path().join(&deep).join("file")).unwrap();
    symlink(&deep, dir.path().join("deep")).unwrap();
    let f = Fixture::new(&base, &base, "./deep/file", &[b"d"]);
    let s = f.good();
    assert_eq!(s.peak, 2);
    assert_eq!(s.proof().endpoint.len(), 100);
    for i in 0..12 {
        let raw = if i == 11 {
            "deep".to_owned()
        } else {
            format!("n{}/./", i + 1)
        };
        symlink(raw, dir.path().join(format!("n{i}"))).unwrap();
    }
    let names = (0..12).map(|i| format!("n{i}/")).collect::<String>() + "deep/d";
    let f = Fixture::new(&base, &base, "./n0/file", &[names.as_bytes()]);
    let s = f.good();
    assert_eq!(s.peak, 2);
    assert_eq!(s.proof().original.steps.len(), 113);
    assert_eq!(
        s.bills
            .iter()
            .filter(|b| b.site.operation == Op::Resume)
            .count(),
        24
    );
    eprintln!(
        "100 directories, 13 links with nested suffixes, peak 2 and 8 spare, {} units restored",
        s.cost(s.bills.len())
    );
    #[cfg(target_os = "linux")]
    {
        // Leave headroom for native lookup. At 39 links WholeStat could
        // return ELOOP before the work we want to measure. Even counting
        // only dots and target passes, 16 * (2 * 1800 + 11 * 57) = 67,632.
        const LINKS: usize = 16;
        let mut names = String::from("file");
        for i in 0..LINKS {
            let next = if i + 1 == LINKS {
                "file".to_owned()
            } else {
                format!("l{}", i + 1)
            };
            symlink("./".repeat(1800) + &next, dir.path().join(format!("l{i}"))).unwrap();
            names.push_str(&format!("/l{i}"));
        }
        File::create(dir.path().join("file")).unwrap();
        let f = Fixture::new(&base, &base, "./l0", &[names.as_bytes()]);
        let s = f.run(LIMIT, None, None);
        assert!(s.value.initial_selection.is_some());
        assert_eq!(s.diagnostic().stage, Closing);
        assert_eq!(s.diagnostic().reason, Stop::Exhausted);
        assert_eq!(s.peak, 1);
        let paid = s.cost(s.bills.len() - 1);
        assert!(paid + s.bills.last().unwrap().cost > LIMIT);
        eprintln!(
            "{LINKS} links native selection, real limit stopped at {paid} units, peak 1 restored"
        );
    }
}

// A zero exit from a nested libtest with no matching case is insufficient.
// Verify individual completion records after the child has restored its fds.
pub(super) fn completed(case: &str, output: &str) {
    if !strict() {
        return;
    }
    let require = |marker: &str| assert!(output.contains(marker), "missing {marker} in {output}");
    if case == "build_output_closing_loss" {
        require("declared-build loss restored");
    } else if case.starts_with("build_output_") {
        require(&format!("{case} restored"));
    }
    if let Some(test) = case.strip_prefix("ordinary_absence_") {
        let bounds = test == "cutoffs";
        match test {
            "dangling" => require(&format!("{DANGLING} native absence x2 restored")),
            "missing_suffix" => require(&format!("{SUFFIX} native absence x2 restored")),
            "routes" => {
                for path in [
                    "./missing ",
                    "./links/missing/end ",
                    "./links/middle ",
                    "./links/tail ",
                    "./links/inner ",
                    "./links/outer ",
                    "./links/up ",
                    "./links/dir/../dir/missing ",
                    "./links/absolute ",
                ] {
                    require(path);
                }
                require("raw target ");
            },
            "views" => require("bounded missing, dangling and uncertainty views restored"),
            "linux_limit" => require("negative 16 links real limit"),
            "cutoffs" => {
                for path in [DANGLING, SUFFIX] {
                    require(&format!("{path} both passes exact and short restored"));
                }
                require("exact/short");
            },
            "replay_presence"
            | "conflicts"
            | "closing_loss"
            | "linux_unavailable"
            | "linux_unexpected_owner"
            | "linux_repeat_fallback" => {},
            _ => panic!("missing guard for {case}"),
        }
        if bounds || test == "replay_presence" {
            require(&format!("Closing candidate ENOENT delivered symlink, stopped and restored, cutoffs={bounds}"));
        }
        if bounds || test == "conflicts" {
            for check in ["Candidate", "Recheck"] {
                require(&format!("Initial {check} ENOENT delivered EACCES, immediate close restored, cutoffs={bounds}"));
            }
            for marker in [
                "Initial LinkRead Error",
                "Initial LinkRecheck Error",
                "Closing LinkRead Text",
                "Closing TerminalNamedStat Inode",
                "Closing ForwardHeldStat Attachment",
                "Closing ForwardNamedStat Error",
                "repeat loss 2 restored",
                "repeat loss 5 restored",
                "recheck presence restored",
                "repeated whole presence restored",
                "repeated whole denial restored",
            ] {
                require(marker);
            }
            #[cfg(target_os = "linux")]
            require("Initial BaseHeldStat Gap");
        }
        if bounds || test == "closing_loss" {
            require("Closing detached WholeStat loss");
        }
        #[cfg(target_os = "linux")]
        {
            if bounds || test == "linux_unavailable" {
                for path in [DANGLING, SUFFIX] {
                    for stage in ["Initial", "Closing"] {
                        require(&format!(
                            "{path} {stage} qualification ENOENT delivered ENOSYS restored"
                        ));
                    }
                }
            }
            if bounds || test == "linux_unexpected_owner" {
                require("closed EBADF before cursor, peak 2 restored");
            }
            if bounds || test == "linux_repeat_fallback" {
                require(&format!("Closing statx ENOENT delivered ENOSYS, real fallback ENOENT at 30+1 restored, cutoffs={bounds}"));
            }
        }
        return;
    }
    match case {
        "ordinary_link_routes" => {
            for name in ["here", "bare", "up", "plus", "down", "slash", "tail"] {
                require(&format!("./{name}/"));
            }
            assert_eq!(output.matches("original and rooted x2").count(), 7);
            require("ordered jump then nested");
            assert_eq!(output.matches("Outside x2").count(), 3);
        },
        "ordinary_link_conflicts" | "ordinary_link_bounds" => {
            assert_eq!(output.matches("single Closing").count(), 3);
            require("jump single inode edit");
            if case == "ordinary_link_bounds" {
                require("jump Initial CopyEndpointName");
                require("jump Initial CopyScopedName");
                require("jump Closing CopyScopedName");
                require("13 links with nested suffixes");
                #[cfg(target_os = "linux")]
                require("real limit stopped");
            }
        },
        "ordinary_link_errors" => {
            require("unreadable linked terminal controls restored");
            #[cfg(target_os = "linux")]
            require("Initial fallback ENOENT, dangling restored");
        },
        "ordinary_link_length" => {
            #[cfg(target_os = "linux")]
            require("expanded length build gap restored");
            #[cfg(target_os = "linux")]
            require("2009 native success, 5007 flattened ENAMETOOLONG, 3003 bytes retained");
        },
        "ordinary_link_full_buffer" => {},
        _ => return,
    }
    if !matches!(case, "ordinary_link_routes" | "ordinary_link_errors") {
        for stage in ["Initial", "Closing"] {
            for size in [256, 257] {
                require(&format!("full {stage} 256/256 512/{size} "));
            }
        }
        require("full Prefix single delivery edit");
        require("full Short single delivery edit");
    }
}

const DANGLING: &str = "./links//./dangling";
const SUFFIX: &str = "./links//./dir/missing";
const PLAIN: &str = "./links//./missing";
const LIVE: &str = "./links//./live";
const MISS: ResultAt = ResultAt::Error(libc::ENOENT);
const NAMED: NativeOperation = if cfg!(target_os = "linux") {
    NativeOperation::Statx
} else {
    NativeOperation::Fstatat
};

struct NegativeTree {
    dir: TempDir,
    repo: File,
    tools: File,
    links: File,
    folder: File,
}
impl NegativeTree {
    fn new() -> Self {
        let (dir, repo) = fixture();
        let parent = dir.path().join("tools/links");
        fs::create_dir_all(parent.join("folder")).unwrap();
        File::create(parent.join("present")).unwrap();
        for (name, target) in [
            ("dangling", "missing"),
            ("dir", "folder"),
            ("live", "present"),
        ] {
            symlink(target, parent.join(name)).unwrap();
        }
        let tools = File::open(dir.path().join("tools")).unwrap();
        let links = File::open(&parent).unwrap();
        let folder = File::open(parent.join("folder")).unwrap();
        let identities: HashSet<_> = [&repo, &tools, &links, &folder]
            .map(|f| held(f.as_raw_fd()))
            .into_iter()
            .collect();
        assert_eq!(identities.len(), 4);
        Self {
            dir,
            repo,
            tools,
            links,
            folder,
        }
    }
    fn case(&self, path: &str) -> Fixture<'_> {
        Fixture::new(
            &self.tools,
            &self.repo,
            path,
            &[b"tools/folder/missing/present"],
        )
    }
    fn parent(&self, path: &str) -> Metadata {
        let fd = if path == SUFFIX {
            &self.folder
        } else {
            &self.links
        }
        .as_raw_fd();
        assert_eq!(
            witness_stat(fd, Some(c"missing"), NOFOLLOW),
            Err(libc::ENOENT)
        );
        held(fd)
    }
}

fn native_miss(native: NativeOperation) -> ManifestNativeMiss {
    ManifestNativeMiss {
        native,
        errno: libc::ENOENT,
        statx_errno: None,
    }
}

impl Sample<'_> {
    fn primary(&self) -> &Site {
        let Verdict::OriginalError(d) = &self.value.outcome else {
            panic!("{}", self.value)
        };
        assert_eq!(self.value.initial_selection, None);
        assert_eq!(
            (d.stage, d.side, d.operation, d.position),
            (Initial, Original, Op::WholeStat, 0)
        );
        assert_eq!(
            (d.reason, d.native, d.errno, d.statx_errno),
            (Stop::Native, Some(NAMED), Some(libc::ENOENT), None)
        );
        assert!(
            d.scoped.is_empty() && d.name.is_none() && d.original.is_none() && d.related.is_none()
        );
        assert_eq!(
            (d.from, d.named, d.expected, d.observed, d.absence_check),
            (None, None, None, None, None)
        );
        d
    }
    fn stopped(&self) -> &Site {
        self.primary();
        let Some(Absence::Uncertain(Uncertainty::Stopped(stop))) = &self.value.absence else {
            panic!("{}", self.value)
        };
        assert!(stop.scoped.is_empty());
        stop
    }
    fn absent(&self) -> &ManifestAbsenceProof {
        self.primary();
        let proof = match &self.value.absence {
            Some(Absence::Missing(p))
                if p.initial.position.component.origin() == Origin::Declaration =>
            {
                p
            },
            Some(Absence::Dangling { link, proof })
                if proof.initial.position.component.origin() == Origin::Link(*link) =>
            {
                proof
            },
            _ => panic!("{}", self.value),
        };
        assert_eq!(proof.initial, proof.closing);
        assert_eq!(proof.initial.position.index, proof.initial.steps.len());
        assert_eq!(proof.initial.candidate, native_miss(NAMED));
        assert_eq!(proof.initial.recheck, native_miss(NAMED));
        assert!(self.bills.iter().all(|b| b.site.side == Original && b.paid));
        proof
    }
    fn negative(&self, tree: &NegativeTree, path: &str) {
        let proof = self.absent();
        let route = &proof.initial;
        let base = held(tree.tools.as_raw_fd());
        let links = held(tree.links.as_raw_fd());
        let parent = tree.parent(path);
        let (index, origin, range, declaration) = match path {
            DANGLING => (2, Origin::Link(1), 0..7, 11..19),
            SUFFIX => (3, Origin::Declaration, 15..22, 15..22),
            PLAIN => (1, Origin::Declaration, 11..18, 11..18),
            _ => panic!(),
        };
        assert_eq!(self.value.declaration.spelling(), path);
        assert_eq!(route.base, base);
        assert_eq!(
            (route.parent, route.role, route.position.index),
            (parent, ManifestPathLinkRole::Terminal, index)
        );
        let name = &route.position.component;
        component_at(name, origin, range, b"missing");
        assert_eq!(name.declaration_range(), declaration);
        assert_eq!(
            name.source_target(),
            (path == DANGLING).then_some(b"missing".as_slice())
        );
        let Step::Forward {
            name,
            from,
            named,
            held,
        } = &route.steps[0]
        else {
            panic!()
        };
        component_at(name, Origin::Declaration, 2..7, b"links");
        assert_eq!((*from, *named, *held), (base, object_stat(links), links));
        let linked = path != PLAIN;
        let probe = linked && cfg!(target_os = "linux");
        assert_eq!(
            route.qualification,
            probe.then(|| native_miss(NativeOperation::QualificationOpen))
        );
        if linked {
            let (spelling, raw, role) = if path == DANGLING {
                (
                    "dangling",
                    b"missing".as_slice(),
                    ManifestPathLinkRole::Terminal,
                )
            } else {
                (
                    "dir",
                    b"folder".as_slice(),
                    ManifestPathLinkRole::Intermediate,
                )
            };
            let binding = witness_link(&tree.links, spelling, raw);
            let Step::Link {
                name,
                from,
                named,
                target,
                role: actual,
                restart,
            } = &route.steps[1]
            else {
                panic!()
            };
            component_at(
                name,
                Origin::Declaration,
                11..11 + spelling.len(),
                spelling.as_bytes(),
            );
            assert_eq!(
                (*from, *named, target.as_bytes(), *actual, *restart),
                (links, binding, raw, role, None)
            );
            if path == SUFFIX {
                let Step::Forward {
                    name,
                    from,
                    named,
                    held,
                } = &route.steps[2]
                else {
                    panic!()
                };
                component_at(name, Origin::Link(1), 0..6, b"folder");
                assert_eq!(name.declaration_range(), 11..14);
                assert_eq!((*from, *named, *held), (links, object_stat(parent), parent));
            }
        }
        // Independent sequence for these small fixtures. Every element is
        // exactly one debit, including Darwin's second held observation.
        let mut expected = Vec::new();
        for stage in [Initial, Closing] {
            use Op::*;
            let mut push = |op, position, cost| expected.push((stage, op, position, cost));
            push(WholeStat, 0, 1);
            push(BaseHeldStat, 0, 1);
            #[cfg(target_os = "macos")]
            push(BaseHeldStat, 0, 1);
            for i in 0..=index {
                if stage == Closing {
                    push(Replay, i, 1);
                }
                if i == index {
                    push(TerminalNamedStat, i, 1);
                    push(TerminalNamedStat, i, 1);
                } else if i == 1 {
                    push(
                        if path == DANGLING {
                            TerminalNamedStat
                        } else {
                            ForwardNamedStat
                        },
                        i,
                        1,
                    );
                    if probe {
                        push(QualificationOpen, i, 2);
                    }
                    push(LinkRead, i, 5);
                    push(LinkRecheck, i, 1);
                    if stage == Closing {
                        push(LinkRead, i, 1);
                    }
                    push(PushTarget, i, if stage == Initial { 6 } else { 7 });
                    push(TargetComponent, i + 1, 1);
                } else {
                    push(ForwardNamedStat, i, 1);
                    push(ForwardSearchOpen, i, 2);
                    push(ForwardHeldStat, i, 1);
                    #[cfg(target_os = "macos")]
                    push(ForwardHeldStat, i, 1);
                    if i == 2 {
                        push(Resume, i + 1, 1);
                    }
                }
            }
            let whole = self.one(stage, Original, WholeStat);
            assert_eq!(whole.raw, Some(MISS));
            assert_eq!(whole.parent, Some(base));
            let cursor = self
                .calls(stage, Original, ForwardSearchOpen)
                .last()
                .unwrap()
                .opened();
            let misses: Vec<_> = self
                .calls(stage, Original, TerminalNamedStat)
                .into_iter()
                .filter(|b| b.site.position == index)
                .collect();
            assert_eq!(misses.len(), 2);
            for (b, check) in misses.into_iter().zip([
                if stage == Initial {
                    AbsenceCheck::Candidate
                } else {
                    AbsenceCheck::ReplayCandidate
                },
                AbsenceCheck::Recheck,
            ]) {
                assert_eq!(b.site.absence_check, Some(check));
                assert_eq!(b.site.original.as_ref(), Some(&route.position));
                assert_eq!(
                    (b.fd(), b.parent, b.site.from, b.native),
                    (cursor, Some(parent), Some(parent), Some(NAMED))
                );
                assert!(b.cursor.is_some());
                assert_eq!(b.raw, Some(MISS));
                assert_eq!(
                    b.request.as_ref().unwrap().call,
                    CallRecord::StatAt(cstr("missing"), NOFOLLOW)
                );
                assert_eq!(b.syscall, Some((-1, Some(libc::ENOENT))));
            }
            if probe {
                let q = self.one(stage, Original, QualificationOpen);
                assert_eq!(q.site.from, Some(links));
                assert_eq!(q.raw, Some(MISS));
                assert_eq!(q.parent, Some(base));
                assert_eq!(q.syscall, Some((-1, Some(libc::ENOENT))));
            }
        }
        assert_eq!(proof.repeated_whole, native_miss(NAMED));
        assert_eq!(
            self.bills
                .iter()
                .map(|b| (b.site.stage, b.site.operation, b.site.position, b.cost))
                .collect::<Vec<_>>(),
            expected
        );
        assert!(self.bills.iter().all(|b| b.raw == b.delivered
            && b.compared == (b.site.operation == Op::Replay || b.site.link_comparison.is_some())));
        assert_eq!(self.peak, if path == SUFFIX { 2 } else { 1 });
    }
}

#[cfg(target_os = "linux")]
fn witness_negative_probe(base: &File, path: &str) {
    let n = cstr(path);
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_PATH | libc::O_CLOEXEC) as u64;
    how.resolve = 2;
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            base.as_raw_fd(),
            n.as_ptr(),
            &how,
            size_of_val(&how),
        )
    };
    assert_eq!(fd, -1);
    assert_eq!(errno(), libc::ENOENT);
}

fn negative_control(path: &str) {
    let tree = NegativeTree::new();
    let f = tree.case(path);
    #[cfg(target_os = "linux")]
    witness_negative_probe(&tree.tools, path);
    let sample = f.run(LIMIT, None, None);
    sample.negative(&tree, path);
    eprintln!(
        "{path} native absence x2 restored, {} bills, {} units, peak {}, probes {:?}",
        sample.bills.len(),
        sample.cost(sample.bills.len()),
        sample.peak,
        sample.absent().initial.qualification
    );
}
pub(super) fn dangling() {
    negative_control(DANGLING);
}
pub(super) fn missing_suffix() {
    negative_control(SUFFIX);
}

impl Fixture<'_> {
    fn edited(&self, control: &Sample<'_>, i: usize, edit: Edit) -> Sample<'_> {
        self.edited_decl(
            Declaration::command(Path::new(LABEL), &self.command),
            control,
            i,
            edit,
        )
    }
    fn edited_decl<'a>(
        &'a self,
        decl: Declaration<'a>,
        control: &Sample<'_>,
        i: usize,
        edit: Edit,
    ) -> Sample<'a> {
        let result = self.checked_decl(decl, LIMIT, Some((i, edit)), None, Some(&control.bills[i]));
        assert_eq!(&result.bills[..i], &control.bills[..i]);
        result.prefix(control, i + 1);
        assert_ne!(result.bills[i].delivered, control.bills[i].delivered);
        assert!(result
            .bills
            .iter()
            .enumerate()
            .all(|(j, b)| (j == i) == (b.raw != b.delivered)));
        result
    }

    // Exercise both sides of every cumulative boundary. At exact fit for
    // a prefix the next operation is the only unpaid bill.
    fn negative_sweep(&self, reference: &Sample<'_>, edit: Option<(usize, Edit)>) {
        let mut sum = 0;
        let expected = edit.map(|(i, _)| &reference.bills[i]);
        let primary = reference.diagnostic();
        for (i, b) in reference.bills.iter().enumerate() {
            sum += b.units();
            for (limit, paid) in [(sum - 1, i), (sum, i + 1)] {
                let run = self.checked(limit, edit, None, expected);
                assert_eq!(&run.bills[..paid], &reference.bills[..paid]);
                if paid == reference.bills.len() {
                    assert_eq!(run.bills.len(), paid);
                    assert_eq!(run.value.absence, reference.value.absence);
                    assert_eq!(run.diagnostic(), primary);
                    assert_eq!(run.released, reference.released);
                    assert_eq!(run.peak, reference.peak);
                    continue;
                }
                let next = &reference.bills[paid];
                assert_eq!(run.bills.len(), paid + 1);
                let unpaid = &run.bills[paid];
                assert!(!unpaid.paid);
                assert_eq!(unpaid.site, next.site);
                assert_eq!(unpaid.cost, next.units());
                assert_eq!(unpaid.owners, next.owners);
                assert!(
                    unpaid.request.is_none()
                        && unpaid.syscall.is_none()
                        && !unpaid.boundary
                        && !unpaid.compared
                );
                let stop = if primary.stage == Initial && paid > 0 {
                    assert_eq!(run.primary(), primary);
                    run.stopped()
                } else {
                    assert!(matches!(run.value.outcome, Verdict::Insufficient(_)));
                    assert!(run.value.absence.is_none());
                    run.diagnostic()
                };
                assert_eq!(
                    (stop.reason, stop.errno, stop.absence_check),
                    (Stop::Exhausted, None, next.site.absence_check)
                );
                check_site(stop, &next.site);
                if let Some(native) = next.native {
                    assert_eq!(stop.native, Some(native));
                    let fallback = cfg!(target_os = "linux") && native == NativeOperation::Fstatat;
                    assert_eq!(stop.statx_errno, fallback.then_some(libc::ENOSYS));
                    if fallback {
                        assert!(stop.observed.is_none());
                    }
                }
            }
        }
        eprintln!(
            "exact/short {} pairs through {sum} units, edit {edit:?}, restored",
            reference.bills.len()
        );
    }
    fn conflict(
        &self,
        control: &Sample<'_>,
        i: usize,
        edit: Edit,
        reason: Stop,
        bounds: bool,
    ) -> Sample<'_> {
        let result = self.edited(control, i, edit);
        assert_eq!(result.primary(), control.primary());
        let d = result.stopped();
        let b = &result.bills[i];
        check_site(d, &b.site);
        assert_eq!(d.absence_check, b.site.absence_check);
        assert_eq!(d.reason, reason);
        assert_eq!(d.native, b.native);
        assert_eq!(d.statx_errno, None);
        let errno = match edit {
            Edit::Error(e) | Edit::MissError(e) => Some(e),
            _ => None,
        };
        assert_eq!(d.errno, errno);
        if let Edit::MissPresent(m) = edit {
            assert_eq!((d.expected, d.observed), (None, Some(m)));
        }
        let extra = 2 * usize::from(matches!(edit, Edit::Text));
        assert_eq!(result.bills.len(), i + 1 + extra);
        if extra > 0 {
            assert_eq!(d.link_comparison, Some(LinkComparison::Closing));
            assert_eq!(result.bills[i + 1], control.bills[i + 1]);
            assert!(result.bills[i + 2].compared);
            assert_ne!(d.expected_target, d.observed_target);
        }
        if let Some(id) = b.cursor {
            assert!(result.released.contains(&(id, result.bills.len())));
        }
        if bounds {
            self.negative_sweep(&result, Some((i, edit)));
        }
        result
    }
}

#[cfg(target_os = "linux")]
pub(super) fn unavailable(bounds: bool) {
    for path in [DANGLING, SUFFIX] {
        let tree = NegativeTree::new();
        let f = tree.case(path);
        let control = f.run(LIMIT, None, None);
        control.negative(&tree, path);
        for stage in [Initial, Closing] {
            let i = control.index(|b| b.at(stage, Original, Op::QualificationOpen));
            let bad = f.conflict(
                &control,
                i,
                Edit::MissError(libc::ENOSYS),
                Stop::Native,
                bounds,
            );
            let d = bad.stopped();
            assert_eq!(
                (d.stage, d.position, d.native),
                (stage, 1, Some(NativeOperation::QualificationOpen))
            );
            assert_eq!(d.from, Some(held(tree.links.as_raw_fd())));
            assert_eq!(bad.bills[i].delivered, Some(ResultAt::Error(libc::ENOSYS)));
            assert_eq!(
                bad.released.last(),
                Some(&(
                    if stage == Initial {
                        1
                    } else if path == SUFFIX {
                        3
                    } else {
                        2
                    },
                    i + 1
                ))
            );
            eprintln!("{path} {stage:?} qualification ENOENT delivered ENOSYS restored");
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) fn unexpected_owner(bounds: bool) {
    let tree = NegativeTree::new();
    let f = tree.case(LIVE);
    let control = f.good();
    let selected = named_stat(tree.dir.path().join("tools/links/present"));
    assert_eq!(control.value.initial_selection, Some(selected));
    let edit = Edit::Error(libc::ENOENT);
    let bad = f.edited(&control, 0, edit);
    let d = bad.stopped();
    assert_eq!(
        (
            d.stage,
            d.side,
            d.operation,
            d.reason,
            d.native,
            d.errno,
            d.statx_errno
        ),
        (
            Initial,
            Original,
            Op::QualificationOpen,
            Stop::Changed,
            Some(NativeOperation::QualificationOpen),
            None,
            None
        )
    );
    assert_eq!((d.expected, d.observed), (None, None));
    assert_eq!(d.named, Some(witness_link(&tree.links, "live", b"present")));
    assert_eq!(
        bad.bills
            .iter()
            .map(|b| b.site.operation)
            .collect::<Vec<_>>(),
        [
            Op::WholeStat,
            Op::BaseHeldStat,
            Op::ForwardNamedStat,
            Op::ForwardSearchOpen,
            Op::ForwardHeldStat,
            Op::TerminalNamedStat,
            Op::QualificationOpen
        ]
    );
    for (b, c) in bad.bills.iter().zip(&control.bills) {
        assert_eq!(
            (&b.request, b.native, b.parent, &b.raw, b.cursor, b.cost, b.syscall),
            (&c.request, c.native, c.parent, &c.raw, c.cursor, c.cost, c.syscall)
        );
    }
    assert_eq!(bad.bills[0].delivered, Some(MISS));
    let q = &bad.bills[6];
    let Some(ResultAt::Open(id, fd, m)) = q.raw else {
        panic!()
    };
    assert_eq!((id, m, q.syscall), (2, selected, Some((fd, None))));
    assert_eq!(bad.released, [(id, 7), (1, 7)]);
    assert_eq!(bad.peak, 2);
    if bounds {
        f.negative_sweep(&bad, Some((0, edit)));
    }
    eprintln!("Initial detached miss, real qualification owner {id} fd {fd} closed EBADF before cursor, peak 2 restored");
}

pub(super) fn closing_loss(bounds: bool) {
    let tree = NegativeTree::new();
    let f = tree.case(LIVE);
    loss(
        &f,
        Declaration::command(Path::new(LABEL), &f.command),
        bounds,
    );
}

pub(super) fn prebuild_loss() {
    let tree = NegativeTree::new();
    let f = tree.case(LIVE);
    let mut manifest = super::outputs::manifest(LIVE);
    manifest.launch = ManifestLaunch::Exec(f.command.clone());
    let decl = Declaration::pre_build_launch(Path::new(LABEL), &manifest);
    let ManifestLaunch::Exec(cmd) = &manifest.launch else {
        panic!()
    };
    assert!(std::ptr::eq(decl.args().unwrap(), cmd.args.as_slice()));
    assert_eq!(decl.spelling(), LIVE);
    loss(&f, decl, false);
    eprintln!("declared-build loss restored");
}

fn loss(f: &Fixture<'_>, decl: Declaration<'_>, bounds: bool) {
    let control = f.checked_decl(decl, LIMIT, None, None, None);
    control.verify(f, &control.proof().original, true);
    let i = control.index(|b| b.at(Closing, Original, Op::WholeStat));
    let edit = Edit::Error(libc::ENOENT);
    let bad = f.edited_decl(decl, &control, i, edit);
    assert!(bad.value.build_refusal.is_none());
    assert_eq!(bad.bills.len(), i + 1);
    let selected = control.value.initial_selection.unwrap();
    assert_eq!(bad.value.initial_selection, Some(selected));
    assert_eq!(bad.bills[i].tuple(), selected);
    assert_eq!(bad.bills[i].delivered, Some(MISS));
    assert_eq!(
        bad.value.absence,
        Some(Absence::Uncertain(Uncertainty::ClosingSelectionLost))
    );
    let Verdict::OriginalError(d) = &bad.value.outcome else {
        panic!()
    };
    assert_eq!(
        (
            d.stage,
            d.side,
            d.operation,
            d.position,
            d.reason,
            d.native,
            d.errno,
            d.statx_errno
        ),
        (
            Closing,
            Original,
            Op::WholeStat,
            0,
            Stop::Native,
            Some(NAMED),
            Some(libc::ENOENT),
            None
        )
    );
    assert_eq!((d.expected, d.observed), (Some(selected), None));
    assert_eq!(
        d.scoped,
        control
            .proof()
            .scoped
            .iter()
            .filter(|a| a.stage == Initial)
            .cloned()
            .collect::<Vec<_>>()
    );
    assert!(!d.scoped.is_empty());
    if bounds {
        f.negative_sweep(&bad, Some((i, edit)));
    }
    eprintln!(
        "Closing detached WholeStat loss, selection and {} scoped attempts retained, restored",
        d.scoped.len()
    );
}

pub(super) fn replay_presence(bounds: bool) {
    let tree = NegativeTree::new();
    let unrelated = witness_link(&tree.links, "live", b"present");
    let f = tree.case(PLAIN);
    let control = f.run(LIMIT, None, None);
    control.negative(&tree, PLAIN);
    let i = control.index(|b| b.at(Closing, Original, Op::TerminalNamedStat));
    let bad = f.conflict(
        &control,
        i,
        Edit::MissPresent(unrelated),
        Stop::Changed,
        bounds,
    );
    let d = bad.stopped();
    assert_eq!(d.absence_check, Some(AbsenceCheck::ReplayCandidate));
    assert_eq!(d.named, None);
    assert_eq!(d.from, Some(tree.parent(PLAIN)));
    assert_eq!(bad.calls(Closing, Original, Op::TerminalNamedStat).len(), 1);
    assert_eq!(bad.released.last(), Some(&(2, i + 1)));
    eprintln!("Closing candidate ENOENT delivered symlink, stopped and restored, cutoffs={bounds}");
}

#[cfg(target_os = "linux")]
pub(super) fn repeat_fallback(bounds: bool) {
    let tree = NegativeTree::new();
    let f = tree.case(SUFFIX);
    let control = f.run(LIMIT, None, None);
    control.negative(&tree, SUFFIX);
    let i = control.index(|b| b.at(Closing, Original, Op::WholeStat));
    let edit = Edit::MissError(libc::ENOSYS);
    let result = f.edited(&control, i, edit);
    assert_eq!(result.primary(), control.primary());
    assert_eq!(result.calls(Closing, Original, Op::WholeStat).len(), 2);
    assert_eq!(
        result.bills[i].delivered,
        Some(ResultAt::Error(libc::ENOSYS))
    );
    let fallback = &result.bills[i + 1];
    assert_eq!(fallback.site, result.bills[i].site);
    assert_eq!(fallback.request, result.bills[i].request);
    assert_eq!(fallback.native, Some(NativeOperation::Fstatat));
    assert_eq!(
        (fallback.cost, fallback.syscall),
        (1, Some((-1, Some(libc::ENOENT))))
    );
    assert_eq!(fallback.delivered, Some(MISS));
    assert_eq!(&result.bills[i + 2..], &control.bills[i + 1..]);
    let proof = result.absent();
    assert_eq!(proof.initial, control.absent().initial);
    assert_eq!(
        proof.repeated_whole,
        ManifestNativeMiss {
            statx_errno: Some(libc::ENOSYS),
            ..native_miss(NativeOperation::Fstatat)
        }
    );
    if bounds {
        f.negative_sweep(&result, Some((i, edit)));
    }
    eprintln!("Closing statx ENOENT delivered ENOSYS, real fallback ENOENT at {}+1 restored, cutoffs={bounds}",result.cost(i+1));
}

pub(super) fn absence_conflicts(bounds: bool) {
    let tree = NegativeTree::new();
    let f = tree.case(DANGLING);
    let control = f.run(LIMIT, None, None);
    control.negative(&tree, DANGLING);
    let present = named_stat(tree.dir.path().join("tools/links/present"));
    let first = control
        .index(|b| b.site.absence_check == Some(AbsenceCheck::Candidate) && b.site.position == 2);
    for (i, check) in [
        (first, AbsenceCheck::Candidate),
        (first + 1, AbsenceCheck::Recheck),
    ] {
        let bad = f.conflict(
            &control,
            i,
            Edit::MissError(libc::EACCES),
            Stop::Native,
            bounds,
        );
        let d = bad.stopped();
        assert_eq!(d.absence_check, Some(check));
        assert_eq!(d.position, 2);
        assert_eq!(d.name.as_deref(), Some(c"missing"));
        assert_eq!(d.from, Some(tree.parent(DANGLING)));
        assert_eq!(
            (d.named, d.expected, d.observed, d.related.as_ref()),
            (None, None, None, None)
        );
        assert_eq!(
            d.original.as_ref(),
            Some(&control.absent().initial.position)
        );
        assert_eq!(bad.bills[i].delivered, Some(ResultAt::Error(libc::EACCES)));
        assert_eq!(bad.released, [(1, i + 1)]);
        eprintln!(
            "Initial {check:?} ENOENT delivered EACCES, immediate close restored, cutoffs={bounds}"
        );
    }
    f.conflict(
        &control,
        first + 1,
        Edit::MissPresent(present),
        Stop::Changed,
        bounds,
    );
    eprintln!("recheck presence restored");
    let whole = control.index(|b| b.at(Closing, Original, Op::WholeStat));
    f.conflict(
        &control,
        whole,
        Edit::MissPresent(present),
        Stop::Changed,
        bounds,
    );
    eprintln!("repeated whole presence restored");
    f.conflict(
        &control,
        whole,
        Edit::MissError(libc::EACCES),
        Stop::Native,
        bounds,
    );
    eprintln!("repeated whole denial restored");
    for (stage, op, edit, reason) in [
        (
            Initial,
            Op::LinkRead,
            Edit::Error(libc::ENOENT),
            Stop::LostBinding,
        ),
        (
            Initial,
            Op::LinkRecheck,
            Edit::Error(libc::ENOENT),
            Stop::LostBinding,
        ),
        (Closing, Op::LinkRead, Edit::Text, Stop::Changed),
        (Closing, Op::TerminalNamedStat, Edit::Inode, Stop::Changed),
        (
            Closing,
            Op::ForwardHeldStat,
            Edit::Attachment,
            Stop::Changed,
        ),
        (
            Closing,
            Op::ForwardNamedStat,
            Edit::Error(libc::ENOENT),
            Stop::LostBinding,
        ),
        #[cfg(target_os = "linux")]
        (
            Initial,
            Op::BaseHeldStat,
            Edit::Gap,
            Stop::Evidence(EvidenceGap::Partial(super::super::PartialStatx {
                mask: 0x101,
                file_type: Some(libc::S_IFDIR),
                device: held(tree.tools.as_raw_fd()).device,
                inode: Some(held(tree.tools.as_raw_fd()).inode),
                mount: None,
            })),
        ),
    ] {
        let i = control.index(|b| {
            b.at(stage, Original, op)
                && b.request.is_some()
                && (op != Op::ForwardHeldStat || b.native == Some(held_native()))
        });
        f.conflict(&control, i, edit, reason, bounds);
        eprintln!("{stage:?} {op:?} {edit:?} stopped and restored");
    }
    for (path, index) in [
        ("./links/../links/missing", 2),
        ("./links/dir/../../links/missing", 5),
    ] {
        let f = tree.case(path);
        let control = f.run(LIMIT, None, None);
        control.absent();
        let i = control.index(|b| {
            b.at(Initial, Original, Op::ForwardNamedStat)
                && b.site.position == index
                && b.request.is_some()
        });
        let bad = f.conflict(
            &control,
            i,
            Edit::Error(libc::ENOENT),
            Stop::LostBinding,
            bounds,
        );
        let d = bad.stopped();
        assert_eq!(d.named, Some(held(tree.links.as_raw_fd())));
        assert_eq!(d.related.as_ref().unwrap().index, 0);
        eprintln!("repeat loss {index} restored");
    }
}

pub(super) fn absence_cutoffs() {
    let tree = NegativeTree::new();
    for path in [DANGLING, SUFFIX] {
        let f = tree.case(path);
        let control = f.run(LIMIT, None, None);
        control.negative(&tree, path);
        f.negative_sweep(&control, None);
        eprintln!("{path} both passes exact and short restored");
    }
    replay_presence(true);
    absence_conflicts(true);
    closing_loss(true);
    #[cfg(target_os = "linux")]
    {
        unavailable(true);
        unexpected_owner(true);
        repeat_fallback(true);
    }
}

pub(super) fn absence_routes() {
    use ManifestPathLinkRole::{Intermediate, Terminal};
    let tree = NegativeTree::new();
    let links = tree.dir.path().join("tools/links").canonicalize().unwrap();
    let absolute = links.join("folder/missing");
    symlink(&absolute, links.join("absolute")).unwrap();
    for (name, text) in [
        ("inner", "dangling"),
        ("outer", "dir//./missing"),
        ("up", "folder/../missing"),
        ("tail", "missing/"),
        ("middle", "missing/end"),
    ] {
        symlink(text, links.join(name)).unwrap();
    }
    let parent = held(tree.links.as_raw_fd());
    let folder = held(tree.folder.as_raw_fd());
    for (path, origin, range, outer, role, held_parent) in [
        (
            "./missing",
            Origin::Declaration,
            2..9,
            2..9,
            Terminal,
            held(tree.tools.as_raw_fd()),
        ),
        (
            "./links/missing/end",
            Origin::Declaration,
            8..15,
            8..15,
            Intermediate,
            parent,
        ),
        (
            "./links/middle",
            Origin::Link(1),
            0..7,
            8..14,
            Intermediate,
            parent,
        ),
        (
            "./links/tail",
            Origin::Link(1),
            0..7,
            8..12,
            Intermediate,
            parent,
        ),
        (
            "./links/inner",
            Origin::Link(2),
            0..7,
            8..13,
            Terminal,
            parent,
        ),
        (
            "./links/outer",
            Origin::Link(1),
            7..14,
            8..13,
            Terminal,
            folder,
        ),
        (
            "./links/up",
            Origin::Link(1),
            10..17,
            8..10,
            Terminal,
            parent,
        ),
        (
            "./links/dir/../dir/missing",
            Origin::Declaration,
            19..26,
            19..26,
            Terminal,
            folder,
        ),
        (
            "./links/absolute",
            Origin::Link(1),
            absolute.as_os_str().len() - 7..absolute.as_os_str().len(),
            8..16,
            Terminal,
            folder,
        ),
    ] {
        let f = Fixture::new(
            &tree.tools,
            &tree.repo,
            path,
            &[
                b"folder/missing/dangling/dir",
                absolute.as_os_str().as_bytes(),
            ],
        );
        let result = f.run(LIMIT, None, None);
        let route = &result.absent().initial;
        let component = &route.position.component;
        component_at(component, origin, range, b"missing");
        assert_eq!(component.declaration_range(), outer);
        assert_eq!((route.role, route.parent), (role, held_parent));
        if let Origin::Link(i) = origin {
            let Step::Link {
                target, restart, ..
            } = &route.steps[i]
            else {
                panic!()
            };
            assert_eq!(component.source_target(), Some(target.as_bytes()));
            assert_eq!(
                *restart,
                (path == "./links/absolute").then(|| path_stat("/"))
            );
        }
        eprintln!("{path} {origin:?} {role:?} restored");
    }
    let raw = b"folder/bad-\xff";
    if let Err(e) = symlink(OsStr::from_bytes(raw), links.join("raw")) {
        assert!(
            cfg!(target_os = "macos") && e.raw_os_error() == Some(libc::EILSEQ),
            "{e}"
        );
        eprintln!("raw target unavailable EILSEQ");
        return;
    }
    let f = Fixture::new(&tree.tools, &tree.repo, "./links/raw", &[raw]);
    match witness_stat(tree.tools.as_raw_fd(), Some(c"./links/raw"), 0) {
        Err(libc::ENOENT) => {
            let s = f.run(LIMIT, None, None);
            let name = &s.absent().initial.position.component;
            component_at(name, Origin::Link(1), 7..12, b"bad-\xff");
            assert_eq!(name.source_target(), Some(raw.as_slice()));
            for view in super::super::tests::renderings(&s.value) {
                assert!(view.contains(r"bad-\xff") && view.len() <= 5120);
            }
            eprintln!("raw target retained and restored");
        },
        #[cfg(target_os = "macos")]
        Err(libc::EILSEQ) => eprintln!("raw target unavailable EILSEQ"),
        other => panic!("{other:?}"),
    }
}

#[cfg(target_os = "linux")]
pub(super) fn absence_limit() {
    let (dir, base) = fixture();
    let mut allowed = String::from("missing");
    for i in 0..16 {
        let next = if i == 15 {
            "missing".into()
        } else {
            format!("l{}", i + 1)
        };
        symlink("./".repeat(1800) + &next, dir.path().join(format!("l{i}"))).unwrap();
        allowed.push_str(&format!("/l{i}"));
    }
    witness_negative_probe(&base, "./l0");
    let f = Fixture::new(&base, &base, "./l0", &[allowed.as_bytes()]);
    let result = f.run(LIMIT, None, None);
    assert_eq!(result.bills[0].raw, Some(MISS));
    for stage in [Initial, Closing] {
        assert_eq!(
            result.one(stage, Original, Op::QualificationOpen).raw,
            Some(MISS)
        );
        assert_eq!(result.one(stage, Original, Op::WholeStat).raw, Some(MISS));
    }
    let d = result.stopped();
    assert_eq!(
        (d.stage, d.reason, d.errno),
        (Closing, Stop::Exhausted, None)
    );
    let unpaid = result.bills.last().unwrap();
    assert!(!unpaid.paid);
    let paid = result.cost(result.bills.len() - 1);
    assert_eq!(unpaid.site.operation, Op::PushTarget);
    let next = 1 + (1800_usize * 2 + "missing".len()).div_ceil(64) * 6;
    assert_eq!(unpaid.cost, next);
    assert!(paid <= LIMIT && paid + next > LIMIT);
    assert_eq!(result.peak, 0);
    eprintln!(
        "negative 16 links real limit {paid} + {} at {:?}, peak 0 restored",
        unpaid.cost, d.operation
    );
}

pub(super) fn absence_views() {
    use super::super::tests::renderings;
    let tree = NegativeTree::new();
    let mut label = b"label-\xff\n".to_vec();
    label.resize(256, 1);
    label.extend(b"source-secret");
    let source = Path::new(OsStr::from_bytes(&label));
    let target = format!("{}missing\nname/target-secret", "./".repeat(140));
    symlink(target, tree.dir.path().join("tools/links/view-secret")).unwrap();
    for (tail, kind) in [("view-secret", "Dangling"), ("missing-secret", "Missing")] {
        let command = ManifestCommand {
            program: ManifestProgram::RelativePath(format!("{}links/{tail}", "./".repeat(140))),
            args: vec!["argv-secret".into()],
        };
        let value = validate_manifest_path(
            Declaration::command(source, &command),
            tree.tools.as_fd(),
            tree.repo.as_fd(),
        )
        .unwrap();
        for view in renderings(&value) {
            assert!(view.len() <= 5120 && view.contains("OriginalError") && view.contains(kind));
            assert!(view.contains("\\xff\\n") && !view.contains('\n'));
            for text in [
                "source-secret",
                "view-secret",
                "target-secret",
                "argv-secret",
                "ManifestPathStep",
            ] {
                assert!(!view.contains(text));
            }
            if kind == "Dangling" {
                assert!(
                    view.contains("missing\\nname")
                        && view.contains("Link(1)")
                        && view.contains("Intermediate")
                );
            } else {
                assert!(view.contains("Terminal") && view.contains("Declaration"));
            }
        }
    }
    let f = tree.case(DANGLING);
    let control = f.run(LIMIT, None, None);
    let i = control
        .index(|b| b.site.position == 2 && b.site.absence_check == Some(AbsenceCheck::Candidate));
    let result = f.edited(&control, i, Edit::MissError(libc::EACCES));
    for view in renderings(&result.value) {
        for text in [
            "OriginalError",
            "Uncertain",
            "Initial",
            "TerminalNamedStat",
            "Candidate",
            "Native",
            "errno Some(2)",
            "errno Some(13)",
        ] {
            assert!(view.contains(text), "{view}");
        }
        assert!(view.len() <= 5120 && !view.contains("kept"));
    }
    eprintln!("bounded missing, dangling and uncertainty views restored");
}

pub(super) fn build_faults() {
    let tree = NegativeTree::new();
    let m = super::outputs::manifest(SUFFIX);
    let decl = Declaration::pre_build_launch(Path::new(LABEL), &m);
    let f = Fixture::new(&tree.tools, &tree.tools, SUFFIX, &[b"folder"]);
    let good = f.checked_decl(decl, LIMIT, None, None, None);
    assert!(matches!(good.value.outcome, Verdict::BuildOutput { .. }));
    for stage in [Initial, Closing] {
        let link = good.index(|b| b.at(stage, Original, Op::LinkRecheck));
        let lost = f.edited_decl(decl, &good, link, Edit::Error(libc::ENOENT));
        assert_eq!(
            super::outputs::stopped(&lost.value).repeated_whole,
            (stage == Closing).then_some(native_miss(NAMED))
        );
        assert_eq!(
            super::outputs::stopped(&lost.value).reason,
            Stop::LostBinding
        );
        #[cfg(target_os = "linux")]
        {
            let q = good.index(|b| b.at(stage, Original, Op::QualificationOpen));
            let unavailable = f.edited_decl(decl, &good, q, Edit::MissError(libc::ENOSYS));
            let d = super::outputs::stopped(&unavailable.value);
            assert_eq!(
                (d.stage, d.operation, d.errno),
                (stage, Op::QualificationOpen, Some(libc::ENOSYS))
            );
            assert_eq!(unavailable.bills.len(), q + 1);
            let root = good.index(|b| b.at(stage, Rooted, Op::RootHeldStat));
            for edit in [Edit::Gap, Edit::Mixed, Edit::Attachment] {
                let bad = f.edited_decl(decl, &good, root, edit);
                let d = super::outputs::stopped(&bad.value);
                assert!(matches!(
                    (edit, d.reason),
                    (Edit::Gap, Stop::Evidence(EvidenceGap::Partial(_)))
                        | (Edit::Mixed, Stop::Evidence(EvidenceGap::Incomparable))
                        | (Edit::Attachment, Stop::Changed)
                ));
            }
            let whole = good.index(|b| b.at(stage, Original, Op::WholeStat));
            let fallback = f.edited_decl(decl, &good, whole, Edit::MissError(libc::ENOSYS));
            let Verdict::BuildOutput { original_error, .. } = &fallback.value.outcome else {
                panic!("{}", fallback.value)
            };
            let Some(Absence::Missing(p)) = &fallback.value.absence else {
                panic!()
            };
            assert_eq!(
                original_error.statx_errno,
                (stage == Initial).then_some(libc::ENOSYS)
            );
            assert_eq!(
                p.repeated_whole.statx_errno,
                (stage == Closing).then_some(libc::ENOSYS)
            );
            assert_eq!(
                fallback.bills[whole + 1].native,
                Some(NativeOperation::Fstatat)
            );
            assert_eq!(fallback.bills[whole + 1].raw, Some(MISS));
        }
        #[cfg(target_os = "macos")]
        {
            let root = good.index(|b| {
                b.at(stage, Rooted, Op::RootHeldStat) && b.native == Some(NativeOperation::Fstatfs)
            });
            let bad = f.edited_decl(decl, &good, root, Edit::Error(libc::EIO));
            assert_eq!(
                super::outputs::stopped(&bad.value).native,
                Some(NativeOperation::Fstatfs)
            );
        }
    }
    #[cfg(target_os = "linux")]
    {
        let m = super::outputs::manifest(LIVE);
        let decl = Declaration::pre_build_launch(Path::new(LABEL), &m);
        let f = tree.case(LIVE);
        let selected = f.checked_decl(decl, LIMIT, None, None, None);
        let lost = f.edited_decl(decl, &selected, 0, Edit::Error(libc::ENOENT));
        let d = super::outputs::stopped(&lost.value);
        assert_eq!(
            (d.operation, d.reason),
            (Op::QualificationOpen, Stop::Changed)
        );
    }
}
