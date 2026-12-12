//! Point-in-time named confirmation. All validation handles are temporary.
use super::*;
use std::{collections::HashMap, os::fd::IntoRawFd, ptr::NonNull};
use ManifestPathStep as Step;
use NativePathMetadata as Tuple;
use ValidationOperation as Op;
use ValidationReason as Reason;
use ValidationSide::*;
use ValidationStage::*;

const WORK_LIMIT: usize = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidationStage {
    Initial,
    Closing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidationSide {
    Original,
    Recovery,
    Rooted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidationOperation {
    WholeStat,
    QualificationOpen,
    QualificationHeldStat,
    LinkRead,
    LinkRecheck,
    RestartOpen,
    RestartHeldStat,
    PushTarget,
    TargetComponent,
    Resume,
    Replay,
    CopyEndpointName,
    CopyScopedName,
    BaseHeldStat,
    RootHeldStat,
    ForwardNamedStat,
    ForwardSearchOpen,
    ForwardHeldStat,
    ParentSearchOpen,
    ParentHeldStat,
    TerminalNamedStat,
    ReadableOpen,
    Adopt,
    Read,
    ScanEntry,
    CopyEntry,
    MatchEntry,
    CopyRecovered,
    CopyRecoveredSite,
    Liveness,
    NameMax,
    Suffix,
    DeclarationBytes,
    EntryNamedStat,
    Join(ManifestJoinKind),
}

impl From<ManifestPathPhase> for Op {
    fn from(phase: ManifestPathPhase) -> Self {
        use ManifestPathPhase::*;
        match phase {
            BaseHeldStat => Self::BaseHeldStat,
            ForwardNamedStat => Self::ForwardNamedStat,
            ForwardSearchOpen => Self::ForwardSearchOpen,
            ForwardHeldStat => Self::ForwardHeldStat,
            ParentSearchOpen => Self::ParentSearchOpen,
            ParentHeldStat => Self::ParentHeldStat,
            TerminalNamedStat => Self::TerminalNamedStat,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidationReason {
    Native,
    Evidence(EvidenceGap),
    Changed,
    LostBinding,
    Exhausted,
    NoMatchingEntry,
    InvalidRecord,
    Detached,
    ListedThenMissing,
    RepeatedBinding,
    RepeatedParent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestJoinKind {
    OriginalParent,
    AncestryParent,
    /// A recovery entry named a child with a recorded original '..' hop.
    EntryParent,
    RecoveredParent,
    RootArrival,
    RecoveredRoot,
    RecoveredBase,
    TerminalParent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkComparison {
    RetryPrefix,
    Repeated,
    Closing,
}

/// Position in the original walk, counting links and directory transitions from zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginalPosition {
    pub index: usize,
    pub component: ManifestPathComponent,
}

/// The observations available at the operation that stopped the proof.
/// Positions and scan entry numbers are zero-based. A recovered name need
/// not have an original position. An unsuccessful syscall supplies no tuple.
#[derive(Clone, PartialEq, Eq)]
pub struct ManifestPathDiagnostic {
    pub stage: ValidationStage,
    pub side: ValidationSide,
    pub operation: ValidationOperation,
    pub reason: ValidationReason,
    /// Which no-follow lookup stopped a negative walk. The operation gives
    /// the role (ForwardNamedStat or TerminalNamedStat).
    pub absence_check: Option<AbsenceCheck>,
    /// Negative overlap during name recovery, independent of the sought child.
    pub listed_gap: Option<ManifestPathLinkRole>,
    pub errno: Option<i32>,
    pub native: Option<NativeOperation>,
    /// Separate from the errno of an actual whole-operand lookup failure.
    pub statx_errno: Option<i32>,
    /// The closing whole miss if a later negative observation stopped replay.
    pub repeated_whole: Option<ManifestNativeMiss>,
    pub scoped: Vec<ScopedAttempt>,
    pub position: usize,
    /// Search-only ancestry witness, separate from candidate name recovery.
    pub ancestry_witness: bool,
    /// Distinguishes the recovered-base walk from the endpoint walk.
    pub recovered_prefix: bool,
    /// The relation being named, even when the entry matched an unrelated
    /// original position in the same directory.
    pub recovering: Option<ManifestParentRelation>,
    /// Held evidence for a completed forward binding encountered again.
    pub original_held: Option<Tuple>,
    pub entry: Option<usize>,
    pub name: Option<CString>,
    pub original: Option<OriginalPosition>,
    /// Other original position involved in a repeat or a later named return.
    pub related: Option<OriginalPosition>,
    pub from: Option<Tuple>,
    pub named: Option<Tuple>,
    pub expected: Option<Tuple>,
    pub observed: Option<Tuple>,
    pub comparison: Option<ManifestJoinKind>,
    pub link_comparison: Option<LinkComparison>,
    pub expected_target: Option<ManifestLinkTarget>,
    pub observed_target: Option<ManifestLinkTarget>,
    /// Range within the active target, or the declaration during a suffix cutoff.
    pub target_range: Option<Range<usize>>,
}

impl fmt::Display for ManifestPathDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} {:?} {:?} at {} {:?} {:?} {:?} ({:?}), expected {:?}, observed {:?}, native {:?}, errno {:?}, auxiliary statx errno {:?}",
            self.stage,
            self.side,
            self.operation,
            self.position,
            self.original,
            self.related,
            self.name.as_ref().map(|n| Excerpt(n.to_bytes())),
            self.reason,
            self.expected,
            self.observed,
            self.native,
            self.errno,
            self.statx_errno
        )
    }
}

pub struct ManifestOriginalRoute {
    pub base: Tuple,
    pub steps: Vec<Step>,
    pub terminal_parent: Tuple,
    pub terminal: ManifestPathComponent,
    pub named: Tuple,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManifestParentRelation {
    pub child: Tuple,
    pub parent: Tuple,
}

#[derive(Clone)]
pub struct ManifestDirectoryEdge {
    pub name: CString,
    pub parent: Tuple,
    pub child: Tuple,
    pub original: Option<OriginalPosition>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManifestPathJoin {
    pub stage: ValidationStage,
    pub kind: ManifestJoinKind,
    pub position: usize,
    pub original_index: Option<usize>,
    /// The detecting forward position for an earlier explicit parent.
    pub related_index: Option<usize>,
    pub recovered_prefix: bool,
    pub expected: Tuple,
    pub observed: Tuple,
}

/// One rooted directory open. An unsupported result is retained even
/// if the ordinary retry or a later required observation fails.
#[derive(Clone, PartialEq, Eq)]
pub struct ScopedAttempt {
    pub stage: ValidationStage,
    pub recovered_prefix: bool,
    pub position: usize,
    pub name: CString,
    pub errno: Option<i32>,
}

impl fmt::Debug for ScopedAttempt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopedAttempt")
            .field("stage", &self.stage)
            .field("recovered_prefix", &self.recovered_prefix)
            .field("position", &self.position)
            .field("name", &Excerpt(self.name.to_bytes()))
            .field("errno", &self.errno)
            .finish()
    }
}

/// A root arrival is the number of completed original transitions (zero for the base).
/// Both routes run downward and exclude the separately retained terminal name.
pub struct ManifestPathProof {
    pub scoped: Vec<ScopedAttempt>,
    pub root: Tuple,
    pub original: ManifestOriginalRoute,
    pub arrival: Option<usize>,
    pub ancestry: Vec<ManifestParentRelation>,
    pub recovered: Vec<ManifestDirectoryEdge>,
    pub endpoint: Vec<ManifestDirectoryEdge>,
    pub joins: Vec<ManifestPathJoin>,
}

pub enum ManifestOutsideWitness {
    Departure {
        arrival: usize,
        departure: usize,
    },
    SelfParent {
        ancestry: Vec<ManifestParentRelation>,
    },
}

pub enum ManifestValidationOutcome<'fd> {
    Lookup,
    OriginalError(Box<ManifestPathDiagnostic>),
    Nonregular,
    /// Reserved for compatibility. Ordinary links are resolved during validation.
    LinkHandoff {
        named: Tuple,
        role: ManifestPathLinkRole,
        name: ManifestPathComponent,
        steps: Vec<Step>,
        parent: ManifestPathParent<'fd>,
    },
    Insufficient(Box<ManifestPathDiagnostic>),
    Contradiction(Box<ManifestPathDiagnostic>),
    Outside {
        root: Tuple,
        original: Box<ManifestOriginalRoute>,
        witness: ManifestOutsideWitness,
        joins: Vec<ManifestPathJoin>,
    },
    Confirmed(Box<ManifestPathProof>),
    /// Point-in-time negative evidence only. Never permission to create or launch.
    BuildOutput {
        original_error: Box<ManifestPathDiagnostic>,
        proof: Box<ManifestBuildProof>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbsenceCheck {
    Candidate,
    /// The candidate at the exact endpoint established by the first pass.
    ReplayCandidate,
    Recheck,
}

/// An actual ENOENT, including any failed statx before a followed fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManifestNativeMiss {
    pub native: NativeOperation,
    pub errno: i32,
    pub statx_errno: Option<i32>,
}

/// One walk to the first absent single name. No descriptor is retained.
#[derive(PartialEq, Eq)]
pub struct ManifestAbsentRoute {
    pub base: Tuple,
    pub steps: Vec<Step>,
    pub parent: Tuple,
    pub position: OriginalPosition,
    pub role: ManifestPathLinkRole,
    /// Required on Linux when the prefix contains a link.
    pub qualification: Option<ManifestNativeMiss>,
    pub candidate: ManifestNativeMiss,
    pub recheck: ManifestNativeMiss,
    pub limit: Option<ManifestNameLimit>,
}

#[derive(PartialEq, Eq)]
pub struct ManifestAbsenceProof {
    pub initial: ManifestAbsentRoute,
    pub repeated_whole: ManifestNativeMiss,
    pub closing: ManifestAbsentRoute,
}

#[derive(PartialEq, Eq)]
pub enum ManifestAbsenceUncertainty {
    /// A positive initial selection was followed by a whole-operand ENOENT.
    ClosingSelectionLost,
    Stopped(Box<ManifestPathDiagnostic>),
}

/// Supplemental evidence for a whole-operand ENOENT. By itself this never
/// authorizes creating a file or implies containment under the supplied root.
#[derive(PartialEq, Eq)]
pub enum ManifestPathAbsence {
    Missing(Box<ManifestAbsenceProof>),
    Dangling {
        /// Index of the link supplying the absent component in each route.
        link: usize,
        proof: Box<ManifestAbsenceProof>,
    },
    Uncertain(ManifestAbsenceUncertainty),
}

impl fmt::Display for ManifestAbsentRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = &self.position.component;
        write!(
            f,
            "{:?} {:?} at {} in {:?}",
            self.role,
            Excerpt(name.as_bytes()),
            self.position.index,
            name.origin()
        )
    }
}

impl fmt::Display for ManifestAbsenceProof {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.initial.fmt(f)
    }
}

impl fmt::Display for ManifestAbsenceUncertainty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ClosingSelectionLost => f.write_str("ClosingSelectionLost"),
            Self::Stopped(d) => write!(
                f,
                "{:?} {:?} {:?} {:?} at {} {:?}, native {:?}, errno {:?}, auxiliary statx errno {:?}",
                d.stage,
                d.side,
                d.operation,
                d.absence_check,
                d.position,
                d.reason,
                d.native,
                d.errno,
                d.statx_errno
            ),
        }
    }
}

impl fmt::Display for ManifestPathAbsence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(p) => write!(f, "Missing {p}"),
            Self::Dangling { proof, .. } => write!(f, "Dangling {proof}"),
            Self::Uncertain(why) => write!(f, "Uncertain {why}"),
        }
    }
}

/// Root-side observations at the joined deepest directory.
#[derive(Debug, PartialEq, Eq)]
pub struct ManifestRootedGap {
    pub candidate: ManifestNativeMiss,
    pub recheck: ManifestNativeMiss,
    pub limit: ManifestNameLimit,
}

/// The corresponding original chronology is in [ManifestPathValidation::absence].
pub struct ManifestBuildProof {
    pub root: Tuple,
    pub arrival: Option<usize>,
    pub ancestry: Vec<ManifestParentRelation>,
    pub recovered: Vec<ManifestDirectoryEdge>,
    pub endpoint: Vec<ManifestDirectoryEdge>,
    pub joins: Vec<ManifestPathJoin>,
    pub scoped: Vec<ScopedAttempt>,
    pub initial: ManifestRootedGap,
    pub closing: ManifestRootedGap,
    pub name_max: usize,
}

/// Supplemental refusal for an eligible launch. The original whole-operand
/// error and the negative walk (or its exact stopping site) remain separate.
pub enum ManifestBuildRefusal {
    Outside {
        root: Tuple,
        witness: ManifestOutsideWitness,
    },
    Limit {
        stage: ValidationStage,
        side: ValidationSide,
        observed: ManifestNameLimit,
    },
    LimitChanged {
        stage: ValidationStage,
        side: ValidationSide,
        expected: usize,
        observed: usize,
    },
    TooLong {
        component: ManifestPathComponent,
        bytes: usize,
        limit: usize,
    },
    UnresolvedParent(ManifestPathComponent),
    Contradiction,
    Insufficient,
}

impl fmt::Display for ManifestBuildRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Outside { .. } => f.write_str("Outside"),
            Self::Limit {
                stage,
                side,
                observed,
            } => write!(f, "{stage:?} {side:?} fpathconf {observed:?}"),
            Self::LimitChanged {
                stage,
                side,
                expected,
                observed,
            } => write!(
                f,
                "{stage:?} {side:?} NAME_MAX changed from {expected} to {observed}"
            ),
            Self::TooLong {
                component,
                bytes,
                limit,
            } => write!(
                f,
                "name at {:?} has {bytes} bytes, limit {limit}",
                component.range()
            ),
            Self::UnresolvedParent(name) => write!(f, "unresolved parent at {:?}", name.range()),
            Self::Contradiction => f.write_str("Contradiction"),
            Self::Insufficient => f.write_str("Insufficient"),
        }
    }
}

pub struct ManifestPathValidation<'decl, 'fd> {
    pub build_refusal: Option<ManifestBuildRefusal>,
    pub declaration: ManifestPathDeclaration<'decl>,
    /// Successful followed whole-operand metadata, including nonregular results.
    pub initial_selection: Option<Tuple>,
    /// Raw partial success, including when only the type was available.
    pub initial_partial: Option<PartialStatx>,
    /// Present only for a native whole-operand ENOENT. The primary error
    /// and any successful initial selection remain available separately.
    pub absence: Option<ManifestPathAbsence>,
    pub outcome: ManifestValidationOutcome<'fd>,
}

impl fmt::Display for ManifestBuildProof {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "provisional, NAME_MAX {}, {} recovered, {} endpoint directories",
            self.name_max,
            self.recovered.len(),
            self.endpoint.len()
        )
    }
}

impl fmt::Display for ManifestPathProof {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "root {:?}, terminal {:?}, {} transitions, {} recovered, {} endpoint directories, {} joins",
            self.root,
            self.original.named,
            self.original.steps.len(),
            self.recovered.len(),
            self.endpoint.len(),
            self.joins.len()
        )
    }
}
impl fmt::Display for ManifestValidationOutcome<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lookup => f.write_str("Lookup"),
            Self::Nonregular => f.write_str("Nonregular"),
            Self::LinkHandoff { role, name, .. } => {
                write!(f, "LinkHandoff {role:?} {:?}", name.range())
            },
            Self::OriginalError(d) => write!(f, "OriginalError {d}"),
            Self::Insufficient(d) => write!(f, "Insufficient {d}"),
            Self::Contradiction(d) => write!(f, "Contradiction {d}"),
            Self::Outside { witness, .. } => f.write_str(match witness {
                ManifestOutsideWitness::Departure { .. } => "Outside (departure)",
                ManifestOutsideWitness::SelfParent { .. } => "Outside (self-parent)",
            }),
            Self::BuildOutput {
                original_error,
                proof,
            } => write!(f, "BuildOutput ({proof}) {original_error}"),
            Self::Confirmed(proof) => write!(f, "Confirmed {proof}"),
        }
    }
}
impl fmt::Display for ManifestPathValidation<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {:?} {}",
            self.declaration, self.initial_selection, self.outcome
        )?;
        if let Some(reason) = &self.build_refusal {
            write!(f, ", {reason}")?;
        }
        if let Some(absence) = &self.absence {
            write!(f, ", {absence}")?;
        }
        Ok(())
    }
}

macro_rules! summary_debug {
    ($($t:ty),*) => {$(
        impl fmt::Debug for $t {
            fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result {
                fmt::Display::fmt(self,f)
            }
        }
    )*};
}
summary_debug!(
    ManifestBuildRefusal,
    ManifestBuildProof,
    ManifestAbsentRoute,
    ManifestAbsenceProof,
    ManifestAbsenceUncertainty,
    ManifestPathAbsence,
    ManifestPathValidation<'_, '_>,
    ManifestValidationOutcome<'_>,
    ManifestPathProof,
    ManifestPathDiagnostic
);

type Site = ManifestPathDiagnostic;
type ProofResult<T> = Result<T, Box<Site>>;

impl Site {
    fn new(stage: ValidationStage, side: ValidationSide, operation: Op, position: usize) -> Self {
        Self {
            stage,
            side,
            operation,
            position,
            reason: Reason::Native,
            absence_check: None,
            listed_gap: None,
            errno: None,
            native: None,
            statx_errno: None,
            repeated_whole: None,
            scoped: Vec::new(),
            ancestry_witness: false,
            recovered_prefix: false,
            recovering: None,
            original_held: None,
            entry: None,
            name: None,
            original: None,
            related: None,
            from: None,
            named: None,
            expected: None,
            observed: None,
            comparison: None,
            link_comparison: None,
            expected_target: None,
            observed_target: None,
            target_range: None,
        }
    }

    // Keep the shared component on working sites, including clones made
    // for comparisons and recoverable errors. PushTarget reserves a single
    // diagnostic spelling, needed only if the failure leaves the validator.
    fn expanded_name(&self) -> Option<&CStr> {
        let component = &self.original.as_ref()?.component;
        matches!(component.origin(), ManifestPathOrigin::Link(_)).then(|| component.as_c_str())
    }

    fn set_component(&mut self, position: OriginalPosition) {
        self.name = (position.component.origin() == ManifestPathOrigin::Declaration)
            .then(|| position.component.as_c_str().to_owned());
        self.original = Some(position);
    }

    fn finish_name(&mut self) {
        // TargetComponent and Resume identify the supplying link only.
        if self.name.is_none() && !matches!(self.operation, Op::TargetComponent | Op::Resume) {
            self.name = self.expanded_name().map(CStr::to_owned);
        }
    }

    fn stop(&self, reason: Reason) -> Box<Self> {
        Box::new(Self {
            reason,
            ..self.clone()
        })
    }

    fn io(&self, errno: i32) -> Box<Self> {
        let lost = match self.operation {
            Op::LinkRead => matches!(errno, libc::ENOENT | libc::EINVAL | libc::ENOTDIR),
            Op::LinkRecheck => errno == libc::ENOENT,
            Op::ForwardSearchOpen => matches!(errno, libc::ENOENT | libc::ENOTDIR),
            Op::ForwardNamedStat | Op::TerminalNamedStat | Op::EntryNamedStat => {
                errno == libc::ENOENT && self.named.is_some()
            },
            _ => false,
        };
        let mut error = self.stop(if lost {
            Reason::LostBinding
        } else {
            Reason::Native
        });
        error.errno = Some(errno);
        error
    }

    fn miss(self: Box<Self>) -> ProofResult<ManifestNativeMiss> {
        if self.reason != Reason::Native || self.errno != Some(libc::ENOENT) {
            return Err(self);
        }
        Ok(ManifestNativeMiss {
            native: self.native.expect("native request failure"),
            errno: libc::ENOENT,
            statx_errno: self.statx_errno,
        })
    }

    fn unexpected_presence(&self, observed: NativeSelection) -> Box<Self> {
        let mut error = match observed.required() {
            Ok(tuple) => {
                let mut error = self.stop(Reason::Changed);
                error.observed = Some(tuple);
                error
            },
            Err(gap) => self.gap(gap, observed.metadata()),
        };
        error.native = Some(
            if cfg!(target_os = "macos") || error.statx_errno.is_some() {
                NativeOperation::Fstatat
            } else {
                NativeOperation::Statx
            },
        );
        error
    }

    fn gap(&self, gap: EvidenceGap, observed: Option<Tuple>) -> Box<Self> {
        let mut error = self.stop(Reason::Evidence(gap));
        error.observed = observed;
        if let EvidenceGap::StatxUnavailable { errno } = gap {
            error.statx_errno = Some(errno);
        }
        error
    }

    fn check(&self, expected: Tuple, observed: Tuple) -> ProofResult<()> {
        let reason = match expected.agrees(observed) {
            Ok(true) => return Ok(()),
            Ok(false) => Reason::Changed,
            Err(gap) => Reason::Evidence(gap),
        };
        let mut error = self.stop(reason);
        error.expected = Some(expected);
        error.observed = Some(observed);
        error.native = match observed.attachment {
            NativeAttachment::Mount { .. } => Some(NativeOperation::Statx),
            NativeAttachment::Filesystem(_) => Some(NativeOperation::Fstatfs),
            NativeAttachment::Object => Some(NativeOperation::Fstatat),
            NativeAttachment::StatxUnavailable { .. } => None,
        };
        Err(error)
    }

    // Only a different object is a search miss. A second observation of
    // the same directory must corroborate its attachment before branching.
    fn candidate(&self, expected: Tuple, observed: Tuple) -> ProofResult<bool> {
        if expected.object() != observed.object() {
            if let Err(gap) = expected.agrees(observed) {
                let mut error = self.gap(gap, Some(observed));
                error.expected = Some(expected);
                return Err(error);
            }
            return Ok(false);
        }
        self.check(expected, observed)?;
        Ok(true)
    }
}

// Keep substitutions on the boundary of one reached operation. There is no
// alternate resolver and no way for a public caller to supply evidence.
pub(in super::super) trait Observations {
    fn dispatch(&self, _site: &Site, request: Request<'_>) -> NativeResult {
        native_dispatch(request)
    }
    fn comparison(&self, _site: &Site) {}
    #[cfg(test)]
    fn payment(&self, _site: &Site, _cost: usize, _paid: bool) {}
    #[cfg(test)]
    fn adoption_error(&self, _site: &Site, _fd: RawFd) -> Option<i32> {
        None
    }
    fn read(&self, _site: &Site) -> Option<Result<Option<CString>, i32>> {
        None
    }
    #[cfg(test)]
    fn copied_entry(&self, _name: &CStr) {}
    #[cfg(test)]
    fn raw_read_error(&self, _cleared: i32) -> Option<i32> {
        None
    }
    #[cfg(test)]
    fn adopted(&self, _fd: RawFd, _stream_fd: RawFd) {}
    fn release(&self, _fd: RawFd, _stream: bool, _before: bool) {}
}
#[cfg(test)]
use super::super::path_tests::links;
pub(in super::super) struct Native;
impl Observations for Native {
    #[cfg(test)]
    fn payment(&self, site: &Site, cost: usize, paid: bool) {
        links::payment(site, cost, paid);
    }
    #[cfg(test)]
    fn comparison(&self, site: &Site) {
        links::comparison(site);
    }
    #[cfg(test)]
    fn read(&self, _site: &Site) -> Option<Result<Option<CString>, i32>> {
        audit::read();
        links::read(_site)
    }
    #[cfg(test)]
    fn adopted(&self, fd: RawFd, stream: RawFd) {
        assert_eq!(fd, stream);
        audit::stream(fd, true);
        links::adopted(fd);
    }
    #[cfg(test)]
    fn release(&self, fd: RawFd, stream: bool, before: bool) {
        links::closing(fd, before);
        if stream && !before {
            audit::stream(fd, false);
        }
    }
    #[cfg(test)]
    fn dispatch(&self, site: &Site, request: Request<'_>) -> NativeResult {
        links::dispatch(site, request).unwrap_or_else(|| audit::dispatch(Some(site), request))
    }
}

struct Proof<'a> {
    remaining: usize,
    observations: &'a dyn Observations,
    joins: Vec<ManifestPathJoin>,
    scoped: Vec<ScopedAttempt>,
}

impl<'a> Proof<'a> {
    fn charge(&mut self, site: &Site, cost: usize) -> ProofResult<()> {
        let next = self.remaining.checked_sub(cost);
        #[cfg(test)]
        self.observations.payment(site, cost, next.is_some());
        self.remaining = next.ok_or_else(|| site.stop(Reason::Exhausted))?;
        Ok(())
    }

    fn request(&mut self, site: &Site, mut request: Request<'_>) -> ProofResult<Reply> {
        if site.side == Original {
            use ManifestPathPhase::*;
            request.phase = match site.operation {
                Op::BaseHeldStat => Some(BaseHeldStat),
                Op::ForwardNamedStat => Some(ForwardNamedStat),
                Op::ForwardSearchOpen => Some(ForwardSearchOpen),
                Op::ForwardHeldStat => Some(ForwardHeldStat),
                Op::ParentSearchOpen => Some(ParentSearchOpen),
                Op::ParentHeldStat => Some(ParentHeldStat),
                Op::TerminalNamedStat => Some(TerminalNamedStat),
                _ => None,
            };
        }
        // Reserve cleanup before each possible acquisition. An original
        // entry comparison and its stat are indivisible, even on failure.
        let hit = site.operation == Op::EntryNamedStat && site.original.is_some();
        let reply = native::acquire(request, |attempt| {
            let extra = match attempt.call {
                Call::OpenAt { .. } | Call::Scoped(_) => 1,
                #[cfg(target_os = "linux")]
                Call::Qualify(_) => 1,
                Call::ReadLink { capacity, .. } => capacity.div_ceil(64),
                _ => usize::from(hit),
            };
            self.charge(site, 1 + extra).ok()?;
            let result = self.observations.dispatch(site, attempt);
            if hit {
                self.observations.comparison(site);
            }
            Some(result)
        })
        .map_err(|failure| {
            let mut error = match failure.cause {
                Cause::Io(errno) => site.io(errno),
                #[cfg(target_os = "macos")]
                Cause::Gap(gap) => site.stop(Reason::Evidence(gap)),
                Cause::Exhausted => site.stop(Reason::Exhausted),
            };
            error.native = Some(failure.operation);
            error.observed = failure.observed;
            error.statx_errno = failure.statx_errno;
            error
        })?;
        #[cfg(target_os = "linux")]
        if site.operation != Op::WholeStat
            && let Reply::Partial(p) = reply
        {
            let mut error = site.gap(
                EvidenceGap::Partial(p),
                NativeSelection::Partial(p).metadata(),
            );
            error.native = Some(NativeOperation::Statx);
            return Err(error);
        }
        Ok(reply)
    }

    fn selection(
        &mut self,
        site: &Site,
        base: BorrowedFd<'_>,
        path: &CStr,
        initial: &mut Option<NativeSelection>,
    ) -> ProofResult<Option<Tuple>> {
        let selection = self.request(site, followed(base, path))?.selection();
        if site.stage == Initial {
            *initial = Some(selection);
            if selection
                .file_type()
                .is_some_and(|kind| kind != libc::S_IFREG)
            {
                return Ok(None);
            }
        }
        let metadata = selection.required().map_err(|gap| {
            let mut error = site.gap(gap, selection.metadata());
            error.native = Some(NativeOperation::Statx);
            error
        })?;
        Ok(Some(metadata))
    }

    fn stat(&mut self, site: &Site, fd: BorrowedFd<'_>, call: Call<'_>) -> ProofResult<Tuple> {
        self.request(
            site,
            Request {
                fd: fd.as_raw_fd(),
                phase: None,
                call,
            },
        )
        .map(Reply::metadata)
    }

    fn open(&mut self, site: &Site, fd: BorrowedFd<'_>, call: Call<'_>) -> ProofResult<Owner> {
        self.open_fd(site, fd, call).map(Owner::new)
    }

    // Both public proof records own a CString. Pay before copying even
    // for an edge later popped by .. or a scoped attempt that fails.
    fn copy_expanded_name(&mut self, site: &Site, name: &CStr) -> ProofResult<CString> {
        self.charge(site, name.to_bytes().len().div_ceil(64))?;
        let owned = name.to_owned();
        #[cfg(test)]
        links::copied_name(&owned);
        Ok(owned)
    }

    fn open_fd(&mut self, site: &Site, fd: BorrowedFd<'_>, call: Call<'_>) -> ProofResult<OwnedFd> {
        if site.side == Rooted
            && site.operation == Op::ForwardSearchOpen
            && let Call::OpenAt { name, .. } = call
        {
            let attempt_name = if let Some(expanded) = site.expanded_name() {
                let mut copy = site.clone();
                copy.operation = Op::CopyScopedName;
                Some(self.copy_expanded_name(&copy, expanded)?)
            } else {
                None
            };
            let scoped = self.request(
                site,
                Request {
                    fd: fd.as_raw_fd(),
                    phase: None,
                    call: Call::Scoped(name),
                },
            );
            if !matches!(&scoped, Err(e) if e.reason == Reason::Exhausted) {
                self.scoped.push(ScopedAttempt {
                    stage: site.stage,
                    recovered_prefix: site.recovered_prefix,
                    position: site.position,
                    name: attempt_name.unwrap_or_else(|| name.to_owned()),
                    errno: scoped.as_ref().err().and_then(|e| e.errno),
                });
            }
            match scoped {
                Ok(fd) => return Ok(fd.directory()),
                Err(e) if e.errno.is_some_and(native::unsupported) => {},
                Err(e) => return Err(e),
            }
        }
        self.request(
            site,
            Request {
                fd: fd.as_raw_fd(),
                phase: None,
                call,
            },
        )
        .map(Reply::directory)
    }

    fn compare(&mut self, site: &mut Site, expected: Tuple, observed: Tuple) -> ProofResult<()> {
        site.expected = Some(expected);
        site.observed = Some(observed);
        self.charge(site, 1)?;
        self.observations.comparison(site);
        site.check(expected, observed)
    }

    fn join(
        &mut self,
        mut site: Site,
        kind: ManifestJoinKind,
        expected: Tuple,
        observed: Tuple,
    ) -> ProofResult<()> {
        self.join_at(&mut site, kind, expected, observed)
    }

    fn join_at(
        &mut self,
        site: &mut Site,
        kind: ManifestJoinKind,
        expected: Tuple,
        observed: Tuple,
    ) -> ProofResult<()> {
        site.comparison = Some(kind);
        self.compare(site, expected, observed)?;
        self.joins.push(ManifestPathJoin {
            stage: site.stage,
            kind,
            position: site.position,
            original_index: site.original.as_ref().map(|p| p.index),
            related_index: site.related.as_ref().map(|p| p.index),
            recovered_prefix: site.recovered_prefix,
            expected,
            observed,
        });
        Ok(())
    }

    fn stream(&mut self, site: &mut Site, parent: BorrowedFd<'_>) -> ProofResult<Stream<'a>> {
        site.operation = Op::ReadableOpen;
        let fd = self.open_fd(
            site,
            parent,
            Call::OpenAt {
                name: c".",
                flags: libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            },
        )?;
        site.operation = Op::Adopt;
        let raw = fd.as_raw_fd();
        let adopted = self.charge(site, 1).and_then(|()| {
            #[cfg(test)]
            let injected = self.observations.adoption_error(site, raw);
            #[cfg(not(test))]
            let injected: Option<i32> = None;
            let ptr = if let Some(error) = injected {
                // SAFETY: the test shim sets only this thread's native errno.
                unsafe { *errno_slot() = error };
                std::ptr::null_mut()
            } else {
                // SAFETY: fd remains owned until the stream takes it on success.
                unsafe { libc::fdopendir(raw) }
            };
            NonNull::new(ptr).ok_or_else(|| site.io(errno()))
        });
        match adopted {
            Err(error) => {
                self.observations.release(raw, false, true);
                drop(fd);
                self.observations.release(raw, false, false);
                Err(error)
            },
            Ok(dir) => {
                let stream = Stream {
                    dir,
                    fd: fd.into_raw_fd(),
                    observations: self.observations,
                };
                #[cfg(test)]
                self.observations
                    .adopted(raw, unsafe { libc::dirfd(dir.as_ptr()) });
                Ok(stream)
            },
        }
    }

    fn read(&mut self, site: &Site, stream: &mut Stream<'_>) -> ProofResult<Option<CString>> {
        self.charge(site, 1)?;
        if let Some(result) = self.observations.read(site) {
            let Some(name) = result.map_err(|e| site.io(e))? else {
                return Ok(None);
            };
            let bytes = name.as_bytes_with_nul();
            // SAFETY: scripted bytes remain owned throughout the copy.
            return unsafe { self.record_name(site, bytes.as_ptr(), bytes.len()) }.map(Some);
        }
        stream.native_read(self, site)
    }

    // SAFETY: the caller must retain exclusive access to the record. Bytes
    // through the first NUL are initialized and within the supplied extent.
    unsafe fn record_name(
        &mut self,
        site: &Site,
        ptr: *const u8,
        extent: usize,
    ) -> ProofResult<CString> {
        let mut work = site.clone();
        work.operation = Op::ScanEntry;
        for index in 0..extent {
            if index % 64 == 0 {
                self.charge(&work, 1)?;
            }
            // SAFETY: stop before padding, within the checked record.
            if unsafe { *ptr.add(index) } == 0 {
                if index == 0 {
                    break;
                }
                work.operation = Op::CopyEntry;
                let len = index + 1;
                self.charge(&work, len.div_ceil(64))?;
                // SAFETY: exactly one final NUL, checked above.
                let owned = unsafe {
                    CStr::from_bytes_with_nul_unchecked(std::slice::from_raw_parts(ptr, len))
                }
                .to_owned();
                #[cfg(test)]
                self.observations.copied_entry(&owned);
                return Ok(owned);
            }
        }
        Err(work.stop(Reason::InvalidRecord))
    }
}

// Keep validation-only owners separate from discovery's public handoff.
// In tests bracket the actual close so even immediate fd reuse is observable.
struct Owner(Option<OwnedFd>);
impl Owner {
    fn new(fd: OwnedFd) -> Self {
        Self(Some(fd))
    }
}
impl AsFd for Owner {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_ref().expect("live owner").as_fd()
    }
}
#[cfg(test)]
impl Drop for Owner {
    fn drop(&mut self) {
        let fd = self.as_fd().as_raw_fd();
        audit::closing(fd, true);
        drop(self.0.take());
        audit::closing(fd, false);
    }
}
enum Cursor<'a> {
    Base(BorrowedFd<'a>),
    Reached(Owner),
}
impl AsFd for Cursor<'_> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Base(fd) => *fd,
            Self::Reached(owner) => owner.as_fd(),
        }
    }
}

struct Stream<'a> {
    dir: NonNull<libc::DIR>,
    fd: RawFd,
    observations: &'a dyn Observations,
}
impl Drop for Stream<'_> {
    fn drop(&mut self) {
        self.observations.release(self.fd, true, true);
        // SAFETY: this guard uniquely owns the adopted directory stream.
        unsafe { libc::closedir(self.dir.as_ptr()) };
        self.observations.release(self.fd, true, false);
    }
}

pub(in super::super) fn errno_slot() -> *mut libc::c_int {
    // SAFETY: these accessors return the calling thread's errno location.
    #[cfg(target_os = "linux")]
    unsafe {
        libc::__errno_location()
    }
    #[cfg(target_os = "macos")]
    unsafe {
        libc::__error()
    }
}

impl Stream<'_> {
    fn native_read(&mut self, proof: &mut Proof<'_>, site: &Site) -> ProofResult<Option<CString>> {
        // SAFETY: the current thread's errno slot remains valid through the call.
        // No tracing, allocations, or even another errno accessor before capture.
        unsafe {
            let slot = errno_slot();
            *slot = 0;
            // SAFETY: the guard holds the adopted stream until the name is copied.
            #[cfg(test)]
            let injected = self.observations.raw_read_error(*slot);
            #[cfg(not(test))]
            let injected: Option<i32> = None;
            let entry = if let Some(error) = injected {
                *slot = error;
                std::ptr::null_mut()
            } else {
                libc::readdir(self.dir.as_ptr())
            };
            if entry.is_null() {
                let saved = *slot;
                return if saved == 0 {
                    Ok(None)
                } else {
                    Err(site.io(saved))
                };
            }
            // d_reclen includes the header and any trailing padding. Avoid a
            // reference to the whole dirent (the returned record can be shorter).
            let offset = std::mem::offset_of!(libc::dirent, d_name);
            let extent = usize::from((*entry).d_reclen)
                .checked_sub(offset)
                .filter(|&n| n > 0)
                .ok_or_else(|| site.stop(Reason::InvalidRecord))?;
            let ptr = entry.cast::<u8>().add(offset);
            proof.record_name(site, ptr, extent).map(Some)
        }
    }
}
#[cfg(test)]
pub(in super::super) fn copy_name_fixture(name: &CStr, remaining: usize) -> ProofResult<CString> {
    Proof {
        remaining,
        observations: &Native,
        joins: Vec::new(),
        scoped: Vec::new(),
    }
    .copy_expanded_name(&Site::new(Initial, Rooted, Op::CopyEndpointName, 0), name)
}

#[cfg(test)]
pub(in super::super) fn read_fixture(
    parent: BorrowedFd<'_>,
    remaining: usize,
    observations: &dyn Observations,
) -> ProofResult<Vec<CString>> {
    let mut proof = Proof {
        remaining,
        observations,
        joins: Vec::new(),
        scoped: Vec::new(),
    };
    let mut site = Site::new(Initial, Recovery, Op::ReadableOpen, 0);
    let mut stream = proof.stream(&mut site, parent)?;
    site.operation = Op::Read;
    let mut names = Vec::new();
    while let Some(name) = proof.read(&site, &mut stream)? {
        names.push(name);
    }
    Ok(names)
}

type Occurrences = Vec<(OriginalPosition, Tuple)>;

// Exercise the real ascent with mixed histories that an initial repeat
// comparison would otherwise reject before reaching the witness.
#[cfg(test)]
pub(in super::super) fn ascent_fixture(
    base: BorrowedFd<'_>,
    child: Tuple,
    root: Tuple,
    hops: Occurrences,
    observations: &dyn Observations,
) -> ProofResult<Vec<ManifestParentRelation>> {
    let records = Originals {
        base: Some(child),
        parents: HashMap::from([(child.object(), hops)]),
        ..Originals::default()
    };
    Proof {
        remaining: WORK_LIMIT,
        observations,
        joins: Vec::new(),
        scoped: Vec::new(),
    }
    .ascend(base, &records, root, None)
}

#[derive(Default)]
struct Originals {
    base: Option<Tuple>,
    directories: HashMap<ObjectKey, (Option<OriginalPosition>, Tuple)>,
    bindings: HashMap<ObjectKey, HashMap<Arc<CStr>, Occurrences>>,
    parents: HashMap<ObjectKey, Occurrences>,
    predecessors: Vec<Tuple>,
    targets: HashMap<(ObjectKey, Arc<CStr>), (OriginalPosition, ManifestLinkTarget)>,
    restart: Option<Tuple>,
    pre_build: bool,
    gap: Option<(Tuple, OriginalPosition, ManifestPathLinkRole)>,
}

impl Originals {
    fn corroborate(&self, site: &Site, directory: Tuple) -> ProofResult<()> {
        if let Some((first, held)) = self.directories.get(&directory.object()) {
            site.check(*held, directory).map_err(|mut error| {
                error.related = first.clone();
                error.original_held = Some(*held);
                error
            })?;
        }
        Ok(())
    }

    fn directory(&mut self, site: &Site, held: Tuple) -> ProofResult<()> {
        self.corroborate(site, held)?;
        self.directories
            .entry(held.object())
            .or_insert_with(|| (site.original.clone(), held));
        Ok(())
    }

    fn remember(
        occurrences: &mut Occurrences,
        proof: &mut Proof<'_>,
        site: &Site,
        position: &OriginalPosition,
        reply: Tuple,
    ) -> ProofResult<()> {
        // Every accepted observation agrees with the first. Keep each one
        // for independent joins with evidence from other parts of the proof.
        if let Some((first, expected)) = occurrences.first() {
            let mut repeat = site.clone();
            repeat.related = Some(first.clone());
            if site.operation != Op::ParentHeldStat && expected.file_type == libc::S_IFDIR {
                // A prior name could only be passed after a matching held stat.
                repeat.original_held = Some(*expected);
            }
            proof.compare(&mut repeat, *expected, reply)?;
        }
        occurrences.push((position.clone(), reply));
        Ok(())
    }

    fn record(
        &mut self,
        proof: &mut Proof<'_>,
        site: &mut Site,
        reply: Tuple,
        selection: Option<Tuple>,
    ) -> ProofResult<()> {
        let Some(from) = site.from else {
            self.directory(site, reply)?;
            self.base = Some(reply);
            return Ok(());
        };
        let position = site.original.as_ref().expect("original component");
        match site.operation {
            Op::ParentHeldStat => {
                Self::remember(
                    self.parents.entry(from.object()).or_default(),
                    proof,
                    site,
                    position,
                    reply,
                )?;
                if let Some(&expected) = self.predecessors.last() {
                    site.check(expected, reply)?;
                    if !site.candidate(from, reply)? {
                        self.predecessors.pop();
                    }
                }
                self.directory(site, reply)?;
            },
            Op::ForwardNamedStat | Op::TerminalNamedStat => {
                let key = position.component.name.clone();
                let bindings = self
                    .bindings
                    .entry(from.object())
                    .or_default()
                    .entry(key)
                    .or_default();
                Self::remember(bindings, proof, site, position, reply)?;
                if reply.file_type == libc::S_IFLNK {
                    return Ok(());
                }
                if site.operation == Op::TerminalNamedStat {
                    return match selection {
                        Some(selected) => site.check(selected, reply),
                        None => Err(site.unexpected_presence(NativeSelection::Complete(reply))),
                    };
                }
                if reply.file_type != libc::S_IFDIR {
                    if selection.is_none() {
                        return Err(site.unexpected_presence(NativeSelection::Complete(reply)));
                    }
                    site.observed = Some(reply);
                    return Err(site.stop(Reason::Changed));
                }
                self.corroborate(site, reply)?;
                if let Some(hops) = self.parents.get(&reply.object()) {
                    for (hop, parent) in hops {
                        // The later name is independent evidence of the earlier
                        // hop's predecessor, even if the next open would fail.
                        let mut overlap =
                            Site::new(Initial, Original, Op::ParentHeldStat, hop.index);
                        overlap.set_component(hop.clone());
                        overlap.related = Some(position.clone());
                        overlap.from = Some(reply);
                        proof.join(overlap, ManifestJoinKind::OriginalParent, from, *parent)?;
                    }
                }
            },
            Op::ForwardHeldStat => {
                site.check(site.named.expect("positive forward name"), reply)?;
                self.directory(site, reply)?;
                // Index the reached directory, including Darwin's separately
                // acquired filesystem identity. The route keeps the original
                // name-only observation in its own field.
                let binding = self
                    .bindings
                    .get_mut(&from.object())
                    .and_then(|names| names.get_mut(position.component.as_c_str()))
                    .and_then(|history| history.last_mut())
                    .expect("forward name recorded before open");
                binding.1 = reply;
                self.predecessors.push(from);
            },
            _ => unreachable!("original metadata phase"),
        }
        Ok(())
    }
}

// Borrow either kind of original chronology without constructing a
// successful terminal selection for a negative endpoint.
struct Route<'a> {
    original: Replay<'a>,
    root: Tuple,
    arrival: Option<usize>,
    ancestry: Vec<ManifestParentRelation>,
    recovered: Vec<ManifestDirectoryEdge>,
    endpoint: Vec<ManifestDirectoryEdge>,
}

impl ManifestAbsentRoute {
    fn replay(&self) -> Replay<'_> {
        Replay {
            base: self.base,
            steps: &self.steps,
            endpoint: &self.position.component,
            parent: self.parent,
            terminal: self.role == ManifestPathLinkRole::Terminal,
            named: None,
        }
    }
}

impl Replay<'_> {
    fn expected(&self, index: usize) -> Tuple {
        match self.steps.get(index) {
            Some(Step::Forward { held, .. }) => *held,
            Some(Step::Parent { to, .. }) => *to,
            Some(Step::Link { named, .. }) => *named,
            None => unreachable!("step index"),
        }
    }

    fn arrival(&self, site: &Site, root: Tuple) -> ProofResult<Option<usize>> {
        for (i, step) in self.steps.iter().enumerate().rev() {
            let seen = match step {
                Step::Link { restart: None, .. } => continue,
                Step::Link {
                    restart: Some(held),
                    ..
                } => return Ok(site.candidate(*held, root)?.then_some(i + 1)),
                _ => self.expected(i),
            };
            if site.candidate(seen, root)? {
                return Ok(Some(i + 1));
            }
        }
        Ok(site.candidate(self.base, root)?.then_some(0))
    }

    fn linked(&self) -> bool {
        self.steps
            .iter()
            .any(|step| matches!(step, Step::Link { .. }))
    }
}

enum OriginalWalk {
    Present(ManifestOriginalRoute),
    Absent(ManifestAbsentRoute),
}

#[derive(Clone, Copy)]
struct Replay<'a> {
    base: Tuple,
    steps: &'a [Step],
    endpoint: &'a ManifestPathComponent,
    parent: Tuple,
    terminal: bool,
    named: Option<Tuple>,
}

impl Replay<'_> {
    // Compare the actual cursor before touching the binding. The terminal is
    // separate, so neither an early end nor an extra step can alias its index.
    fn check_position(&self, site: &mut Site, last: bool) -> ProofResult<()> {
        let (name, parent, terminal, expected) = match self.steps.get(site.position) {
            Some(Step::Forward {
                name, from, held, ..
            }) => (name, *from, false, Some(*held)),
            Some(Step::Parent { name, from, to }) => (name, *from, false, Some(*to)),
            Some(Step::Link {
                name,
                from,
                role,
                named,
                ..
            }) => (
                name,
                *from,
                *role == ManifestPathLinkRole::Terminal,
                Some(*named),
            ),
            None if site.position == self.steps.len() => {
                (self.endpoint, self.parent, self.terminal, self.named)
            },
            None => return Err(site.stop(Reason::Changed)),
        };
        let actual = &site
            .original
            .as_ref()
            .expect("original component")
            .component;
        // The target was compared before expansion. Rechecking its entire
        // buffer here for every component would make a long target quadratic.
        if actual.origin != name.origin
            || actual.range != name.range
            || actual.declaration != name.declaration
            || actual.name != name.name
            || terminal != last
        {
            return Err(site.stop(Reason::Changed));
        }
        site.check(parent, site.from.expect("live cursor"))?;
        site.expected = expected;
        if expected.is_none() {
            site.absence_check = Some(AbsenceCheck::ReplayCandidate);
        }
        Ok(())
    }
}

// Only suspended sources with an outstanding directory obligation are stacked.
// Offsets advance monotonically. The directory cursor is never stacked.
#[derive(Default)]
struct Source {
    span: Span,
    link: Option<(OriginalPosition, ManifestLinkTarget)>,
}
impl Source {
    fn bytes<'a>(&'a self, path: &'a CStr) -> &'a [u8] {
        self.link
            .as_ref()
            .map_or(path.to_bytes(), |(_, t)| t.as_bytes())
    }
}

impl Proof<'_> {
    #[cfg(target_os = "linux")]
    fn qualify(
        &mut self,
        mut site: Site,
        base: BorrowedFd<'_>,
        path: &CStr,
        selection: Option<Tuple>,
    ) -> ProofResult<Option<ManifestNativeMiss>> {
        site.operation = Op::QualificationOpen;
        site.expected = selection;
        let reply = self.request(
            &site,
            Request {
                fd: base.as_raw_fd(),
                phase: None,
                call: Call::Qualify(path),
            },
        );
        let owner = match reply {
            Ok(Reply::Qualified(fd)) => Owner::new(fd),
            Err(error) if selection.is_none() => return error.miss().map(Some),
            Err(error) => return Err(error),
            _ => unreachable!("qualification reply"),
        };
        let Some(selection) = selection else {
            drop(owner);
            site.native = Some(NativeOperation::QualificationOpen);
            return Err(site.stop(Reason::Changed));
        };
        site.operation = Op::QualificationHeldStat;
        let held = self.stat(&site, owner.as_fd(), Call::Stat)?;
        self.compare(&mut site, selection, held)?;
        Ok(None)
    }

    fn compare_target(
        &mut self,
        mut site: Site,
        kind: LinkComparison,
        old: &ManifestLinkTarget,
        new: &ManifestLinkTarget,
    ) -> ProofResult<()> {
        site.link_comparison = Some(kind);
        site.expected_target = Some(old.clone());
        site.observed_target = Some(new.clone());
        site.native = Some(NativeOperation::Readlinkat);
        self.charge(&site, old.as_bytes().len().div_ceil(64))?;
        self.observations.comparison(&site);
        let agrees = if kind == LinkComparison::RetryPrefix {
            new.as_bytes().starts_with(old.as_bytes())
        } else {
            new == old
        };
        if agrees {
            Ok(())
        } else {
            Err(site.stop(Reason::Changed))
        }
    }

    fn link_target(
        &mut self,
        mut site: Site,
        parent: BorrowedFd<'_>,
        records: &mut Originals,
        replay: Option<Replay<'_>>,
    ) -> ProofResult<ManifestLinkTarget> {
        let original = site.original.clone().expect("link occurrence");
        let from = site.from.expect("link parent");
        let name = original.component.as_c_str();
        let named = site.named.expect("link binding");
        site.operation = Op::LinkRead;
        site.expected = Some(named);
        let mut capacity = 256;
        let mut prefix = None;
        let target = loop {
            let Reply::Link(bytes) = self.request(
                &site,
                Request {
                    fd: parent.as_raw_fd(),
                    phase: None,
                    call: Call::ReadLink { name, capacity },
                },
            )?
            else {
                unreachable!("link read reply")
            };
            if let Some(previous) = &prefix {
                self.compare_target(site.clone(), LinkComparison::RetryPrefix, previous, &bytes)?;
            }
            if bytes.as_bytes().len() < capacity {
                break bytes;
            }
            prefix = Some(bytes);
            capacity = capacity
                .checked_mul(2)
                .filter(|n| *n <= isize::MAX as usize)
                .ok_or_else(|| site.stop(Reason::Exhausted))?;
        };
        if target.as_bytes().is_empty() {
            return Err(site.stop(Reason::Changed));
        }
        site.operation = Op::LinkRecheck;
        site.check(named, self.stat(&site, parent, no_follow(name))?)?;
        site.operation = Op::LinkRead;
        if let Some(route) = replay {
            let Some(Step::Link { target: old, .. }) = route.steps.get(site.position) else {
                return Err(site.stop(Reason::Changed));
            };
            self.compare_target(site, LinkComparison::Closing, old, &target)?;
        } else {
            let key = (from.object(), original.component.name.clone());
            if let Some((prior, old)) = records.targets.get(&key) {
                site.related = Some(prior.clone());
                self.compare_target(site, LinkComparison::Repeated, old, &target)?;
            } else {
                records.targets.insert(key, (original, target.clone()));
            }
        }
        Ok(target)
    }

    fn restart(
        &mut self,
        site: &mut Site,
        fd: BorrowedFd<'_>,
        records: &mut Originals,
    ) -> ProofResult<(Owner, Tuple)> {
        site.operation = Op::RestartOpen;
        site.expected = records.restart;
        let owner = self.open(site, fd, search(c"/"))?;
        site.operation = Op::RestartHeldStat;
        let held = self.stat(site, owner.as_fd(), Call::Stat)?;
        if let Some(prior) = records.restart {
            site.check(prior, held)?;
        }
        if site.stage == Initial {
            records.directory(site, held)?;
            records.restart = Some(held);
            records.predecessors.clear();
        }
        Ok((owner, held))
    }

    fn original(
        &mut self,
        base: BorrowedFd<'_>,
        path: &CStr,
        selection: Option<Tuple>,
        records: &mut Originals,
        replay: Option<Replay<'_>>,
    ) -> ProofResult<OriginalWalk> {
        let stage = if replay.is_some() { Closing } else { Initial };
        let mut start = Site::new(stage, Original, Op::BaseHeldStat, 0);
        start.expected = records.base;
        let base_held = self.stat(&start, base, Call::Stat)?;
        if let Some(route) = replay {
            start.check(route.base, base_held)?;
        } else {
            records.record(self, &mut start, base_held, selection)?;
        }
        if records.pre_build {
            let mut work = Site::new(stage, Original, Op::DeclarationBytes, 0);
            work.from = Some(base_held);
            // Linear tokenization, validation, copies, binding indexes and
            // positional replay of the immutable declaration.
            self.charge(&work, path.to_bytes().len().div_ceil(64) * 10)?;
        }
        let mut cursor = Cursor::Base(base);
        let mut current = base_held;
        let mut steps = Vec::new();
        let mut source = Source::default();
        let mut pending = Vec::new();
        #[cfg(target_os = "linux")]
        let mut qualified = false;
        #[cfg(target_os = "linux")]
        let mut qualification = None;
        #[cfg(target_os = "macos")]
        let qualification = None;
        loop {
            let mut site = Site::new(stage, Original, Op::TargetComponent, steps.len());
            site.from = Some(current);
            if let Some((position, _)) = &source.link {
                site.original = Some(position.clone());
            }
            let range = match &source.link {
                Some((_, target)) => source.span.next(target.as_bytes()),
                None => source.span.next(path.to_bytes()),
            };
            let Some(range) = range else {
                site.operation = Op::Resume;
                let Some(previous) = pending.pop() else {
                    return Err(site.stop(Reason::Changed));
                };
                self.charge(&site, 1)?;
                source = previous;
                continue;
            };
            let bytes = source.bytes(path);
            let last = range.end == bytes.len() && pending.is_empty();
            let part = &bytes[range.clone()];
            if let Some((_, target)) = &source.link {
                site.observed_target = Some(target.clone());
                site.target_range = Some(range.clone());
                self.charge(&site, 1)?;
                site.observed_target = None;
                site.target_range = None;
            }
            if records.pre_build && source.link.is_none() {
                self.charge(&site, 1)?;
            }
            if part == b"." {
                continue;
            }
            let mut name =
                ManifestPathComponent::from_bytes(part, range.clone()).ok_or_else(|| {
                    site.observed_target = source.link.as_ref().map(|(_, t)| t.clone());
                    site.target_range = Some(range);
                    site.stop(Reason::Changed)
                })?;
            if let Some((position, target)) = &source.link {
                name.target = Some(target.clone());
                name.origin = ManifestPathOrigin::Link(position.index);
                name.declaration = position.component.declaration_range();
            }
            site.set_component(OriginalPosition {
                index: steps.len(),
                component: name.clone(),
            });
            let from = current;
            let parent = part == b"..";
            if let Some(route) = replay {
                site.operation = Op::Replay;
                if source.link.is_some() || selection.is_none() {
                    self.charge(&site, 1)?;
                    self.observations.comparison(&site);
                }
                route.check_position(&mut site, last)?;
            }
            if !parent {
                site.operation = if last {
                    Op::TerminalNamedStat
                } else {
                    Op::ForwardNamedStat
                };
                site.named = site.expected;
                if selection.is_none() && stage == Initial {
                    site.absence_check = Some(AbsenceCheck::Candidate);
                }
                let lookup = no_follow(name.as_c_str());
                let named = match self.stat(&site, cursor.as_fd(), lookup) {
                    Ok(reply) if site.absence_check == Some(AbsenceCheck::ReplayCandidate) => {
                        return Err(site.unexpected_presence(NativeSelection::Complete(reply)));
                    },
                    Ok(reply) => reply,
                    Err(mut error) => {
                        // Only a fresh name can be absent. Keep the plain
                        // positive walk's native repeat-error semantics.
                        if stage == Initial
                            && (selection.is_none() || !records.targets.is_empty())
                            && error.errno == Some(libc::ENOENT)
                            && let Some((prior, binding)) = records
                                .bindings
                                .get(&from.object())
                                .and_then(|names| names.get(name.as_c_str()))
                                .and_then(|history| history.first())
                        {
                            error.related = Some(prior.clone());
                            error.named = Some(*binding);
                            error.reason = Reason::LostBinding;
                        }
                        if site.absence_check.is_none() {
                            return Err(error);
                        }
                        let candidate = error.miss()?;
                        site.absence_check = Some(AbsenceCheck::Recheck);
                        let recheck = match self.stat(&site, cursor.as_fd(), lookup) {
                            Err(error) => error.miss()?,
                            Ok(reply) => {
                                return Err(
                                    site.unexpected_presence(NativeSelection::Complete(reply))
                                )
                            },
                        };
                        let role = if last {
                            ManifestPathLinkRole::Terminal
                        } else {
                            ManifestPathLinkRole::Intermediate
                        };
                        let limit = if records.pre_build
                            && name.origin() == ManifestPathOrigin::Declaration
                        {
                            self.live(&start, base, base_held)?;
                            self.live(&site, cursor.as_fd(), current)?;
                            if stage == Initial {
                                records.gap =
                                    Some((current, site.original.clone().expect("gap"), role));
                            }
                            Some(self.name_limit(&site, cursor.as_fd())?)
                        } else {
                            None
                        };
                        return Ok(OriginalWalk::Absent(ManifestAbsentRoute {
                            base: base_held,
                            steps,
                            parent: current,
                            position: site.original.expect("named candidate"),
                            role,
                            qualification,
                            candidate,
                            recheck,
                            limit,
                        }));
                    },
                };
                if let Some(expected) = site.expected {
                    site.check(expected, named)?;
                } else {
                    records.record(self, &mut site, named, selection)?;
                }
                site.absence_check = None;
                site.named = Some(named);
                if named.file_type == libc::S_IFLNK {
                    #[cfg(target_os = "linux")]
                    if !qualified {
                        qualification = self.qualify(site.clone(), base, path, selection)?;
                        qualified = true;
                    }
                    let target = self.link_target(site.clone(), cursor.as_fd(), records, replay)?;
                    site.operation = Op::PushTarget;
                    site.observed_target = Some(target.clone());
                    // One push plus a linear scan, CString validation and
                    // copy, shared component storage and one final diagnostic.
                    // Closing also compares each component with Initial.
                    let blocks = target.as_bytes().len().div_ceil(64);
                    self.charge(&site, 1 + blocks * (5 + usize::from(replay.is_some())))?;
                    let restart = if target.as_bytes().starts_with(b"/") {
                        let (owner, held) = self.restart(&mut site, cursor.as_fd(), records)?;
                        cursor = Cursor::Reached(owner);
                        current = held;
                        Some(held)
                    } else {
                        None
                    };
                    let role = if last {
                        ManifestPathLinkRole::Terminal
                    } else {
                        ManifestPathLinkRole::Intermediate
                    };
                    steps.push(Step::Link {
                        name,
                        from,
                        named,
                        role,
                        target: target.clone(),
                        restart,
                    });
                    if source.span.offset < source.bytes(path).len() {
                        pending.push(source);
                    }
                    source = Source {
                        span: Span::default(),
                        link: Some((site.original.expect("link"), target)),
                    };
                    continue;
                }
                if last {
                    return Ok(OriginalWalk::Present(ManifestOriginalRoute {
                        base: base_held,
                        steps,
                        terminal_parent: current,
                        terminal: name,
                        named,
                    }));
                }
            }
            site.operation = if parent {
                Op::ParentSearchOpen
            } else {
                Op::ForwardSearchOpen
            };
            let owner = self.open(&site, cursor.as_fd(), search(name.as_c_str()))?;
            site.operation = if parent {
                Op::ParentHeldStat
            } else {
                Op::ForwardHeldStat
            };
            current = self.stat(&site, owner.as_fd(), Call::Stat)?;
            if let Some(expected) = site.expected {
                site.check(expected, current)?;
            } else {
                records.record(self, &mut site, current, selection)?;
            }
            steps.push(match site.named {
                Some(named) => Step::Forward {
                    name,
                    from,
                    named,
                    held: current,
                },
                None => Step::Parent {
                    name,
                    from,
                    to: current,
                },
            });
            cursor = Cursor::Reached(owner);
        }
    }

    fn live(&mut self, source: &Site, fd: BorrowedFd<'_>, held: Tuple) -> ProofResult<()> {
        let mut site = source.clone();
        site.operation = Op::Liveness;
        site.expected = Some(held);
        site.absence_check = None;
        let Reply::Liveness(object, links) = self.request(
            &site,
            Request {
                fd: fd.as_raw_fd(),
                phase: None,
                call: Call::Liveness,
            },
        )?
        else {
            unreachable!("fstat reply")
        };
        site.native = Some(NativeOperation::Fstat);
        site.observed = Some(object);
        self.charge(&site, 1)?;
        self.observations.comparison(&site);
        // fstat supplies the object and link count on this same held fd.
        // Attachment comes independently from the required held stat.
        if held.file_type != libc::S_IFDIR || object.object() != held.object() {
            return Err(site.stop(Reason::Changed));
        }
        if links == 0 {
            return Err(site.stop(Reason::Detached));
        }
        Ok(())
    }

    fn name_limit(&mut self, source: &Site, fd: BorrowedFd<'_>) -> ProofResult<ManifestNameLimit> {
        let mut site = source.clone();
        site.operation = Op::NameMax;
        site.absence_check = None;
        let Reply::NameMax(limit) = self.request(
            &site,
            Request {
                fd: fd.as_raw_fd(),
                phase: None,
                call: Call::NameMax,
            },
        )?
        else {
            unreachable!("fpathconf reply")
        };
        Ok(limit)
    }

    fn absence(
        &mut self,
        base: BorrowedFd<'_>,
        path: &CStr,
        root: Option<BorrowedFd<'_>>,
        refusal: &mut Option<ManifestBuildRefusal>,
    ) -> ProofResult<(ManifestPathAbsence, Option<Box<ManifestBuildProof>>)> {
        let mut records = Originals {
            pre_build: root.is_some(),
            ..Originals::default()
        };
        let OriginalWalk::Absent(initial) = self.original(base, path, None, &mut records, None)?
        else {
            unreachable!("a negative walk rejects a present endpoint")
        };
        let replay = initial.replay();
        let pending = if let Some(root) = root.filter(|_| records.gap.is_some()) {
            Some((root, self.contain(base, root, &records, replay)?))
        } else {
            None
        };
        let whole = Site::new(Closing, Original, Op::WholeStat, 0);
        let repeated_whole = match self.request(&whole, followed(base, path)) {
            Err(error) => error.miss()?,
            Ok(reply) => return Err(whole.unexpected_presence(reply.selection())),
        };
        let after_repeat = |mut error: Box<Site>| {
            error.repeated_whole = Some(repeated_whole);
            error
        };
        let OriginalWalk::Absent(closing) = self
            .original(base, path, None, &mut records, Some(replay))
            .map_err(after_repeat)?
        else {
            unreachable!("a negative replay rejects a present endpoint")
        };
        let mut output = None;
        if let Some((root, (route, outside, first))) = pending {
            let last = self
                .close_route(
                    base,
                    root,
                    &records,
                    &route,
                    closing.replay(),
                    outside.as_ref(),
                )
                .map_err(after_repeat)?;
            if let Some(witness) = outside {
                *refusal = Some(ManifestBuildRefusal::Outside {
                    root: route.root,
                    witness,
                });
            } else {
                let first = first.expect("contained gap");
                let last = last.expect("closing gap");
                match self
                    .suffix(path, &initial, &closing, &first, &last)
                    .map_err(after_repeat)?
                {
                    Err(reason) => *refusal = Some(reason),
                    Ok(name_max) => {
                        output = Some(Box::new(ManifestBuildProof {
                            root: route.root,
                            arrival: route.arrival,
                            ancestry: route.ancestry,
                            recovered: route.recovered,
                            endpoint: route.endpoint,
                            joins: std::mem::take(&mut self.joins),
                            scoped: std::mem::take(&mut self.scoped),
                            initial: first,
                            closing: last,
                            name_max,
                        }))
                    },
                }
            }
        }
        let proof = Box::new(ManifestAbsenceProof {
            initial,
            repeated_whole,
            closing,
        });
        Ok((
            match proof.initial.position.component.origin() {
                ManifestPathOrigin::Declaration => ManifestPathAbsence::Missing(proof),
                ManifestPathOrigin::Link(link) => ManifestPathAbsence::Dangling { link, proof },
            },
            output,
        ))
    }

    fn suffix(
        &mut self,
        path: &CStr,
        initial: &ManifestAbsentRoute,
        closing: &ManifestAbsentRoute,
        first: &ManifestRootedGap,
        last: &ManifestRootedGap,
    ) -> ProofResult<Result<usize, ManifestBuildRefusal>> {
        use ManifestBuildRefusal::*;
        let mut expected = None;
        for (stage, side, observed) in [
            (Initial, Original, initial.limit.expect("eligible")),
            (Initial, Rooted, first.limit),
            (Closing, Original, closing.limit.expect("eligible")),
            (Closing, Rooted, last.limit),
        ] {
            let mut check = Site::new(stage, side, Op::NameMax, initial.position.index);
            check.native = Some(NativeOperation::Fpathconf);
            self.charge(&check, 1)?;
            self.observations.comparison(&check);
            let ManifestNameLimit::Bytes(value) = observed else {
                return Ok(Err(Limit {
                    stage,
                    side,
                    observed,
                }));
            };
            if let Some(prior) = expected
                && prior != value
            {
                return Ok(Err(LimitChanged {
                    stage,
                    side,
                    expected: prior,
                    observed: value,
                }));
            }
            expected = Some(value);
        }
        let limit = expected.expect("four observations");
        let bytes = path.to_bytes();
        let mut span = Span {
            offset: initial.position.component.range.start,
        };
        let mut site = Site::new(Closing, Original, Op::Suffix, initial.position.index);
        site.original = Some(initial.position.clone());
        self.charge(&site, (bytes.len() - span.offset).div_ceil(64))?;
        let mut parent = None;
        while let Some(range) = span.next(bytes) {
            site.target_range = Some(range.clone());
            self.charge(&site, 1)?;
            let part = &bytes[range.clone()];
            if part.len() > limit {
                self.charge(&site, 3 * part.len().div_ceil(64))?;
                return Ok(Err(TooLong {
                    component: ManifestPathComponent::new(part, range),
                    bytes: part.len(),
                    limit,
                }));
            }
            if part == b".." && parent.is_none() {
                parent = Some(range);
            }
        }
        if let Some(range) = parent {
            self.charge(&site, 3)?;
            return Ok(Err(UnresolvedParent(ManifestPathComponent::new(
                b"..", range,
            ))));
        }
        Ok(Ok(limit))
    }

    fn ascend(
        &mut self,
        base: BorrowedFd<'_>,
        records: &Originals,
        root: Tuple,
        replay: Option<&[ManifestParentRelation]>,
    ) -> ProofResult<Vec<ManifestParentRelation>> {
        let stage = if replay.is_some() { Closing } else { Initial };
        let mut cursor = Cursor::Base(base);
        let mut site = Site::new(stage, Recovery, Op::BaseHeldStat, 0);
        site.ancestry_witness = true;
        let mut child = if let Some(restart) = records.restart {
            site.operation = Op::RestartOpen;
            site.name = Some(c"/".to_owned());
            let fresh = self.open(&site, base, search(c"/"))?;
            site.operation = Op::RestartHeldStat;
            let held = self.stat(&site, fresh.as_fd(), Call::Stat)?;
            site.check(restart, held)?;
            cursor = Cursor::Reached(fresh);
            held
        } else {
            let held = self.stat(&site, base, Call::Stat)?;
            site.check(records.base.expect("observed base"), held)?;
            held
        };
        let mut ancestry = Vec::new();
        loop {
            let mut site = Site::new(stage, Recovery, Op::ParentSearchOpen, ancestry.len());
            site.ancestry_witness = true;
            site.from = Some(child);
            site.name = Some(c"..".to_owned());
            let up = self.open(&site, cursor.as_fd(), search(c".."))?;
            site.operation = Op::ParentHeldStat;
            let parent = self.stat(&site, up.as_fd(), Call::Stat)?;
            if let Some(prior) = replay {
                let Some(hop) = prior.get(site.position) else {
                    return Err(site.stop(Reason::Changed));
                };
                site.check(hop.child, child)?;
                self.compare(&mut site, hop.parent, parent)?;
            }
            if let Some(restart) = records.restart {
                // This witness starts at a newly held /. Its parent must be
                // itself, even if an unrelated directory could reach root.
                site.check(restart, parent)?;
            }
            if let Some(hops) = records.parents.get(&child.object()) {
                for (hop, expected) in hops {
                    site.original = Some(hop.clone());
                    self.join(
                        site.clone(),
                        ManifestJoinKind::AncestryParent,
                        *expected,
                        parent,
                    )?;
                }
            }
            ancestry.push(ManifestParentRelation { child, parent });
            records.corroborate(&site, parent)?;
            if site.candidate(root, parent)? || site.candidate(child, parent)? {
                if replay.is_some_and(|prior| prior.len() != ancestry.len()) {
                    return Err(site.stop(Reason::Changed));
                }
                return Ok(ancestry);
            }
            cursor = Cursor::Reached(up);
            child = parent;
        }
    }

    fn recover(
        &mut self,
        base: BorrowedFd<'_>,
        records: &Originals,
        route: &mut Route<'_>,
    ) -> ProofResult<()> {
        let mut cursor = Cursor::Base(base);
        let site = Site::new(Initial, Recovery, Op::BaseHeldStat, 0);
        let mut child = self.stat(&site, base, Call::Stat)?;
        site.check(route.original.base, child)?;
        for (index, relation) in route.ancestry.iter().enumerate() {
            let mut site = Site::new(Initial, Recovery, Op::ParentSearchOpen, index);
            site.from = Some(child);
            site.name = Some(c"..".to_owned());
            site.check(relation.child, child)?;
            let up = self.open(&site, cursor.as_fd(), search(c".."))?;
            site.operation = Op::ParentHeldStat;
            let parent = self.stat(&site, up.as_fd(), Call::Stat)?;
            site.check(relation.parent, parent)?;
            let name = self.recover_name(up.as_fd(), *relation, index, records)?;
            route.recovered.push(ManifestDirectoryEdge {
                parent,
                child,
                name,
                original: None,
            });
            cursor = Cursor::Reached(up);
            child = parent;
        }
        let kind = ManifestJoinKind::RecoveredRoot;
        self.join(
            Site::new(Initial, Recovery, Op::Join(kind), route.ancestry.len()),
            kind,
            route.root,
            child,
        )?;
        route.recovered.reverse();
        Ok(())
    }

    fn recover_name(
        &mut self,
        parent: BorrowedFd<'_>,
        relation: ManifestParentRelation,
        index: usize,
        records: &Originals,
    ) -> ProofResult<CString> {
        let mut site = Site::new(Initial, Recovery, Op::ReadableOpen, index);
        site.recovering = Some(relation);
        site.from = Some(relation.parent);
        site.expected = Some(relation.child);
        let mut stream = self.stream(&mut site, parent)?;
        site.operation = Op::Read;
        let bindings = records.bindings.get(&relation.parent.object());
        for entry in 0.. {
            site.entry = Some(entry);
            let name = self
                .read(&site, &mut stream)?
                .ok_or_else(|| site.stop(Reason::NoMatchingEntry))?;
            let mut probe = site.clone();
            probe.operation = Op::MatchEntry;
            // Reserve hashing, positive and negative matching and diagnostic
            // spelling before filtering. The first tuple comparison is separate.
            self.charge(&probe, 4 * name.as_bytes().len().div_ceil(64))?;
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            probe.operation = Op::EntryNamedStat;

            let mut matches = bindings
                .and_then(|b| b.get(name.as_c_str()))
                .into_iter()
                .flatten();
            if let Some((position, named)) = matches.next() {
                probe.original = Some(position.clone());
                probe.expected = Some(*named);
                probe.named = Some(*named);
                // Recovery starts after every original forward was opened
                // and its held tuple matched the name. A terminal has no fd.
                if named.file_type == libc::S_IFDIR {
                    probe.original_held = Some(*named);
                }
            }
            if let Some((directory, position, role)) = &records.gap
                && directory.object() == relation.parent.object()
                && position.component.as_c_str() == name.as_c_str()
            {
                probe.original = Some(position.clone());
                probe.listed_gap = Some(*role);
                probe.expected = None;
                probe.check(*directory, relation.parent)?;
            }
            probe.name = Some(name);
            let result = self.stat(
                &probe,
                parent,
                no_follow(probe.name.as_deref().expect("entry")),
            );
            if probe.listed_gap.is_some() {
                return Err(match result {
                    Ok(found) => probe.unexpected_presence(NativeSelection::Complete(found)),
                    Err(mut error) => {
                        if error.errno == Some(libc::ENOENT) {
                            error.reason = Reason::ListedThenMissing;
                        }
                        error
                    },
                });
            }
            let found = match result {
                Err(e) if probe.named.is_none() && e.errno == Some(libc::ENOENT) => continue,
                other => other?,
            };
            if let Some(expected) = probe.named {
                // The stat prepaid only the first binding. Leave that binding
                // on the probe as context for any independent parent joins.
                probe.check(expected, found)?;
                // Keep one owned name even if the same binding was visited
                // many times. Restore the first position for parent joins.
                let first = probe.original.take();
                for (position, named) in matches {
                    probe.original = Some(position.clone());
                    self.compare(&mut probe, *named, found)?;
                }
                probe.original = first;
                probe.observed = None;
            }
            records.corroborate(&probe, found)?;
            // Even a sibling we would skip supplies a predecessor for the
            // directory it names. Reconcile it before reading another entry.
            if found.file_type == libc::S_IFDIR
                && let Some(hops) = records.parents.get(&found.object())
            {
                probe.related = probe.original.take();
                probe.named = Some(found);
                for (hop, saved_parent) in hops {
                    probe.original = Some(hop.clone());
                    self.join_at(
                        &mut probe,
                        ManifestJoinKind::EntryParent,
                        *saved_parent,
                        relation.parent,
                    )?;
                }
            }
            if !probe.candidate(relation.child, found)? {
                continue;
            }
            drop(stream);
            site.name = probe.name;
            site.named = Some(relation.child);
            site.operation = Op::ForwardSearchOpen;
            let reached = self.open(
                &site,
                parent,
                search(site.name.as_deref().expect("matching entry")),
            )?;
            site.operation = Op::ForwardHeldStat;
            site.check(
                relation.child,
                self.stat(&site, reached.as_fd(), Call::Stat)?,
            )?;
            return Ok(site.name.expect("matching entry"));
        }
        unreachable!("bounded stream")
    }
}

impl Proof<'_> {
    // Derive only the endpoint suffix. The full chronology and recovered
    // prefix remain independent evidence even after a parent pops an edge.
    fn endpoint(
        &mut self,
        route: &mut Route<'_>,
        stage: ValidationStage,
    ) -> ProofResult<Option<usize>> {
        for (index, edge) in route.recovered.iter().enumerate() {
            let site = Site::new(stage, Rooted, Op::CopyRecovered, index);
            self.charge(&site, edge.name.as_bytes().len().div_ceil(64))?;
        }
        route.endpoint.clone_from(&route.recovered);
        for (index, step) in route
            .original
            .steps
            .iter()
            .enumerate()
            .skip(route.arrival.unwrap_or(0))
        {
            match step {
                Step::Link { .. } => {},
                Step::Forward {
                    name, from, held, ..
                } => {
                    let mut site =
                        Site::new(stage, Rooted, Op::CopyEndpointName, route.endpoint.len());
                    site.from = Some(*from);
                    site.set_component(OriginalPosition {
                        index,
                        component: name.clone(),
                    });
                    let spelling = match site.name.take() {
                        Some(declared) => declared,
                        None => self.copy_expanded_name(&site, name.as_c_str())?,
                    };
                    route.endpoint.push(ManifestDirectoryEdge {
                        name: spelling,
                        parent: *from,
                        child: *held,
                        original: site.original,
                    });
                },
                Step::Parent { name, from, to } => {
                    if from.object() == to.object() {
                        // record() already corroborated both held observations.
                        continue;
                    }
                    let Some(edge) = route.endpoint.pop() else {
                        return Ok(Some(index));
                    };
                    if edge.original.is_none() {
                        let kind = ManifestJoinKind::RecoveredParent;
                        let mut site =
                            Site::new(stage, Recovery, Op::Join(kind), route.endpoint.len());
                        site.original = Some(OriginalPosition {
                            index,
                            component: name.clone(),
                        });
                        site.from = Some(*from);
                        site.name = Some(edge.name);
                        self.join(site, kind, edge.parent, *to)?;
                    }
                },
            }
        }
        Ok(None)
    }

    fn rooted_walk(
        &mut self,
        root: BorrowedFd<'_>,
        route: &Route<'_>,
        stage: ValidationStage,
        prefix: bool,
    ) -> ProofResult<Option<ManifestRootedGap>> {
        let mut cursor = Cursor::Base(root);
        let mut parent = route.root;
        let edges = if prefix {
            &route.recovered
        } else {
            &route.endpoint
        };
        for (index, edge) in edges.iter().enumerate() {
            let mut site = Site::new(stage, Rooted, Op::ForwardNamedStat, index);
            site.recovered_prefix = prefix;
            if let Some(original) = &edge.original {
                site.set_component(original.clone());
            } else {
                // Both the working site and the scoped-attempt log own a copy.
                site.operation = Op::CopyRecoveredSite;
                self.charge(&site, 2 * edge.name.as_bytes().len().div_ceil(64))?;
                site.operation = Op::ForwardNamedStat;
                site.name = Some(edge.name.clone());
            }
            site.check(edge.parent, parent)?;
            site.expected = Some(edge.child);
            site.named = Some(edge.child);
            site.from = Some(parent);
            let named = self.stat(&site, cursor.as_fd(), no_follow(&edge.name))?;
            site.check(edge.child, named)?;
            site.operation = Op::ForwardSearchOpen;
            let reached = self.open(&site, cursor.as_fd(), search(&edge.name))?;
            site.operation = Op::ForwardHeldStat;
            let held = self.stat(&site, reached.as_fd(), Call::Stat)?;
            site.check(named, held)?;
            site.check(edge.child, held)?;
            if edge.original.is_none() {
                site.operation = Op::ParentSearchOpen;
                site.expected = Some(edge.parent);
                site.from = Some(held);
                let up = self.open(&site, reached.as_fd(), search(c".."))?;
                site.operation = Op::ParentHeldStat;
                let observed = self.stat(&site, up.as_fd(), Call::Stat)?;
                site.check(edge.parent, observed)?;
                self.join(site, ManifestJoinKind::RecoveredParent, parent, observed)?;
            }
            cursor = Cursor::Reached(reached);
            parent = held;
        }
        if prefix {
            let kind = ManifestJoinKind::RecoveredBase;
            let mut site = Site::new(stage, Rooted, Op::Join(kind), edges.len());
            site.recovered_prefix = true;
            self.join(site, kind, route.original.base, parent)?;
            return Ok(None);
        }
        let kind = ManifestJoinKind::TerminalParent;
        let mut site = Site::new(stage, Rooted, Op::Join(kind), edges.len());
        site.set_component(OriginalPosition {
            index: route.original.steps.len(),
            component: route.original.endpoint.clone(),
        });
        site.from = Some(parent);
        self.join(site.clone(), kind, route.original.parent, parent)?;
        let name = route.original.endpoint.as_c_str();
        site.operation = if route.original.terminal {
            Op::TerminalNamedStat
        } else {
            Op::ForwardNamedStat
        };
        site.named = route.original.named;
        site.expected = site.named;
        if let Some(expected) = site.named {
            let terminal = self.stat(&site, cursor.as_fd(), no_follow(name))?;
            site.check(expected, terminal)?;
            return Ok(None);
        }
        self.live(&site, cursor.as_fd(), parent)?;
        let mut miss = |check| {
            site.absence_check = Some(check);
            match self.stat(&site, cursor.as_fd(), no_follow(name)) {
                Ok(found) => Err(site.unexpected_presence(NativeSelection::Complete(found))),
                Err(error) => error.miss(),
            }
        };
        let candidate = miss(AbsenceCheck::ReplayCandidate)?;
        let recheck = miss(AbsenceCheck::Recheck)?;
        let limit = self.name_limit(&site, cursor.as_fd())?;
        Ok(Some(ManifestRootedGap {
            candidate,
            recheck,
            limit,
        }))
    }

    fn root_join(
        &mut self,
        route: &Route<'_>,
        stage: ValidationStage,
        root: Tuple,
    ) -> ProofResult<()> {
        let kind = ManifestJoinKind::RootArrival;
        let index = route.arrival.unwrap_or(route.ancestry.len());
        let expected = match route.arrival {
            Some(0) => route.original.base,
            Some(i) => match &route.original.steps[i - 1] {
                Step::Link {
                    restart: Some(held),
                    ..
                } => *held,
                _ => route.original.expected(i - 1),
            },
            None => route.ancestry.last().expect("witnessed root").parent,
        };
        self.join(
            Site::new(stage, Rooted, Op::Join(kind), index),
            kind,
            expected,
            root,
        )
    }

    fn rooted(
        &mut self,
        root: BorrowedFd<'_>,
        route: &Route<'_>,
        stage: ValidationStage,
    ) -> ProofResult<Option<ManifestRootedGap>> {
        if !route.recovered.is_empty() {
            self.rooted_walk(root, route, stage, true)?;
        }
        self.rooted_walk(root, route, stage, false)
    }

    fn validate<'fd>(
        &mut self,
        base: BorrowedFd<'fd>,
        root: BorrowedFd<'_>,
        path: &CStr,
        initial: &mut Option<NativeSelection>,
    ) -> ProofResult<ManifestValidationOutcome<'fd>> {
        use ManifestValidationOutcome::*;
        let whole = Site::new(Initial, Original, Op::WholeStat, 0);
        let Some(selection) = self.selection(&whole, base, path, initial)? else {
            return Ok(Nonregular);
        };
        let mut records = Originals::default();
        let OriginalWalk::Present(original) =
            self.original(base, path, Some(selection), &mut records, None)?
        else {
            unreachable!("a positive walk rejects a missing endpoint")
        };
        let replay = Replay {
            base: original.base,
            steps: &original.steps,
            endpoint: &original.terminal,
            parent: original.terminal_parent,
            terminal: true,
            named: Some(original.named),
        };
        let (route, outside, _) = self.contain(base, root, &records, replay)?;
        if outside.is_none() || replay.linked() {
            let mut whole = Site::new(Closing, Original, Op::WholeStat, 0);
            whole.expected = Some(selection);
            whole.check(
                selection,
                self.selection(&whole, base, path, initial)?
                    .expect("closing checks even a nonregular result"),
            )?;
            let OriginalWalk::Present(repeated) =
                self.original(base, path, Some(selection), &mut records, Some(replay))?
            else {
                unreachable!("a positive replay rejects a missing endpoint")
            };
            self.close_route(
                base,
                root,
                &records,
                &route,
                Replay {
                    base: repeated.base,
                    steps: &repeated.steps,
                    endpoint: &repeated.terminal,
                    parent: repeated.terminal_parent,
                    terminal: true,
                    named: Some(repeated.named),
                },
                outside.as_ref(),
            )?;
        }
        if let Some(witness) = outside {
            return Ok(Outside {
                root: route.root,
                original: Box::new(original),
                witness,
                joins: std::mem::take(&mut self.joins),
            });
        }
        Ok(Confirmed(Box::new(ManifestPathProof {
            root: route.root,
            arrival: route.arrival,
            ancestry: route.ancestry,
            recovered: route.recovered,
            endpoint: route.endpoint,
            original,
            joins: std::mem::take(&mut self.joins),
            scoped: std::mem::take(&mut self.scoped),
        })))
    }

    fn contain<'a>(
        &mut self,
        base: BorrowedFd<'_>,
        root: BorrowedFd<'_>,
        records: &Originals,
        original: Replay<'a>,
    ) -> ProofResult<(
        Route<'a>,
        Option<ManifestOutsideWitness>,
        Option<ManifestRootedGap>,
    )> {
        let root_stat = Site::new(Initial, Rooted, Op::RootHeldStat, 0);
        let held = self.stat(&root_stat, root, Call::Stat)?;
        if base.as_raw_fd() == root.as_raw_fd() {
            root_stat.check(original.base, held)?;
        }
        records.corroborate(&root_stat, held)?;
        if original.named.is_none() {
            self.live(&root_stat, root, held)?;
        }
        let arrival = original.arrival(&root_stat, held)?;
        let mut route = Route {
            original,
            arrival,
            root: held,
            ancestry: Vec::new(),
            recovered: Vec::new(),
            endpoint: Vec::new(),
        };
        let mut self_parent = false;
        if arrival.is_none() {
            route.ancestry = self.ascend(base, records, held, None)?;
            self_parent = !root_stat
                .candidate(held, route.ancestry.last().expect("nonempty ascent").parent)?;
            if !self_parent {
                self.recover(base, records, &mut route)?;
            }
        }
        let mut departure = None;
        let mut gap = None;
        if !self_parent {
            self.root_join(&route, Initial, held)?;
            departure = self.endpoint(&mut route, Initial)?;
            if departure.is_none() {
                gap = self.rooted(root, &route, Initial)?;
            }
        }
        let outside = if self_parent {
            Some(ManifestOutsideWitness::SelfParent {
                ancestry: std::mem::take(&mut route.ancestry),
            })
        } else if let Some(departure) = departure {
            Some(ManifestOutsideWitness::Departure {
                arrival: arrival.ok_or_else(|| root_stat.stop(Reason::Changed))?,
                departure,
            })
        } else {
            None
        };
        Ok((route, outside, gap))
    }

    fn close_route(
        &mut self,
        base: BorrowedFd<'_>,
        root: BorrowedFd<'_>,
        records: &Originals,
        route: &Route<'_>,
        repeated: Replay<'_>,
        outside: Option<&ManifestOutsideWitness>,
    ) -> ProofResult<Option<ManifestRootedGap>> {
        let closing = Site::new(Closing, Rooted, Op::RootHeldStat, 0);
        let observed = self.stat(&closing, root, Call::Stat)?;
        closing.check(route.root, observed)?;
        if repeated.named.is_none() {
            self.live(&closing, root, observed)?;
        }
        if repeated.arrival(&closing, observed)? != route.arrival {
            return Err(closing.stop(Reason::Changed));
        }
        if let Some(ManifestOutsideWitness::SelfParent { ancestry }) = outside {
            self.ascend(base, records, observed, Some(ancestry))?;
            return Ok(None);
        }
        if repeated.named.is_none() && !route.ancestry.is_empty() {
            self.ascend(base, records, observed, Some(&route.ancestry))?;
        }
        self.root_join(route, Closing, observed)?;
        if let Some(ManifestOutsideWitness::Departure { departure, .. }) = outside {
            let mut replay = Route {
                original: repeated,
                root: observed,
                arrival: route.arrival,
                ancestry: Vec::new(),
                recovered: Vec::new(),
                endpoint: Vec::new(),
            };
            if self.endpoint(&mut replay, Closing)? != Some(*departure) {
                return Err(closing.stop(Reason::Changed));
            }
            return Ok(None);
        }
        // Replay::check_position joined every repeated position to this
        // chronology. Reuse the retained names, including popped edges.
        self.rooted(root, route, Closing)
    }
}

/// Validate an existing regular file or a provisional pre-build launch path. Supply the selected
/// manifest directory in both roles for local declarations, or a separately held
/// repository root for Git. No file content is opened. Ordinary links are resolved from their
/// live parent. No validation descriptor escapes. Launch requires fresh resolution.
///
/// Each observation requires the native evidence described by
/// [super::discover_manifest_path]. The 65,536-unit budget includes every
/// native attempt, including supplemental calls and ordinary retries of
/// unsupported scoped opens. At most three additional descriptors
/// are live. Closing repeats the original selection and both named walks.
/// Missing or incomparable evidence is insufficient, while disagreement
/// between comparable observations contradicts the proof.
///
/// By default, a native whole-operand ENOENT remains an OriginalError.
/// [ManifestPathDeclaration::pre_build_launch] can instead return
/// [ManifestValidationOutcome::BuildOutput] for a declared build. The first
/// missing declaration name must agree from both live directories through
/// closing. Every unresolved name must fit the deepest parent's finite
/// NAME_MAX in bytes. An unresolved parent hop cannot qualify. Revalidate
/// [ManifestPathDeclaration::existing_only] after building and before launch.
///
/// After an initial miss, two original walks must corroborate the same absent name, including
/// no-magic qualification on Linux for linked paths. Diagnostic failures
/// (including exhaustion of the shared allowance) and loss of a positive
/// selection at closing are separate uncertainty in [ManifestPathValidation::absence].
pub fn validate_manifest_path<'decl, 'fd>(
    declaration: ManifestPathDeclaration<'decl>,
    manifest_parent: BorrowedFd<'fd>,
    containment_root: BorrowedFd<'_>,
) -> Result<ManifestPathValidation<'decl, 'fd>, ManifestPathAdmissionError<'decl>> {
    validate_with(
        declaration,
        manifest_parent,
        containment_root,
        WORK_LIMIT,
        &Native,
    )
}

pub(in super::super) fn validate_with<'decl, 'fd>(
    declaration: ManifestPathDeclaration<'decl>,
    base: BorrowedFd<'fd>,
    root: BorrowedFd<'_>,
    remaining: usize,
    observations: &dyn Observations,
) -> Result<ManifestPathValidation<'decl, 'fd>, ManifestPathAdmissionError<'decl>> {
    use ManifestValidationOutcome::*;
    let mut absence = None;
    let mut build_refusal = None;
    let mut initial_selection = None;
    let outcome = match admitted_path(declaration)? {
        None => Lookup,
        Some(path) => {
            let mut proof = Proof {
                remaining,
                observations,
                joins: Vec::new(),
                scoped: Vec::new(),
            };
            proof
                .validate(base, root, &path, &mut initial_selection)
                .unwrap_or_else(|mut error| {
                    error.finish_name();
                    let original_error = error.reason == Reason::Native
                        && error.operation == Op::WholeStat
                        && matches!(
                            error.native,
                            Some(NativeOperation::Statx | NativeOperation::Fstatat)
                        );
                    if original_error && error.side == Original && error.errno == Some(libc::ENOENT)
                    {
                        use ManifestAbsenceUncertainty::*;
                        absence = Some(match error.stage {
                            Closing => ManifestPathAbsence::Uncertain(ClosingSelectionLost),
                            Initial => match proof.absence(
                                base,
                                &path,
                                declaration.pre_build.then_some(root),
                                &mut build_refusal,
                            ) {
                                Ok((evidence, Some(proof))) => {
                                    absence = Some(evidence);
                                    return BuildOutput {
                                        original_error: error,
                                        proof,
                                    };
                                },
                                Ok((evidence, None)) => evidence,
                                Err(mut stop) => {
                                    stop.finish_name();
                                    if declaration.pre_build {
                                        build_refusal = Some(match stop.reason {
                                            Reason::Changed
                                            | Reason::LostBinding
                                            | Reason::ListedThenMissing => {
                                                ManifestBuildRefusal::Contradiction
                                            },
                                            _ => ManifestBuildRefusal::Insufficient,
                                        });
                                        stop.scoped = std::mem::take(&mut proof.scoped);
                                    }
                                    ManifestPathAbsence::Uncertain(Stopped(stop))
                                },
                            },
                        });
                    }
                    error.scoped = proof.scoped;
                    match error.reason {
                        _ if original_error => OriginalError(error),
                        Reason::Changed | Reason::LostBinding => Contradiction(error),
                        _ => Insufficient(error),
                    }
                })
        },
    };
    Ok(ManifestPathValidation {
        build_refusal,
        absence,
        declaration,
        initial_selection: initial_selection.and_then(NativeSelection::metadata),
        initial_partial: match initial_selection {
            Some(NativeSelection::Partial(p)) => Some(p),
            _ => None,
        },
        outcome,
    })
}
