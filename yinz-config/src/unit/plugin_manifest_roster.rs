//! Invocation-local Linux evidence. Distinct stationary children have separate trusted profiles.
#[path = "plugin_manifest_roster_opaque.rs"]
pub(in super::super) mod directory;
#[path = "plugin_manifest_roster_matrix.rs"]
mod matrix;
use super::super::{
    paths::{
        native,
        validation::{AbsenceCheck, ManifestPathJoin, ScopedAttempt},
    },
    ManifestNameLimit,
};
use super::*;
use anyhow::{bail, ensure, Context, Result as Check};
pub(super) use matrix::{matrix as matrix_cases, reception, resources};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const PREFIX: &str = "YINZ_PATH_ROSTER ";
const REQUIRED_SLOTS: usize = 3 + CALLER_HEADROOM;
const MIN_NAME: usize = "missing".len();

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Provenance {
    Native,
    Modeled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Expected {
    Confirmed,
    MissingBuildOutput,
}

#[derive(Clone, Copy)]
struct Required {
    id: &'static str,
    operand: &'static str,
    outcome: Expected,
}

// Independent of the code that runs the cases and of the records it produces.
const REQUIRED: [Required; 2] = [
    Required {
        id: "regular-popped",
        operand: POPPED,
        outcome: Expected::Confirmed,
    },
    Required {
        id: "declared-gap",
        operand: outputs::GAP,
        outcome: Expected::MissingBuildOutput,
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Scoped {
    Opened,
    Fallback(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Edge {
    Team,
    Nested,
    Bin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Fact {
    Whole,
    Terminal,
    Candidate,
    ReplayCandidate,
    Recheck,
    LiveBase,
    LiveRoot,
    LiveParent,
    NameMax(usize),
    ScopedOpen(Edge, Scoped),
    Retry(Edge),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum Stage {
    Initial,
    Closing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum Side {
    Original,
    Rooted,
}

// Positions are dispatch ordinals, independent of the fd numbers and values returned.
type Hit = (usize, Stage, Side, Fact);

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Resources {
    peak: usize,
    spare: usize,
    acquired: usize,
    released: usize,
    transferred: usize,
    closed: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Status {
    Complete,
    Incomplete,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    id: String,
    operand: String,
    kind: Provenance,
    outcome: Expected,
    status: Status,
    dispatches: Vec<Hit>,
    resources: Resources,
    restored: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Mount {
    Ordinary,
    Unique,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Witness {
    inode: u64,
    owner: u32,
    mode: u32,
    links: u64,
    held_mask: u32,
    named_mask: u32,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Limits {
    soft: libc::rlim_t,
    hard: libc::rlim_t,
    effective: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Measured {
    filesystem_magic: String,
    device: u64,
    euid: u32,
    egid: u32,
    mount: (Mount, u64),
    repo: Witness,
    team: Witness,
    nested: Witness,
    bin: Witness,
    regular: Witness,
    searched: bool,
    enumerated_team_and_nested: bool,
    followed_mask: u32,
    gap_whole_errno: i32,
    gap_nofollow_errno: i32,
    name_max: usize,
    scoped_team_nested_bin: [Scoped; 3],
    nofile: Limits,
    occupied: usize,
    available: usize,
    required: usize,
    simultaneous: usize,
}

fn complete_mask(mask: u32) -> bool {
    mask & 0x101 == 0x101 && mask & 0x5000 != 0
}

impl Measured {
    fn check(&self) -> Check<()> {
        let limits = self.nofile;
        ensure!(
            limits.soft <= limits.hard && limits.effective as libc::rlim_t == limits.soft.min(64),
            "inconsistent NOFILE {limits:?}"
        );
        ensure!(
            self.occupied >= 7
                && limits.effective.checked_sub(self.occupied) == Some(self.available)
                && self.required == REQUIRED_SLOTS
                && self.available >= self.required
                && self.simultaneous == self.required,
            "headroom occupied={} available={} simultaneous={} need {REQUIRED_SLOTS}",
            self.occupied,
            self.available,
            self.simultaneous
        );
        ensure!(
            self.euid != 0
                && self.searched
                && self.enumerated_team_and_nested
                && !self.filesystem_magic.is_empty(),
            "missing ordinary owner, search, enumeration or filesystem evidence"
        );
        let usable = |mask| {
            complete_mask(mask)
                && matches!(
                    (self.mount.0, mask & 0x4000),
                    (Mount::Ordinary, 0) | (Mount::Unique, 0x4000)
                )
        };
        let mut inodes = BTreeSet::new();
        for (name, object, kind) in [
            ("repo", self.repo, libc::S_IFDIR),
            ("team", self.team, libc::S_IFDIR),
            ("nested", self.nested, libc::S_IFDIR),
            ("bin", self.bin, libc::S_IFDIR),
            ("plugin.py", self.regular, libc::S_IFREG),
        ] {
            ensure!(object.owner == self.euid && object.links > 0 && object.mode & libc::S_IFMT == kind
                && inodes.insert(object.inode) && usable(object.held_mask) && usable(object.named_mask),
                "{name} needs distinct live owned object and comparable statx masks, got {object:?}");
        }
        ensure!(
            usable(self.followed_mask),
            "regular-popped missing followed statx evidence"
        );
        ensure!(
            (self.gap_whole_errno, self.gap_nofollow_errno) == (libc::ENOENT, libc::ENOENT)
                && self.name_max >= MIN_NAME,
            "declared-gap needs two ENOENT and NAME_MAX >= {MIN_NAME}"
        );
        for result in self.scoped_team_nested_bin {
            if let Scoped::Fallback(raw) = result {
                ensure!(native::unsupported(raw), "unexpected scoped errno {raw}");
            }
        }
        Ok(())
    }

    fn expected(&self, outcome: Expected) -> Vec<(Stage, Side, Fact)> {
        use Fact::*;
        use Side::{Original, Rooted};
        let gap = outcome == Expected::MissingBuildOutput;
        let mut expected = Vec::new();
        for stage in [Stage::Initial, Stage::Closing] {
            let mut push = |side, fact| expected.push((stage, side, fact));
            push(Original, Whole);
            if gap {
                push(
                    Original,
                    if stage == Stage::Initial {
                        Candidate
                    } else {
                        ReplayCandidate
                    },
                );
                for fact in [Recheck, LiveBase, LiveParent, NameMax(self.name_max)] {
                    push(Original, fact);
                }
                push(Rooted, LiveRoot);
            } else {
                push(Original, Terminal);
            }
            // First the recovered prefix, then the endpoint after popping nested.
            let [team, nested, bin] = self.scoped_team_nested_bin;
            let mut open = |edge, result| {
                push(Rooted, ScopedOpen(edge, result));
                if matches!(result, Scoped::Fallback(_)) {
                    push(Rooted, Retry(edge));
                }
            };
            open(Edge::Team, team);
            open(Edge::Nested, nested);
            open(Edge::Team, team);
            if gap {
                for fact in [LiveParent, ReplayCandidate, Recheck, NameMax(self.name_max)] {
                    push(Rooted, fact);
                }
            } else {
                open(Edge::Bin, bin);
                push(Rooted, Terminal);
            }
        }
        expected
    }
}

// tempfile wraps mkdir errors with the path, preserving the kind but not a raw errno.
#[derive(Clone, Debug, Serialize, Deserialize)]
enum SetupKind {
    ReadOnlyFilesystem,
    StorageFull,
    QuotaExceeded,
    PermissionDenied,
    Unexpected(String),
}

// Only independently observed, recognized limitations can excuse an ordinary run.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Shortfall {
    Owner(u32),
    Setup(i32),
    WrappedSetup(SetupKind),
    Access(i32),
    Statx(i32),
    Mask(u32),
    NameMax(libc::c_long),
    NameError(i32),
    Slots { effective: usize, occupied: usize },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Unavailable {
    case: String,
    operation: String,
    observed: Shortfall,
}

impl Unavailable {
    fn new(case: &str, operation: impl Into<String>, observed: Shortfall) -> Self {
        Self {
            case: case.into(),
            operation: operation.into(),
            observed,
        }
    }

    fn reason(&self) -> Check<String> {
        use Shortfall::*;
        ensure!(
            !self.operation.trim().is_empty(),
            "missing prerequisite operation"
        );
        let need = match self.observed {
            Owner(0) => "non-root effective uid",
            Setup(libc::EROFS | libc::ENOSPC | libc::EDQUOT | libc::EACCES | libc::EMFILE)
            | WrappedSetup(
                SetupKind::ReadOnlyFilesystem
                | SetupKind::StorageFull
                | SetupKind::QuotaExceeded
                | SetupKind::PermissionDenied,
            ) => "writable owned temporary layout and free descriptors",
            Access(libc::EACCES | libc::EPERM) => "effective search, enumeration and lookup access",
            Statx(libc::ENOSYS | libc::EOPNOTSUPP | libc::EPERM) => "working statx",
            Mask(mask) if !complete_mask(mask) => "type, inode and mount ID in statx mask",
            NameMax(-1..=6) | NameError(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP) => {
                "live NAME_MAX >= 7"
            },
            Slots {
                effective,
                occupied,
            } if effective <= 64
                && (7..=effective).contains(&occupied)
                && effective - occupied < REQUIRED_SLOTS =>
            {
                "11 free slots (3 validation + 8 caller)"
            },
            _ => bail!("unexpected or inconsistent prerequisite {self:?}"),
        };
        Ok(format!(
            "{} {} observed {:?}, need {need}",
            self.case, self.operation, self.observed
        ))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Preflight {
    Directory(Box<directory::Suite>),
    Measured(Measured),
    Matrix(matrix::Probes),
    Unavailable(Unavailable),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Profile {
    Directory,
    DirectoryControl,
    Ordinary { guarded: bool },
    Control,
    Modeled,
    Native,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    DirectoryChild(u32),
    OrdinaryChild,
    Inert,
}

#[derive(Clone, Copy)]
struct Invocation {
    profile: Profile,
    origin: Origin,
}

const CONTROL: Invocation = Invocation {
    profile: Profile::Control,
    origin: Origin::Inert,
};

fn ordinary(guarded: bool) -> Invocation {
    Invocation {
        profile: Profile::Ordinary { guarded },
        origin: Origin::OrdinaryChild,
    }
}

fn verify(
    invocation: Invocation,
    preflight: &Preflight,
    records: &[Record],
    rows: &[matrix::Row],
    restored: bool,
) -> Check<()> {
    ensure!(restored, "outer inventory or cleanup not restored");
    let Invocation { profile, origin } = invocation;
    let (guarded, kind) = match (profile, origin) {
        (Profile::Directory, Origin::DirectoryChild(_))
        | (Profile::DirectoryControl, Origin::Inert) => {
            ensure!(
                records.is_empty() && rows.is_empty(),
                "mixed directory report"
            );
            let Preflight::Directory(suite) = preflight else {
                bail!("missing directory prerequisites")
            };
            return directory::verify(suite, origin);
        },
        (Profile::Native | Profile::Modeled, _) => {
            ensure!(records.is_empty(), "ordinary records in matrix");
            let Preflight::Matrix(probes) = preflight else {
                bail!("missing matrix prerequisites")
            };
            return matrix::verify(profile, origin, probes, rows);
        },
        (Profile::Ordinary { guarded }, Origin::OrdinaryChild) => (guarded, Provenance::Native),
        (Profile::Control, Origin::Inert) => (true, Provenance::Modeled),
        _ => bail!("wrong invocation origin"),
    };
    ensure!(rows.is_empty(), "matrix records in ordinary roster");
    let required = &REQUIRED;
    let mut pending = BTreeSet::new();
    for case in required {
        ensure!(
            !case.id.trim().is_empty() && pending.insert(case.id),
            "empty or repeated requirement {}",
            case.id
        );
    }
    ensure!(!pending.is_empty(), "empty required roster");
    let measured = match preflight {
        Preflight::Directory(_) | Preflight::Matrix(_) => bail!("unexpected matrix preflight"),
        Preflight::Unavailable(problem) => {
            ensure!(records.is_empty(), "unavailable mixed with case records");
            ensure!(
                problem.case == "roster" || pending.contains(problem.case.as_str()),
                "unknown prerequisite case"
            );
            let reason = problem.reason()?;
            ensure!(!guarded, "unavailable prerequisite: {reason}");
            return Ok(());
        },
        Preflight::Measured(m) => m,
    };
    measured.check()?;
    // An omitted case shifts every later row. Check membership before order.
    for record in records {
        let id = &record.id;
        ensure!(required.iter().any(|c| c.id == id), "unexpected case {id}");
        ensure!(pending.remove(id.as_str()), "duplicate case {id}");
    }
    ensure!(pending.is_empty(), "missing cases {pending:?}");
    for (case, record) in required.iter().zip(records) {
        let id = &record.id;
        ensure!(case.id == id, "out-of-order ordinary case {id}");
        ensure!(
            record.status == Status::Complete,
            "{id} {:?}",
            record.status
        );
        ensure!(
            record.kind == kind && record.operand == case.operand && record.outcome == case.outcome,
            "{id} wrong kind, operand or outcome"
        );
        let r = record.resources;
        ensure!(
            record.restored
                && r.peak == 3
                && r.spare == CALLER_HEADROOM
                && r.acquired >= r.peak
                && r.acquired == r.released
                && r.transferred == 2
                && r.closed == r.transferred,
            "{id} unrestored or incomplete resources {r:?}"
        );
        let expected = measured.expected(case.outcome);
        ensure!(
            record.dispatches.len() == expected.len(),
            "{id} incomplete or extra dispatches"
        );
        let mut last = None;
        for (&(at, stage, side, fact), want) in record.dispatches.iter().zip(expected) {
            ensure!(
                at < LIMIT && last.map_or(at == 0, |prev| prev < at) && (stage, side, fact) == want,
                "{id} dispatch {at} after {last:?} got {stage:?} {side:?} {fact:?}, need {want:?}"
            );
            last = Some(at);
        }
    }
    Ok(())
}

type Probe<T> = Result<T, Unavailable>;

fn setup(operation: &str, error: io::Error) -> Unavailable {
    if let Some(raw) = error.raw_os_error() {
        return Unavailable::new(
            "roster",
            format!("setup {operation} errno"),
            Shortfall::Setup(raw),
        );
    }
    // Never infer an errno from the message or a broad kind such as Uncategorized.
    let kind = match error.kind() {
        io::ErrorKind::ReadOnlyFilesystem => SetupKind::ReadOnlyFilesystem,
        io::ErrorKind::StorageFull => SetupKind::StorageFull,
        io::ErrorKind::QuotaExceeded => SetupKind::QuotaExceeded,
        io::ErrorKind::PermissionDenied => SetupKind::PermissionDenied,
        other => SetupKind::Unexpected(format!("{other:?}")),
    };
    Unavailable::new(
        "roster",
        format!("setup {operation}: {error}"),
        Shortfall::WrappedSetup(kind),
    )
}

fn statx(case: &str, fd: RawFd, name: &CStr, flags: i32, expected: Metadata) -> Probe<u32> {
    let operation = format!("statx fd={fd} {name:?} flags={flags:#x}");
    let st = audit::probe(fd, name, flags, audit::DUAL).map_err(|raw| {
        Unavailable::new(case, format!("{operation} errno"), Shortfall::Statx(raw))
    })?;
    if !complete_mask(st.stx_mask) {
        return Err(Unavailable::new(
            case,
            operation,
            Shortfall::Mask(st.stx_mask),
        ));
    }
    let (kind, id) = audit::mount(&st).expect("complete mask");
    let actual = Metadata {
        file_type: u32::from(st.stx_mode) & libc::S_IFMT,
        inode: st.stx_ino,
        device: libc::makedev(st.stx_dev_major, st.stx_dev_minor),
        attachment: NativeAttachment::Mount { kind, id },
    };
    assert_eq!(actual, expected, "{case} {operation}");
    Ok(st.stx_mask)
}

fn witness(file: &File, parent: RawFd, name: &CStr, mount: Metadata) -> Probe<Witness> {
    let fd = file.as_raw_fd();
    let meta = file.metadata().expect("roster fstat held fixture");
    let expected = metadata(&meta, mount.attachment);
    assert_eq!(expected.device, mount.device, "roster device for {name:?}");
    assert_eq!(
        meta.uid(),
        unsafe { libc::geteuid() },
        "roster owner for {name:?}"
    );
    assert!(meta.nlink() > 0, "roster {name:?} needs a live link");
    assert_eq!(
        expected.file_type,
        if name == c"plugin.py" {
            libc::S_IFREG
        } else {
            libc::S_IFDIR
        },
        "roster type for {name:?}"
    );
    let held_mask = statx("roster", fd, c"", libc::AT_EMPTY_PATH, expected)?;
    let named_mask = statx("roster", parent, name, NOFOLLOW, expected)?;
    Ok(Witness {
        inode: meta.ino(),
        owner: meta.uid(),
        mode: meta.mode(),
        links: meta.nlink(),
        held_mask,
        named_mask,
    })
}

fn search(parent: &File, name: &CStr, target: Metadata) -> Probe<Scoped> {
    let fd = parent.as_raw_fd();
    let ordinary = open_at(fd, name, SEARCH).map_err(|raw| {
        Unavailable::new(
            "roster",
            format!("openat {name:?} errno"),
            Shortfall::Access(raw),
        )
    })?;
    assert_eq!(held(ordinary.as_raw_fd()), target, "search {name:?}");
    match audit::scoped_probe(fd, name) {
        Ok(found) => {
            assert_eq!(found, target, "scoped {name:?}");
            Ok(Scoped::Opened)
        },
        Err(raw) if native::unsupported(raw) => Ok(Scoped::Fallback(raw)),
        Err(raw) => Err(Unavailable::new(
            "roster",
            format!("openat2 {name:?} errno"),
            Shortfall::Access(raw),
        )),
    }
}

fn enumerate(path: &Path, parent: &File, child: &str) -> Probe<()> {
    let access = |e: io::Error| {
        Unavailable::new(
            "roster",
            format!("enumerate {path:?} errno"),
            Shortfall::Access(e.raw_os_error().expect("read_dir errno")),
        )
    };
    let mut found = false;
    for entry in fs::read_dir(path).map_err(access)? {
        let entry = entry.map_err(access)?;
        if entry.file_name() == child {
            assert_eq!(path_stat(path), held(parent.as_raw_fd()));
            found = true;
        }
    }
    assert!(found, "roster enumeration of {path:?} did not find {child}");
    Ok(())
}

fn missing(fd: RawFd, name: &CStr, flags: i32) -> Probe<i32> {
    let raw = audit::probe(fd, name, flags, audit::DUAL)
        .err()
        .unwrap_or_else(|| panic!("declared-gap statx {name:?} succeeded, need ENOENT"));
    if raw != libc::ENOENT {
        return Err(Unavailable::new(
            "declared-gap",
            format!("statx {name:?} errno, need ENOENT"),
            Shortfall::Access(raw),
        ));
    }
    Ok(raw)
}

fn name_max(fd: RawFd) -> Probe<usize> {
    let observed = match native::name_limit(|| unsafe { libc::fpathconf(fd, libc::_PC_NAME_MAX) }) {
        ManifestNameLimit::Bytes(n) if n >= MIN_NAME => return Ok(n),
        ManifestNameLimit::Bytes(n) => Shortfall::NameMax(n as libc::c_long),
        ManifestNameLimit::Indeterminate => Shortfall::NameMax(-1),
        ManifestNameLimit::Unusable(n) => Shortfall::NameMax(n),
        ManifestNameLimit::Failed(raw) => Shortfall::NameError(raw),
    };
    Err(Unavailable::new(
        "declared-gap",
        "fpathconf(team, _PC_NAME_MAX) value/errno",
        observed,
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    objects: Inventory,
    flags: BTreeMap<RawFd, (i32, i32)>,
}

impl Snapshot {
    fn take(census: &Census) -> Self {
        Self::from_inventory(census.inventory())
    }

    fn from_inventory(objects: Inventory) -> Self {
        let flags = objects
            .keys()
            .map(|&fd| {
                let get = |cmd| {
                    let value = unsafe { libc::fcntl(fd, cmd) };
                    assert!(value >= 0, "roster fcntl({fd}, {cmd}) errno {}", errno());
                    value
                };
                (fd, (get(libc::F_GETFD), get(libc::F_GETFL)))
            })
            .collect();
        Self { objects, flags }
    }

    fn restored(&self, after: &Self) -> Check<()> {
        ensure!(
            self.objects == after.objects,
            "fd inventory changed from {:?} to {:?}",
            self.objects,
            after.objects
        );
        ensure!(
            self.flags == after.flags,
            "descriptor flags changed from {:?} to {:?}",
            self.flags,
            after.flags
        );
        Ok(())
    }
}

fn measure(
    t: &Layout,
    team: &File,
    census: &Census,
    nofile: Limits,
    baseline: &Snapshot,
) -> Probe<Measured> {
    let occupied = baseline.objects.len();
    let available = nofile.effective - occupied;
    if available < REQUIRED_SLOTS {
        return Err(Unavailable::new(
            "roster",
            "RLIMIT_NOFILE after fixture holds",
            Shortfall::Slots {
                effective: nofile.effective,
                occupied,
            },
        ));
    }
    let fd = team.as_raw_fd();
    let probes = (0..REQUIRED_SLOTS)
        .map(|_| {
            open_at(fd, c".", SEARCH).map_err(|raw| {
                Unavailable::new(
                    "roster",
                    "simultaneous openat team errno",
                    Shortfall::Access(raw),
                )
            })
        })
        .collect::<Probe<Vec<_>>>()?;
    let extra = new_directories(&baseline.objects, &census.inventory());
    assert!(extra
        .values()
        .all(|&object| object == baseline.objects[&fd]));
    let simultaneous = extra.len();
    assert_eq!(simultaneous, REQUIRED_SLOTS);
    drop(probes);
    baseline
        .restored(&Snapshot::take(census))
        .expect("headroom probes");
    let euid = unsafe { libc::geteuid() };
    if euid == 0 {
        return Err(Unavailable::new(
            "roster",
            "geteuid",
            Shortfall::Owner(euid),
        ));
    }
    let mut stat = MaybeUninit::<libc::statfs>::uninit();
    assert_eq!(
        unsafe { libc::fstatfs(fd, stat.as_mut_ptr()) },
        0,
        "roster fstatfs(team) errno {}",
        errno()
    );
    let magic = unsafe { stat.assume_init() }.f_type;
    let root = t.repo.as_raw_fd();
    let base = t.nested.as_raw_fd();
    let repo_path = t.dir.path().join("repo");
    let team_path = repo_path.join("team");
    let bin = File::from(open_at(fd, c"bin", SEARCH).map_err(|raw| {
        Unavailable::new("regular-popped", "openat bin errno", Shortfall::Access(raw))
    })?);
    let regular = File::from(
        open_at(
            bin.as_raw_fd(),
            c"plugin.py",
            libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
        .map_err(|raw| {
            Unavailable::new(
                "regular-popped",
                "openat plugin.py errno",
                Shortfall::Access(raw),
            )
        })?,
    );
    let parent = held(fd);
    let repo = witness(
        &t.repo,
        libc::AT_FDCWD,
        &cstr(repo_path.as_os_str().as_bytes()),
        parent,
    )?;
    let team_witness = witness(team, root, c"team", parent)?;
    let nested = witness(&t.nested, fd, c"nested", parent)?;
    let bin_witness = witness(&bin, fd, c"bin", parent)?;
    let regular_witness = witness(&regular, bin.as_raw_fd(), c"plugin.py", parent)?;
    let NativeAttachment::Mount { kind, id } = parent.attachment else {
        panic!("roster missing team mount")
    };
    let kind = match kind {
        MountIdKind::Unique => Mount::Unique,
        MountIdKind::Ordinary => Mount::Ordinary,
    };
    let scoped_team_nested_bin = [
        search(&t.repo, c"team", parent)?,
        search(team, c"nested", held(base))?,
        search(team, c"bin", held(bin.as_raw_fd()))?,
    ];
    enumerate(&repo_path, &t.repo, "team")?;
    enumerate(&team_path, team, "nested")?;
    let followed_mask = statx(
        "regular-popped",
        base,
        &cstr(POPPED),
        0,
        held(regular.as_raw_fd()),
    )?;
    let gap_whole_errno = missing(base, &cstr(outputs::GAP), 0)?;
    let gap_nofollow_errno = missing(fd, c"missing", NOFOLLOW)?;
    Ok(Measured {
        filesystem_magic: format!("{magic:#x}"),
        device: parent.device,
        euid,
        egid: unsafe { libc::getegid() },
        mount: (kind, id),
        repo,
        team: team_witness,
        nested,
        bin: bin_witness,
        regular: regular_witness,
        searched: true,
        enumerated_team_and_nested: true,
        followed_mask,
        gap_whole_errno,
        gap_nofollow_errno,
        name_max: name_max(fd)?,
        scoped_team_nested_bin,
        nofile,
        occupied,
        available,
        required: REQUIRED_SLOTS,
        simultaneous,
    })
}

// Keep the native dispatch order before Monitor coalesces a scoped failure
// with its ordinary retry for the legacy work-budget tests.
struct Dispatch {
    event: usize,
    parent: Metadata,
    operation: NativeOperation,
    request: RequestRecord,
    result: Observation,
}

pub(super) struct Capture {
    pub(super) team: RawFd,
    calls: RefCell<Vec<Dispatch>>,
    spare: Cell<usize>,
    resources: Cell<Option<Resources>>,
}

impl Capture {
    pub(super) fn dispatched(
        &self,
        event: usize,
        parent: Metadata,
        request: Request<'_>,
        reply: &NativeResult,
    ) {
        self.calls.borrow_mut().push(Dispatch {
            event,
            parent,
            operation: request.call.operation(),
            request: request.into(),
            result: observe(reply),
        });
    }

    pub(super) fn headroom(&self, live: &Inventory, with_probes: &Inventory) {
        let extra = new_directories(live, with_probes);
        let parent = live[&self.team];
        assert!(extra.values().all(|&object| object == parent));
        self.spare.set(extra.len());
    }

    pub(super) fn finished(&self, monitor: &Monitor<'_>) {
        let script = monitor.script;
        assert!(
            matches!(script.reads, Reads::Real)
                && !script.force_scoped
                && script.change.is_none()
                && script.blocked_open.is_none()
        );
        assert!(monitor.raw.get() > 0 && monitor.changes.get() == 0);
        assert_eq!(monitor.dropped.get(), 0);
        assert!(monitor.unsupported.get().is_none());
        assert!(
            self.resources
                .replace(Some(Resources {
                    peak: monitor.peak.get(),
                    spare: self.spare.get(),
                    acquired: monitor.acquired.get(),
                    released: monitor.released.get(),
                    transferred: monitor.transfers.get(),
                    closed: monitor.closed.get(),
                }))
                .is_none(),
            "more than one validation per case"
        );
    }

    fn observations(
        &self,
        tree: &Layout,
        operand: &str,
        events: &[Event],
        scoped: &[ScopedAttempt],
    ) -> Vec<Hit> {
        let base = tree.nested.as_raw_fd();
        let root = tree.repo.as_raw_fd();
        let team = held(self.team);
        let bin = tree.stat("repo/team/bin");
        let regular = tree.stat("repo/team/bin/plugin.py");
        let calls = self.calls.borrow();
        let mut proofs = scoped.iter();
        let mut hits = Vec::new();
        let mut attempts = events
            .iter()
            .enumerate()
            .filter(|(_, e)| e.attempt.is_some());
        for (at, call) in calls.iter().enumerate() {
            let e = &events[call.event];
            let site = &e.site;
            let attempt = e.attempt();
            assert!(!e.comparison);
            assert_eq!(call.request, attempt.request);
            let failed_scope = call.operation == NativeOperation::ScopedOpen
                && matches!(call.result, Observation::Error(_));
            if failed_scope {
                assert_eq!(call.result, Observation::Error(e.unsupported.unwrap()));
                let retry = &calls[at + 1];
                assert_eq!(
                    (retry.operation, retry.event, retry.parent),
                    (NativeOperation::OpenAt, call.event, call.parent)
                );
            } else {
                assert_eq!(attempts.next().unwrap().0, call.event);
                attempt.genuine(call.result);
            }
            let fact = match site.operation {
                Op::WholeStat => {
                    assert_eq!(call.request, full_request(base, &cstr(operand)).into());
                    assert_eq!(call.parent, held(base));
                    assert_eq!(
                        call.result,
                        if operand == POPPED {
                            Observation::Metadata(regular)
                        } else {
                            Observation::Error(libc::ENOENT)
                        }
                    );
                    Fact::Whole
                },
                Op::TerminalNamedStat => {
                    assert_eq!(
                        call.request.call,
                        CallRecord::StatAt(c"plugin.py".into(), NOFOLLOW)
                    );
                    assert_eq!(call.parent, bin);
                    assert_eq!(site.from, Some(bin));
                    assert_eq!(call.result, Observation::Metadata(regular));
                    Fact::Terminal
                },
                Op::ForwardNamedStat
                    if site.absence_check.is_some() || site.name.as_deref() == Some(c"missing") =>
                {
                    assert_eq!(
                        call.request.call,
                        CallRecord::StatAt(c"missing".into(), NOFOLLOW)
                    );
                    assert_eq!(call.parent, team);
                    assert_eq!(site.from, Some(team));
                    assert_eq!(call.result, Observation::Error(libc::ENOENT));
                    match site.absence_check.unwrap() {
                        AbsenceCheck::Candidate => Fact::Candidate,
                        AbsenceCheck::ReplayCandidate => Fact::ReplayCandidate,
                        AbsenceCheck::Recheck => Fact::Recheck,
                    }
                },
                Op::Liveness => {
                    assert_eq!(call.request.call, CallRecord::Liveness);
                    let Observation::Liveness(object, links) = call.result else {
                        panic!("missing liveness")
                    };
                    assert!(links > 0);
                    assert_eq!(object.object(), call.parent.object());
                    if call.request.fd == base {
                        Fact::LiveBase
                    } else if call.request.fd == root {
                        Fact::LiveRoot
                    } else {
                        assert_eq!(call.parent, team);
                        Fact::LiveParent
                    }
                },
                Op::NameMax => {
                    assert_eq!(call.request.call, CallRecord::NameMax);
                    assert_eq!(call.parent, team);
                    let Observation::NameMax(ManifestNameLimit::Bytes(n)) = call.result else {
                        panic!("unusable name limit")
                    };
                    Fact::NameMax(n)
                },
                Op::ForwardSearchOpen if site.side == Rooted => {
                    let name = site.name.as_deref().unwrap();
                    let (edge, from, to) = match name.to_bytes() {
                        b"team" => (Edge::Team, held(root), team),
                        b"nested" => (Edge::Nested, team, held(base)),
                        b"bin" => (Edge::Bin, team, bin),
                        _ => panic!("unexpected rooted edge {name:?}"),
                    };
                    assert_eq!(call.parent, from);
                    assert_eq!(site.named, Some(to));
                    if call.operation == NativeOperation::ScopedOpen {
                        let proof = proofs.next().expect("missing scoped proof");
                        assert_eq!(
                            (
                                proof.stage,
                                proof.position,
                                proof.recovered_prefix,
                                proof.name.as_c_str()
                            ),
                            (site.stage, site.position, site.recovered_prefix, name)
                        );
                        assert_eq!(proof.errno, e.unsupported);
                        let result = match call.result {
                            Observation::Error(raw) if native::unsupported(raw) => {
                                Scoped::Fallback(raw)
                            },
                            Observation::Directory(_) if proof.errno.is_none() => Scoped::Opened,
                            _ => panic!("scoped result disagrees with {proof:?}"),
                        };
                        Fact::ScopedOpen(edge, result)
                    } else {
                        assert_eq!(call.operation, NativeOperation::OpenAt);
                        assert!(
                            e.unsupported.is_some()
                                && matches!(call.result, Observation::Directory(_))
                        );
                        Fact::Retry(edge)
                    }
                },
                _ => continue,
            };
            let stage = match site.stage {
                Initial => Stage::Initial,
                Closing => Stage::Closing,
            };
            let side = match site.side {
                Original => Side::Original,
                Rooted => Side::Rooted,
                Recovery => panic!("unexpected recovery {fact:?}"),
            };
            hits.push((at, stage, side, fact));
        }
        assert!(attempts.next().is_none() && proofs.next().is_none());
        hits
    }
}

fn joins(tree: &Layout, endpoint: Metadata, joins: &[ManifestPathJoin]) {
    for stage in [Initial, Closing] {
        for (kind, expected) in [
            (Join::RootArrival, held(tree.repo.as_raw_fd())),
            (Join::RecoveredBase, held(tree.nested.as_raw_fd())),
            (Join::TerminalParent, endpoint),
        ] {
            assert!(
                joins.iter().any(|j| j.stage == stage
                    && j.kind == kind
                    && j.expected == expected
                    && j.observed == expected),
                "{stage:?} {kind:?}"
            );
        }
    }
}

fn execute(
    tree: &Layout,
    team: &File,
    census: &mut Census,
    m: &Measured,
    baseline: &Snapshot,
) -> Vec<Record> {
    let mut records = Vec::new();
    for (id, operand) in [("regular-popped", POPPED), ("declared-gap", outputs::GAP)] {
        census.capture = Some(Capture {
            team: team.as_raw_fd(),
            calls: RefCell::default(),
            spare: Cell::default(),
            resources: Cell::default(),
        });
        let capture = census.capture.as_ref().unwrap();
        let (outcome, dispatches) = if operand == POPPED {
            let run = Case::new(census, &tree.nested, &tree.repo, operand).control();
            assert_replay(&run);
            let proof = run.confirmed();
            assert_eq!(names(&proof.recovered), [c"team", c"nested"]);
            assert_eq!(names(&proof.endpoint), [c"team", c"bin"]);
            assert_eq!(proof.root, held(tree.repo.as_raw_fd()));
            assert_eq!(proof.original.base, held(tree.nested.as_raw_fd()));
            assert_eq!(proof.original.terminal_parent, tree.stat("repo/team/bin"));
            assert_eq!(proof.original.named.inode, m.regular.inode);
            assert_eq!(proof.original.named, tree.stat("repo/team/bin/plugin.py"));
            assert!(run.absence.is_none());
            joins(tree, tree.stat("repo/team/bin"), &proof.joins);
            (
                Expected::Confirmed,
                capture.observations(tree, operand, &run.events, &proof.scoped),
            )
        } else {
            let manifest = outputs::manifest(operand);
            let trace = outputs::trace(census, tree, &manifest, LIMIT, Script::default());
            outputs::control(&trace);
            outputs::check_output(
                &trace.result,
                &tree.nested,
                &tree.repo,
                operand,
                capture.team,
                "missing",
                m.name_max,
            );
            let Verdict::BuildOutput { proof, .. } = &trace.result.outcome else {
                panic!("declared-gap not admitted")
            };
            let Some(super::super::ManifestPathAbsence::Missing(absent)) = &trace.result.absence
            else {
                panic!("declared-gap missing evidence");
            };
            assert_eq!(absent.repeated_whole.native, NativeOperation::Statx);
            assert_eq!(absent.repeated_whole.statx_errno, None);
            assert_eq!(absent.initial.candidate, absent.repeated_whole);
            joins(tree, held(capture.team), &proof.joins);
            (
                Expected::MissingBuildOutput,
                capture.observations(tree, operand, &trace.events, &proof.scoped),
            )
        };
        baseline.restored(&Snapshot::take(census)).expect(id);
        records.push(Record {
            id: id.into(),
            operand: operand.into(),
            kind: Provenance::Native,
            outcome,
            dispatches,
            resources: capture.resources.get().expect("Monitor::finish"),
            status: Status::Complete,
            restored: true,
        });
        census.capture = None;
    }
    records
}

fn fixture(tree: &Layout, census: &mut Census, limits: Limits) -> Probe<(Measured, Vec<Record>)> {
    let team =
        File::open(tree.dir.path().join("repo/team")).map_err(|e| setup("open repo/team", e))?;
    let baseline = Snapshot::take(census);
    let measured = measure(tree, &team, census, limits, &baseline);
    baseline
        .restored(&Snapshot::take(census))
        .expect("release all preflight probes");
    let measured = measured?;
    measured.check().expect("roster preflight");
    let records = execute(tree, &team, census, &measured, &baseline);
    Ok((measured, records))
}

fn child() -> (Preflight, Vec<Record>) {
    let inherited = Census::limits().expect("roster getrlimit NOFILE");
    let mut census =
        Census::cap(inherited, inherited.rlim_cur.min(64)).expect("roster setrlimit NOFILE");
    let effective = Census::limits().expect("roster read back NOFILE");
    assert_eq!(effective.rlim_cur, inherited.rlim_cur.min(64));
    assert_eq!(effective.rlim_max, inherited.rlim_max);
    let limits = Limits {
        soft: inherited.rlim_cur,
        hard: inherited.rlim_max,
        effective: effective.rlim_cur as usize,
    };
    let outer = Snapshot::take(&census);
    let result = match Layout::try_new() {
        Ok(tree) => {
            let result = fixture(&tree, &mut census, limits);
            let dir = tree.dir;
            drop((
                tree.repo,
                tree.nested,
                tree.tools,
                tree.branch,
                tree.unrelated,
                tree.selected,
            ));
            dir.close().expect("roster tempdir cleanup");
            result
        },
        Err((op, error)) => Err(setup(op, error)),
    };
    outer
        .restored(&Snapshot::take(&census))
        .expect("outer roster teardown");
    match result {
        Ok((m, records)) => (Preflight::Measured(m), records),
        Err(problem) => (Preflight::Unavailable(problem), Vec::new()),
    }
}

// The child owns stderr. Only the parent publishes a validated report.
#[derive(Serialize, Deserialize)]
enum Line {
    Preflight(Preflight),
    Case(Record),
    MatrixCase(matrix::Row),
    DirectoryCase(Box<directory::Row>),
    Restored,
}

fn encode(preflight: &Preflight, records: &[Record], rows: &[matrix::Row]) -> Check<String> {
    let mut output = String::new();
    let mut header = preflight.clone();
    let directory = match &mut header {
        Preflight::Directory(suite) => std::mem::take(&mut suite.rows),
        _ => Vec::new(),
    };
    for line in std::iter::once(Line::Preflight(header))
        .chain(
            directory
                .into_iter()
                .map(|r| Line::DirectoryCase(Box::new(r))),
        )
        .chain(records.iter().cloned().map(Line::Case))
        .chain(rows.iter().cloned().map(Line::MatrixCase))
        .chain(std::iter::once(Line::Restored))
    {
        output.push_str(PREFIX);
        output.push_str(&serde_json::to_string(&line).context("encode roster line")?);
        output.push('\n');
    }
    Ok(output)
}

fn receive(invocation: Invocation, success: bool, stderr: &[u8]) -> Check<String> {
    ensure!(success, "roster child failed");
    let report = std::str::from_utf8(stderr).context("invalid roster bytes")?;
    let mut preflight = None;
    let mut records = Vec::new();
    let mut rows = Vec::new();
    let mut restored = false;
    for (i, line) in report.lines().enumerate() {
        let body = line.strip_prefix(PREFIX).context("missing roster prefix")?;
        let entry = serde_json::from_str(body)
            .with_context(|| format!("malformed roster line {}", i + 1))?;
        match entry {
            Line::Preflight(p) if i == 0 => preflight = Some(p),
            Line::DirectoryCase(row) if !restored => {
                let Some(Preflight::Directory(suite)) = &mut preflight else {
                    bail!("unexpected directory case")
                };
                suite.rows.push(*row);
            },
            Line::Case(record) if preflight.is_some() && !restored => records.push(record),
            Line::MatrixCase(row) if preflight.is_some() && !restored => rows.push(row),
            Line::Restored if preflight.is_some() && !restored => restored = true,
            _ => bail!("unexpected roster line {}", i + 1),
        }
    }
    ensure!(restored, "missing final restoration");
    let preflight = preflight.context("missing roster preflight")?;
    let canonical = encode(&preflight, &records, &rows)?;
    ensure!(
        canonical == report,
        "truncated or noncanonical roster report"
    );
    verify(invocation, &preflight, &records, &rows, restored)?;
    if let Preflight::Unavailable(problem) = preflight {
        return Ok(format!(
            "manifest roster unavailable, no completed cases: {}\n",
            problem.reason()?
        ));
    }
    Ok(canonical)
}

pub(super) fn run() {
    let full = format!("{CASE_PREFIX}linux_native_evidence_roster");
    let guarded = std::env::var("YINZ_REQUIRE_MANIFEST_PATH_FIXTURES").as_deref() == Ok("1");
    let invocation = ordinary(guarded);
    let Some(output) = isolated_child(&full) else {
        let (preflight, records) = child();
        verify(invocation, &preflight, &records, &[], true).expect("child roster");
        eprint!(
            "{}",
            encode(&preflight, &records, &[]).expect("child roster encoding")
        );
        return;
    };
    let report =
        receive(invocation, output.status.success(), &output.stderr).unwrap_or_else(|error| {
            let diagnostics = String::from_utf8_lossy(&output.stderr)
                .lines()
                .filter(|line| !line.contains(PREFIX))
                .collect::<Vec<_>>()
                .join("\n");
            panic!("{full} child {}: {error:#}\n{diagnostics}", output.status);
        });
    eprint!("{report}");
}

// Inert controls. No native observations, changes to limits or live descriptors.
fn modeled(fallback: bool) -> (Measured, Vec<Record>) {
    let witness = |inode, mode| Witness {
        inode,
        mode,
        owner: 1000,
        links: 1,
        held_mask: audit::DUAL,
        named_mask: audit::DUAL,
    };
    let mut m = Measured {
        filesystem_magic: "0x1".into(),
        device: 1,
        euid: 1000,
        egid: 1000,
        mount: (Mount::Unique, 1),
        repo: witness(1, libc::S_IFDIR),
        team: witness(2, libc::S_IFDIR),
        nested: witness(3, libc::S_IFDIR),
        bin: witness(4, libc::S_IFDIR),
        regular: witness(5, libc::S_IFREG),
        searched: true,
        enumerated_team_and_nested: true,
        followed_mask: audit::DUAL,
        gap_whole_errno: libc::ENOENT,
        gap_nofollow_errno: libc::ENOENT,
        name_max: 255,
        scoped_team_nested_bin: [Scoped::Opened; 3],
        nofile: Limits {
            soft: 128,
            hard: 128,
            effective: 64,
        },
        occupied: 10,
        available: 54,
        required: REQUIRED_SLOTS,
        simultaneous: REQUIRED_SLOTS,
    };
    use Edge::{Bin, Nested, Team};
    use Fact::*;
    use Side::{Original, Rooted};
    let mut regular = Vec::new();
    let mut gap = Vec::new();
    let team = if fallback {
        Scoped::Fallback(libc::ENOSYS)
    } else {
        Scoped::Opened
    };
    m.scoped_team_nested_bin[0] = team;
    for pass in [Stage::Initial, Stage::Closing] {
        let hit = |hits: &mut Vec<Hit>, side, fact| hits.push((hits.len(), pass, side, fact));
        hit(&mut regular, Original, Whole);
        hit(&mut regular, Original, Terminal);
        let candidate = if pass == Stage::Initial {
            Candidate
        } else {
            ReplayCandidate
        };
        for fact in [
            Whole,
            candidate,
            Recheck,
            LiveBase,
            LiveParent,
            NameMax(255),
        ] {
            hit(&mut gap, Original, fact)
        }
        hit(&mut gap, Rooted, LiveRoot);
        for hits in [&mut regular, &mut gap] {
            hit(hits, Rooted, ScopedOpen(Team, team));
            if fallback {
                hit(hits, Rooted, Retry(Team))
            }
            hit(hits, Rooted, ScopedOpen(Nested, Scoped::Opened));
            hit(hits, Rooted, ScopedOpen(Team, team));
            if fallback {
                hit(hits, Rooted, Retry(Team))
            }
        }
        hit(&mut regular, Rooted, ScopedOpen(Bin, Scoped::Opened));
        hit(&mut regular, Rooted, Terminal);
        for fact in [LiveParent, ReplayCandidate, Recheck, NameMax(255)] {
            hit(&mut gap, Rooted, fact)
        }
    }
    let record = |id: &str, operand: &str, outcome, dispatches| Record {
        id: id.into(),
        operand: operand.into(),
        outcome,
        dispatches,
        kind: Provenance::Modeled,
        status: Status::Complete,
        restored: true,
        resources: Resources {
            peak: 3,
            spare: 8,
            acquired: 20,
            released: 20,
            transferred: 2,
            closed: 2,
        },
    };
    (
        m,
        vec![
            record(
                "regular-popped",
                "../bin/plugin.py",
                Expected::Confirmed,
                regular,
            ),
            record(
                "declared-gap",
                "../missing/output",
                Expected::MissingBuildOutput,
                gap,
            ),
        ],
    )
}

pub(super) fn accounting() {
    let (m, records) = modeled(false);
    let p = Preflight::Measured(m);
    let check = |rows: &[Record]| verify(CONTROL, &p, rows, &[], true);
    check(&records).unwrap();
    let report = encode(&p, &records, &[]).unwrap();
    assert_eq!(receive(CONTROL, true, report.as_bytes()).unwrap(), report);
    assert!(verify(CONTROL, &p, &records, &[], false).is_err());
    assert!(check(&[]).is_err());

    let reject_rows = |rows: &[Record]| {
        let error = check(rows).unwrap_err().to_string();
        let report = encode(&p, rows, &[]).unwrap();
        assert_eq!(
            receive(CONTROL, true, report.as_bytes())
                .unwrap_err()
                .to_string(),
            error
        );
        error
    };
    assert_eq!(
        reject_rows(&records[1..]),
        r#"missing cases {"regular-popped"}"#
    );
    assert_eq!(
        reject_rows(&records[..1]),
        r#"missing cases {"declared-gap"}"#
    );

    let reject = |change: fn(&mut Vec<Record>)| {
        let mut rows = records.clone();
        change(&mut rows);
        reject_rows(&rows)
    };
    assert_eq!(
        reject(|v| v.swap(0, 1)),
        "out-of-order ordinary case declared-gap"
    );
    reject(|v| v.push(v[0].clone()));
    reject(|v| v[1] = v[0].clone());
    reject(|v| {
        let mut extra = v[1].clone();
        extra.id = "extra".into();
        v.push(extra);
    });
    reject(|v| v[0].status = Status::Failed);
    reject(|v| v[0].status = Status::Incomplete);
    reject(|v| v[0].operand = outputs::GAP.into());
    reject(|v| v[1].kind = Provenance::Native);
    reject(|v| v[0].outcome = Expected::MissingBuildOutput);
    reject(|v| {
        v[0].dispatches.pop();
    });
    reject(|v| v[0].dispatches[1].0 = v[0].dispatches[0].0);
    reject(|v| v[0].dispatches[0].0 = LIMIT);
    reject(|v| v[1].dispatches.swap(1, 2));
    reject(|v| v[1].dispatches[1].1 = Stage::Closing);
    reject(|v| v[1].dispatches[1].2 = Side::Rooted);
    reject(|v| v[1].dispatches[1].3 = Fact::ReplayCandidate);
    reject(|v| v[1].dispatches[5].3 = Fact::NameMax(254));
    reject(|v| v[0].restored = false);
    reject(|v| v[0].resources.closed -= 1);
    reject(|v| v[1].resources.released -= 1);
    reject(|v| v[0].resources.spare -= 1);

    assert!(!report.contains("Native"));
    assert!(receive(CONTROL, true, &[]).is_err());
    assert!(receive(ordinary(false), true, report.as_bytes()).is_err());
    assert!(receive(CONTROL, false, report.as_bytes()).is_err());
    for malformed in [
        String::new(),
        format!("{PREFIX}invalid\n"),
        format!("noise{report}"),
        format!("{report}{report}"),
        report.trim_end().into(),
        report.lines().skip(1).collect::<Vec<_>>().join("\n"),
        report.replace(&format!("{PREFIX}\"Restored\"\n"), ""),
        report.replace("\"restored\":true", "\"restored\":true,\"extra\":1"),
    ] {
        assert!(receive(CONTROL, true, malformed.as_bytes()).is_err());
    }

    let before = Snapshot {
        objects: BTreeMap::from([(
            4,
            Metadata {
                file_type: libc::S_IFDIR,
                device: 1,
                inode: 2,
                attachment: NativeAttachment::Object,
            },
        )]),
        flags: BTreeMap::from([(4, (libc::FD_CLOEXEC, libc::O_RDONLY))]),
    };
    before.restored(&before).unwrap();
    let mut after = before.clone();
    after.objects.get_mut(&4).unwrap().inode += 1;
    assert!(before.restored(&after).is_err());
    let mut after = before.clone();
    after.flags.insert(4, (0, libc::O_RDONLY));
    assert!(before.restored(&after).is_err());
    after.flags.insert(4, (libc::FD_CLOEXEC, libc::O_NONBLOCK));
    assert!(before.restored(&after).is_err());
}

fn setup_diagnostics() {
    for raw in [libc::EROFS, libc::ENOSPC, libc::EDQUOT, libc::EACCES] {
        let source = io::Error::from_raw_os_error(raw);
        let message = format!("{source} at path /fixture");
        let wrapped = io::Error::new(source.kind(), message.clone());
        assert_eq!(wrapped.raw_os_error(), None);
        let p = Preflight::Unavailable(setup("tempdir", wrapped));
        let report = encode(&p, &[], &[]).unwrap();
        let diagnostic = receive(ordinary(false), true, report.as_bytes()).unwrap();
        let guarded = receive(ordinary(true), true, report.as_bytes()).unwrap_err();
        for diagnostic in [diagnostic, guarded.to_string()] {
            for detail in [
                "unavailable",
                "roster setup tempdir",
                &message,
                "need writable",
            ] {
                assert!(diagnostic.contains(detail), "{diagnostic}");
            }
            assert!(!diagnostic.contains(PREFIX));
        }
        assert!(verify(ordinary(false), &p, &[], &[], false).is_err());
    }

    let unexpected = io::Error::other("unexpected failure at path /fixture");
    let p = Preflight::Unavailable(setup("tempdir", unexpected));
    let report = encode(&p, &[], &[]).unwrap();
    for guarded in [false, true] {
        let error = receive(ordinary(guarded), true, report.as_bytes()).unwrap_err();
        assert!(error
            .to_string()
            .contains("setup tempdir: unexpected failure at path /fixture"));
    }

    // A raw errno remains authoritative even when its kind is PermissionDenied.
    let raw = |code| setup("open repo/team", io::Error::from_raw_os_error(code));
    assert!(raw(libc::EMFILE).reason().is_ok());
    assert!(raw(libc::EPERM).reason().is_err());
}

pub(super) fn diagnostics() {
    setup_diagnostics();
    let (m, records) = modeled(false);
    verify(
        CONTROL,
        &Preflight::Measured(m.clone()),
        &records,
        &[],
        true,
    )
    .unwrap();
    for (op, observed) in [
        ("statx errno", Shortfall::Statx(libc::ENOSYS)),
        ("statx mask", Shortfall::Mask(0x101)),
        ("fpathconf", Shortfall::NameMax(-1)),
        ("fpathconf errno", Shortfall::NameError(libc::EINVAL)),
        (
            "NOFILE",
            Shortfall::Slots {
                effective: 20,
                occupied: 10,
            },
        ),
        ("setup errno", Shortfall::Setup(libc::EROFS)),
    ] {
        let p = Preflight::Unavailable(Unavailable::new("declared-gap", op, observed));
        let report = encode(&p, &[], &[]).unwrap();
        let diagnostic = receive(ordinary(false), true, report.as_bytes()).unwrap();
        for word in ["unavailable", "declared-gap", op, "observed", "need"] {
            assert!(diagnostic.contains(word), "{diagnostic}");
        }
        assert!(!diagnostic.contains(PREFIX));
        assert!(receive(ordinary(true), true, report.as_bytes()).is_err());
        let mixed = encode(&p, &records, &[]).unwrap();
        for error in [
            verify(ordinary(false), &p, &records, &[], true).unwrap_err(),
            receive(ordinary(false), true, mixed.as_bytes()).unwrap_err(),
        ] {
            assert_eq!(error.to_string(), "unavailable mixed with case records");
        }
        assert!(verify(ordinary(false), &p, &[], &[], false).is_err());
    }
    for observed in [
        Shortfall::Statx(libc::EIO),
        Shortfall::Mask(audit::DUAL),
        Shortfall::NameMax(255),
        Shortfall::Slots {
            effective: 64,
            occupied: 10,
        },
    ] {
        let p = Preflight::Unavailable(Unavailable::new("roster", "probe", observed));
        assert!(verify(ordinary(false), &p, &[], &[], true).is_err());
    }
    let reject = |change: fn(&mut Measured)| {
        let mut bad = m.clone();
        change(&mut bad);
        assert!(verify(CONTROL, &Preflight::Measured(bad), &records, &[], true).is_err());
    };
    reject(|m| m.team.held_mask = 0x101);
    reject(|m| m.team.named_mask = 0x1101);
    reject(|m| m.enumerated_team_and_nested = false);
    reject(|m| m.team.links = 0);
    reject(|m| m.name_max = 0);
    reject(|m| m.simultaneous -= 1);
    reject(|m| m.scoped_team_nested_bin[0] = Scoped::Fallback(libc::EIO));

    let (fallback, mut retried) = modeled(true);
    let p = Preflight::Measured(fallback);
    verify(CONTROL, &p, &retried, &[], true).unwrap();
    let report = encode(&p, &retried, &[]).unwrap();
    assert_eq!(receive(CONTROL, true, report.as_bytes()).unwrap(), report);
    retried[1]
        .dispatches
        .retain(|hit| !matches!(hit.3, Fact::Retry(_)));
    for bad in [&records, &retried] {
        let error = verify(CONTROL, &p, bad, &[], true).unwrap_err();
        assert!(error.to_string().contains("dispatches"));
        let report = encode(&p, bad, &[]).unwrap();
        assert_eq!(
            receive(CONTROL, true, report.as_bytes())
                .unwrap_err()
                .to_string(),
            error.to_string()
        );
    }
}
