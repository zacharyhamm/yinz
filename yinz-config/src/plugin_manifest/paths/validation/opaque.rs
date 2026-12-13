//! Stationary Linux directory jumps. No spelling obtained from an opaque
//! link is consulted. Only the original input and fresh descriptors drive
//! the second walk. The first walk can veto, never supply, an observation.
use super::*;
use std::sync::Arc;
use ManifestPathComponent as Component;
use ManifestPathOrigin as Origin;

type Name = Arc<CStr>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Role {
    #[default]
    ManifestParent,
    Root,
    Cursor,
    Prefix,
    Qualified,
    LinkParent,
    Local,
    Restart,
    Parent,
    Reader,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Value {
    Object(Tuple),
    Missing(ManifestNativeMiss),
    Target(ManifestLinkTarget),
    Qualified,
    QualificationLoop,
    Recovered(Name),
}

#[derive(Debug)]
pub(crate) struct Fact {
    pub side: ValidationSide,
    pub operation: Op,
    pub index: usize,
    pub source: Option<OriginalPosition>,
    pub parent: Option<Tuple>,
    pub value: Value,
}

#[derive(Debug, Default)]
pub(crate) struct History {
    /// The owner role and (for recovery) entry reached at a cutoff.
    pub role: Role,
    pub entry: Option<Name>,
    pub whole: Option<Result<NativeSelection, Box<Site>>>,
    pub facts: Vec<Fact>,
    pub ascent: Vec<ManifestParentRelation>,
    pub names: Vec<Name>,
    recovered: HashMap<(ObjectKey, Name), Tuple>,
    pub comparisons: Vec<(Tuple, Tuple)>,
    pub selected: Option<Tuple>,
    pub endpoint: Option<(Tuple, Component, Option<Tuple>)>,
}

#[derive(Debug, Default)]
pub(crate) struct Report {
    pub initial: History,
    pub closing: Option<History>,
    pub outside: Option<ManifestParentRelation>,
    pub stop: Option<Box<Site>>,
    pub scoped: Vec<ScopedAttempt>,
    pub remaining: usize,
}

pub(crate) fn validate<'a>(
    declaration: ManifestPathDeclaration<'a>,
    base: BorrowedFd<'_>,
    root: BorrowedFd<'_>,
) -> Result<Option<Report>, ManifestPathAdmissionError<'a>> {
    run(declaration, base, root, WORK_LIMIT, &Native)
}

pub(crate) fn run<'a>(
    declaration: ManifestPathDeclaration<'a>,
    base: BorrowedFd<'_>,
    root: BorrowedFd<'_>,
    budget: usize,
    observations: &dyn Observations,
) -> Result<Option<Report>, ManifestPathAdmissionError<'a>> {
    let Some(path) = admitted_path(declaration)? else {
        return Ok(None);
    };
    let input = Input {
        manifest_parent: base,
        containment_root: root,
        path: &path,
        pre_build: false,
    };
    let mut proof = Proof::new(budget, observations);
    let mut report = Report::default();
    let result = Pass::new(&mut proof, &mut report.initial, None, &mut report.outside)
        .resolve(input)
        .and_then(|()| {
            Pass::new(
                &mut proof,
                report.closing.insert(History::default()),
                Some(&report.initial),
                &mut report.outside,
            )
            .resolve(input)
        });
    report.stop = result.err();
    report.scoped = proof.scoped;
    report.remaining = proof.remaining;
    Ok(Some(report))
}

type Bindings = HashMap<ObjectKey, HashMap<Name, Vec<(Option<OriginalPosition>, Option<Tuple>)>>>;

struct Pass<'a, 'obs> {
    proof: &'a mut Proof<'obs>,
    history: &'a mut History,
    prior: Option<&'a History>,
    outside: &'a mut Option<ManifestParentRelation>,
    stage: ValidationStage,
    objects: HashMap<ObjectKey, Tuple>,
    anchor: Option<Tuple>,
    bindings: Bindings,
    parents: HashMap<ObjectKey, Vec<(Option<OriginalPosition>, Tuple)>>,
    links: Originals,
}

fn request<'a>(fd: BorrowedFd<'_>, call: Call<'a>) -> Request<'a> {
    Request {
        fd: fd.as_raw_fd(),
        phase: None,
        call,
    }
}

fn follow(name: &CStr) -> Call<'_> {
    Call::OpenAt {
        name,
        flags: SEARCH_FLAGS & !libc::O_NOFOLLOW,
    }
}

impl<'a, 'obs> Pass<'a, 'obs> {
    fn new(
        proof: &'a mut Proof<'obs>,
        history: &'a mut History,
        prior: Option<&'a History>,
        outside: &'a mut Option<ManifestParentRelation>,
    ) -> Self {
        Self {
            proof,
            history,
            prior,
            outside,
            stage: if prior.is_some() { Closing } else { Initial },
            anchor: None,
            objects: HashMap::new(),
            bindings: HashMap::new(),
            parents: HashMap::new(),
            links: Originals::default(),
        }
    }

    fn site(&self, side: ValidationSide, op: Op, index: usize) -> Site {
        Site::new(self.stage, side, op, index)
    }

    fn check(&mut self, s: &Site, old: Tuple, now: Tuple) -> ProofResult<()> {
        self.proof.compare(&mut s.clone(), old, now)?;
        self.history.comparisons.push((old, now));
        Ok(())
    }

    // Every name and held stat, even a sibling encountered during recovery,
    // must report the same kind of mount ID. Reobserving an object pins its ID.
    fn observe(&mut self, s: &Site, m: Tuple) -> ProofResult<()> {
        self.proof.charge(s, 1)?;
        if !matches!(m.attachment, NativeAttachment::Mount { .. })
            || self.anchor.is_some_and(|first| first.agrees(m).is_err())
        {
            return Err(s.gap(EvidenceGap::Incomparable, Some(m)));
        }
        self.anchor.get_or_insert(m);
        if let Some(&old) = self.objects.get(&m.object()) {
            self.check(s, old, m)?;
        } else {
            self.objects.insert(m.object(), m);
        }
        Ok(())
    }

    // Source targets are compared once at LinkRead. Never rescan a whole
    // supplying target for each component. Arc-backed positions are O(1) to retain.
    fn record(&mut self, s: &Site, value: Value) -> ProofResult<()> {
        self.proof.charge(s, 1)?;
        let fact = Fact {
            side: s.side,
            operation: s.operation,
            index: s.position,
            source: s.original.clone(),
            parent: s.from,
            value,
        };
        let i = self.history.facts.len();
        self.history.facts.push(fact);
        let Some(prior) = self.prior else {
            return Ok(());
        };
        let Some(old) = prior.facts.get(i) else {
            return Err(s.stop(Reason::Changed));
        };
        let now = &self.history.facts[i];
        let mut site = s.clone();
        site.related = old.source.clone();
        let len = now
            .source
            .as_ref()
            .map_or(0, |p| p.component.as_bytes().len());
        self.proof.charge(&site, 1 + len.div_ceil(64))?;
        self.proof.observations.comparison(&site);
        let source = |p: &OriginalPosition| {
            (
                p.index,
                p.component.origin(),
                p.component.range(),
                p.component.name.clone(),
            )
        };
        if (
            old.side,
            old.operation,
            old.index,
            old.parent,
            old.source.as_ref().map(source),
        ) != (
            now.side,
            now.operation,
            now.index,
            now.parent,
            now.source.as_ref().map(source),
        ) {
            return Err(site.stop(Reason::Changed));
        }
        match (&old.value, &now.value) {
            (Value::Object(a), Value::Object(b)) => self.check(&site, *a, *b),
            (Value::Target(a), Value::Target(b)) => {
                self.proof
                    .compare_target(site, LinkComparison::Closing, a, b)
            },
            (Value::Recovered(a), Value::Recovered(b)) => {
                self.proof
                    .charge(&site, b.to_bytes_with_nul().len().div_ceil(64))?;
                if a != b {
                    return Err(site.stop(Reason::Changed));
                }
                Ok(())
            },
            (a, b) if a == b => Ok(()),
            _ => Err(site.stop(Reason::Changed)),
        }
    }

    fn held(
        &mut self,
        s: &Site,
        fd: BorrowedFd<'_>,
        expected: Option<Tuple>,
    ) -> ProofResult<Tuple> {
        let m = self.proof.stat(s, fd, Call::Stat)?;
        self.observe(s, m)?;
        self.record(s, Value::Object(m))?;
        if let Some(expected) = expected {
            self.check(s, expected, m)?;
        }
        if s.operation == Op::ParentHeldStat {
            self.parent(s, s.from.expect("child"), m)?;
        }
        self.proof.live(s, fd, m)?;
        Ok(m)
    }

    fn parent(&mut self, s: &Site, child: Tuple, parent: Tuple) -> ProofResult<()> {
        self.proof.charge(s, 1)?;
        let entries = self.parents.entry(child.object()).or_default();
        for (pos, old) in entries.iter() {
            let mut join = s.clone();
            join.related = pos.clone();
            self.proof.compare(&mut join, *old, parent)?;
            self.history.comparisons.push((*old, parent));
        }
        entries.push((s.original.clone(), parent));
        Ok(())
    }

    fn up(&mut self, mut s: Site, fd: BorrowedFd<'_>, child: Tuple) -> ProofResult<(Owner, Tuple)> {
        self.history.role = Role::Cursor;
        s.operation = Op::ParentSearchOpen;
        s.from = Some(child);
        let next = self.proof.open(&s, fd, search(c".."))?;
        self.history.role = Role::Parent;
        s.operation = Op::ParentHeldStat;
        let parent = self.held(&s, next.as_fd(), None)?;
        Ok((next, parent))
    }

    // The first overlapping name comparison during enumeration is reserved
    // with the stat by Proof::request. Additional occurrences pay separately.
    fn named(
        &mut self,
        s: &Site,
        fd: BorrowedFd<'_>,
        name: &Name,
        missing: bool,
    ) -> ProofResult<Option<Tuple>> {
        let mut probe = s.clone();
        self.history.entry = Some(name.clone());
        let from = s.from.expect("named parent");
        let entry = s.operation == Op::EntryNamedStat;
        self.proof
            .charge(s, 1 + 4 * name.to_bytes_with_nul().len().div_ceil(64))?;
        // A listed Initial route name remains a binding even before
        // Closing has found its own candidate. Do not filter a lost edge.
        if entry
            && let Some(&old) = self
                .prior
                .and_then(|p| p.recovered.get(&(from.object(), name.clone())))
        {
            probe.named = Some(old);
            probe.expected = Some(old);
        }
        let previous = self
            .bindings
            .entry(from.object())
            .or_default()
            .entry(name.clone())
            .or_default();
        if let Some((source, m)) = previous.first() {
            probe.related = source.clone();
            probe.named = *m;
            if entry {
                probe.original = source.clone();
            }
        }
        if !entry
            && !missing
            && let Some(Fact {
                value: Value::Object(old),
                ..
            }) = self
                .prior
                .and_then(|p| p.facts.get(self.history.facts.len()))
        {
            probe.expected = Some(*old);
        }
        let m = match self.proof.stat(&probe, fd, no_follow(name)) {
            Ok(m) if missing || previous.first().is_some_and(|(_, m)| m.is_none()) => {
                return Err(probe.unexpected_presence(NativeSelection::Complete(m)))
            },
            Ok(m) => m,
            Err(mut e) if entry && e.errno == Some(libc::ENOENT) => {
                if previous.first().is_some_and(|(_, m)| m.is_none()) {
                    e.reason = Reason::ListedThenMissing;
                }
                return Err(e);
            },
            Err(e) if missing => {
                let miss = e.miss()?;
                previous.push((s.original.clone(), None));
                self.record(s, Value::Missing(miss))?;
                return Ok(None);
            },
            Err(mut e) => {
                if e.errno == Some(libc::ENOENT) && probe.expected.is_some() {
                    e.reason = Reason::LostBinding;
                }
                return Err(e);
            },
        };
        if entry
            && let Some(old) = probe.named
            && previous.is_empty()
        {
            probe.check(old, m)?;
            self.history.comparisons.push((old, m));
        }
        for (i, (pos, old)) in previous.iter().enumerate() {
            let old = old.expect("checked absent binding");
            probe.related = pos.clone();
            if entry && i == 0 {
                probe.check(old, m)?;
            } else {
                self.proof.compare(&mut probe, old, m)?;
            }
            self.history.comparisons.push((old, m));
        }
        previous.push((s.original.clone(), Some(m)));
        self.observe(s, m)?;
        if !entry {
            self.record(s, Value::Object(m))?;
        }
        if m.file_type == libc::S_IFDIR && name.as_ref() != c"." {
            self.parent(s, m, from)?;
        }
        Ok(Some(m))
    }

    fn whole(&mut self, input: Input<'_, '_, '_>) -> ProofResult<Option<Tuple>> {
        let s = self.site(Original, Op::WholeStat, 0);
        let result = self.proof.whole(input, &s);
        self.history.whole = Some(result.clone());
        match result {
            Ok(selection) => {
                let m = s.required_selection(selection)?;
                self.observe(&s, m)?;
                self.record(&s, Value::Object(m))?;
                if !matches!(m.file_type, libc::S_IFREG | libc::S_IFDIR) {
                    return Err(s.stop(Reason::Changed));
                }
                Ok(Some(m))
            },
            Err(error) => {
                let miss = error.miss()?;
                self.record(&s, Value::Missing(miss))?;
                Ok(None)
            },
        }
    }

    fn component(
        &mut self,
        s: &mut Site,
        source: &Source,
        bytes: &[u8],
        range: Range<usize>,
    ) -> ProofResult<Component> {
        s.target_range = Some(range.clone());
        // Scan was reserved at source admission. Pay for validation, CString,
        // Arc allocation, subsequent key hashing and diagnostic spelling.
        self.proof
            .charge(s, 1 + 6 * (range.len() + 1).div_ceil(64))?;
        let mut name = Component::from_bytes(&bytes[range.clone()], range)
            .ok_or_else(|| s.stop(Reason::InvalidRecord))?;
        if let Some((position, target)) = &source.link {
            name.origin = Origin::Link(position.index);
            name.declaration = position.component.declaration_range();
            name.target = Some(target.clone());
        }
        s.original = Some(OriginalPosition {
            index: s.position,
            component: name.clone(),
        });
        Ok(name)
    }

    fn link(
        &mut self,
        mut s: Site,
        input: Input<'_, '_, '_>,
        fd: BorrowedFd<'_>,
        name: &Component,
    ) -> ProofResult<(Owner, Tuple, Option<ManifestLinkTarget>)> {
        // A nested target is already under a positively qualified declaration
        // prefix. Require independent qualification of the local link as well.
        let declared = name.origin() == Origin::Declaration;
        self.history.role = if declared {
            Role::ManifestParent
        } else {
            Role::LinkParent
        };
        s.operation = Op::QualificationOpen;
        let prefix;
        let (base, path) = if declared {
            let end = name.range.end;
            self.proof.charge(&s, 3 * (end + 1).div_ceil(64))?;
            prefix = CString::new(&input.path.to_bytes()[..end])
                .map_err(|_| s.stop(Reason::InvalidRecord))?;
            (input.manifest_parent, prefix.as_c_str())
        } else {
            (fd, name.as_c_str())
        };
        let qualified = match self.proof.request(&s, request(base, Call::Qualify(path))) {
            Ok(Reply::Qualified(raw)) => {
                let owner = Owner::new(raw);
                self.history.role = Role::Qualified;
                self.record(&s, Value::Qualified)?;
                s.operation = Op::QualificationHeldStat;
                Some(self.held(&s, owner.as_fd(), None)?)
            },
            Err(e) if declared && e.errno == Some(libc::ELOOP) => {
                // Compare the qualification itself before spending work on
                // provider identification. ELOOP alone does not prove a jump.
                self.record(&s, Value::QualificationLoop)
                    .map_err(|mut stop| {
                        stop.native = e.native;
                        stop.errno = e.errno;
                        stop
                    })?;
                // ELOOP applies to the entire expansion. Only support a
                // decimal procfs descriptor link on this very parent mount.
                // An ordinary wrapper may hide arbitrary cancelled edges.
                let parent = s.from.expect("link parent");
                let link = s.named.expect("link binding");
                self.proof
                    .charge(&s, 1 + name.as_bytes().len().div_ceil(64))?;
                if link.device != parent.device
                    || link.attachment != parent.attachment
                    || !name.as_bytes().iter().all(u8::is_ascii_digit)
                {
                    return Err(e);
                }
                self.history.role = Role::LinkParent;
                let Reply::FilesystemType(kind) =
                    self.proof.request(&s, request(fd, Call::FilesystemType))?
                else {
                    unreachable!("fstatfs reply")
                };
                self.history.role = Role::ManifestParent;
                if kind != libc::PROC_SUPER_MAGIC {
                    return Err(e);
                }
                None
            },
            Err(e) => return Err(e),
            _ => unreachable!("qualified fd"),
        };
        s.operation = Op::ForwardSearchOpen;
        self.history.role = Role::Prefix;
        let selected = {
            let probe = self.proof.open(&s, base, follow(path))?;
            s.operation = Op::ForwardHeldStat;
            self.held(&s, probe.as_fd(), qualified)?
        };
        s.operation = Op::ForwardSearchOpen;
        self.history.role = Role::LinkParent;
        let local = self.proof.open(&s, fd, follow(name.as_c_str()))?;
        s.operation = Op::ForwardHeldStat;
        self.history.role = Role::Local;
        self.held(&s, local.as_fd(), Some(selected))?;
        self.history.role = Role::LinkParent;
        s.operation = Op::LinkRecheck;
        self.named(&s, fd, &name.name, false)?;
        let target = if qualified.is_some() {
            s.operation = Op::LinkRead;
            let target = self.proof.read_target(&s, fd, name.as_c_str())?;
            self.record(&s, Value::Target(target.clone()))?;
            let key = (s.from.expect("link parent").object(), name.name.clone());
            if let Some((position, old)) = self.links.targets.get(&key) {
                let mut repeated = s.clone();
                repeated.related = Some(position.clone());
                self.proof
                    .compare_target(repeated, LinkComparison::Repeated, old, &target)?;
            } else {
                self.links.targets.insert(
                    key,
                    (s.original.clone().expect("link position"), target.clone()),
                );
            }
            s.operation = Op::LinkRecheck;
            self.named(&s, fd, &name.name, false)?;
            s.operation = Op::PushTarget;
            self.proof
                .charge(&s, 1 + target.as_bytes().len().div_ceil(64))?;
            Some(target)
        } else {
            None
        };
        Ok((local, selected, target))
    }

    fn prefix(
        &mut self,
        input: Input<'_, '_, '_>,
        mut current: Tuple,
    ) -> ProofResult<(Owner, usize, usize)> {
        let mut cursor = Cursor::Base(input.manifest_parent);
        let mut stack = Vec::new();
        let mut source = Source::default();
        for index in 0.. {
            self.history.role = Role::Cursor;
            let mut s = self.site(Original, Op::TargetComponent, index);
            s.from = Some(current);
            let bytes = source
                .link
                .as_ref()
                .map_or(input.path.to_bytes(), |(_, t)| t.as_bytes());
            let Some(range) = source.span.next(bytes) else {
                s.operation = Op::Resume;
                self.proof.charge(&s, 1)?;
                let Some((previous, expected)) = stack.pop() else {
                    return Err(s.stop(Reason::InvalidRecord));
                };
                s.original = source.link.map(|(p, _)| p);
                self.check(&s, expected, current)?;
                source = previous;
                continue;
            };
            let name = self.component(&mut s, &source, bytes, range)?;
            if name.as_c_str() == c".." {
                let (owner, parent) = self.up(s, cursor.as_fd(), current)?;
                cursor = Cursor::Reached(owner);
                current = parent;
                continue;
            }
            s.operation = Op::ForwardNamedStat;
            let m = self
                .named(&s, cursor.as_fd(), &name.name, false)?
                .expect("positive");
            s.named = Some(m);
            if m.file_type == libc::S_IFLNK {
                let (owner, selected, target) =
                    self.link(s.clone(), input, cursor.as_fd(), &name)?;
                let Some(target) = target else {
                    self.history.selected = Some(selected);
                    return Ok((owner, source.span.offset, index + 1));
                };
                drop(owner);
                if target.as_bytes().starts_with(b"/") {
                    self.history.role = Role::Cursor;
                    s.operation = Op::RestartOpen;
                    let root = self.proof.open(&s, cursor.as_fd(), search(c"/"))?;
                    self.history.role = Role::Restart;
                    s.operation = Op::RestartHeldStat;
                    current = self.held(&s, root.as_fd(), self.links.restart)?;
                    self.links.restart = Some(current);
                    cursor = Cursor::Reached(root);
                }
                stack.push((source, selected));
                source = Source {
                    span: Span::default(),
                    link: Some((s.original.expect("position"), target)),
                };
            } else {
                if m.file_type != libc::S_IFDIR {
                    return Err(s.stop(Reason::Changed));
                }
                if name.as_c_str() == c"." {
                    self.check(&s, current, m)?;
                }
                s.operation = Op::ForwardSearchOpen;
                let owner = self
                    .proof
                    .open(&s, cursor.as_fd(), search(name.as_c_str()))?;
                s.operation = Op::ForwardHeldStat;
                current = self.held(&s, owner.as_fd(), Some(m))?;
                cursor = Cursor::Reached(owner);
            }
        }
        unreachable!()
    }

    fn departure(&mut self, s: &Site, child: Tuple, parent: Tuple) -> Box<Site> {
        *self.outside = Some(ManifestParentRelation { child, parent });
        let mut stop = s.stop(Reason::Changed);
        stop.operation = Op::ParentHeldStat;
        stop.from = Some(child);
        stop.observed = Some(parent);
        stop
    }

    fn suffix(
        &mut self,
        start: BorrowedFd<'_>,
        path: &CStr,
        mut span: Span,
        index: usize,
        root: Tuple,
        selection: Option<Tuple>,
        side: ValidationSide,
    ) -> ProofResult<()> {
        let mut cursor = Cursor::Base(start);
        let mut current = self.history.selected.expect("opaque selection");
        let bytes = path.to_bytes();
        for i in index.. {
            self.history.role = Role::Cursor;
            let mut s = self.site(side, Op::Suffix, i);
            s.from = Some(current);
            let range = span
                .next(bytes)
                .ok_or_else(|| s.stop(Reason::InvalidRecord))?;
            let last = range.end == bytes.len();
            let name = self.component(&mut s, &Source::default(), bytes, range)?;
            if name.as_c_str() == c".." {
                let (owner, parent) = self.up(s.clone(), cursor.as_fd(), current)?;
                if current == root {
                    return Err(self.departure(&s, current, parent));
                }
                cursor = Cursor::Reached(owner);
                current = parent;
                continue;
            }
            let dot = name.as_c_str() == c".";
            s.operation = if last {
                Op::TerminalNamedStat
            } else {
                Op::ForwardNamedStat
            };
            if last {
                if dot {
                    return Err(s.stop(Reason::InvalidRecord));
                }
                self.proof.live(&s, cursor.as_fd(), current)?;
                if let Some((parent, terminal, _)) = self.history.endpoint.clone() {
                    self.check(&s, parent, current)?;
                    self.proof
                        .charge(&s, 1 + name.as_bytes().len().div_ceil(64))?;
                    if terminal.name != name.name {
                        return Err(s.stop(Reason::Changed));
                    }
                }
                s.expected = selection;
                if selection.is_none() {
                    s.absence_check = Some(if side == Original && self.stage == Initial {
                        AbsenceCheck::Candidate
                    } else {
                        AbsenceCheck::ReplayCandidate
                    });
                    self.named(&s, cursor.as_fd(), &name.name, true)?;
                    s.absence_check = Some(AbsenceCheck::Recheck);
                    self.named(&s, cursor.as_fd(), &name.name, true)?;
                    self.proof.live(&s, cursor.as_fd(), current)?;
                    self.history.endpoint.get_or_insert((current, name, None));
                    return Ok(());
                }
            }
            let named = self
                .named(&s, cursor.as_fd(), &name.name, false)?
                .expect("positive");
            s.named = Some(named);
            if last {
                self.check(&s, selection.expect("positive"), named)?;
                self.history
                    .endpoint
                    .get_or_insert((current, name.clone(), Some(named)));
                if named.file_type == libc::S_IFREG {
                    return Ok(());
                }
            }
            if named.file_type != libc::S_IFDIR {
                return Err(s.stop(Reason::Changed));
            }
            if dot {
                self.check(&s, current, named)?;
            }
            let parent = current;
            let (owner, child) = self.down(s.clone(), cursor.as_fd(), name.as_c_str(), named)?;
            current = child;
            cursor = Cursor::Reached(owner);
            if side == Rooted && !dot {
                let (_, back) = self.up(s.clone(), cursor.as_fd(), child)?;
                self.history.role = Role::Cursor;
                self.check(&s, parent, back)?;
            }
            if last {
                return Ok(());
            }
        }
        unreachable!()
    }

    fn down(
        &mut self,
        mut s: Site,
        fd: BorrowedFd<'_>,
        name: &CStr,
        named: Tuple,
    ) -> ProofResult<(Owner, Tuple)> {
        if s.side == Rooted {
            s.operation = Op::CopyScopedName;
            self.proof
                .charge(&s, name.to_bytes_with_nul().len().div_ceil(64))?;
        }
        s.operation = Op::ForwardSearchOpen;
        let owner = self.proof.open(&s, fd, search(name))?;
        self.history.role = Role::Cursor;
        s.operation = Op::ForwardHeldStat;
        let child = self.held(&s, owner.as_fd(), Some(named))?;
        Ok((owner, child))
    }

    // Search alone establishes the outside witness. No listing precedes
    // arrival at the pinned root, even if a parent is unreadable.
    fn ascend(&mut self, start: BorrowedFd<'_>, root: Tuple) -> ProofResult<()> {
        let mut child = self.history.selected.expect("opaque selection");
        let mut cursor = Cursor::Base(start);
        for index in 0.. {
            self.history.role = Role::Cursor;
            let mut s = self.site(Recovery, Op::ParentHeldStat, index);
            s.ancestry_witness = true;
            s.from = Some(child);
            self.proof.charge(&s, 1)?;
            if child == root {
                return Ok(());
            }
            let (owner, parent) = self.up(s.clone(), cursor.as_fd(), child)?;
            self.history
                .ascent
                .push(ManifestParentRelation { child, parent });
            if parent == child {
                return Err(self.departure(&s, child, parent));
            }
            cursor = Cursor::Reached(owner);
            child = parent;
        }
        unreachable!()
    }

    fn recover(&mut self, mut owner: Owner) -> ProofResult<()> {
        for index in 0..self.history.ascent.len() {
            let relation = self.history.ascent[index];
            let mut s = self.site(Recovery, Op::ParentSearchOpen, index);
            s.recovering = Some(relation);
            let (next, parent) = self.up(s.clone(), owner.as_fd(), relation.child)?;
            self.check(&s, relation.parent, parent)?;
            s.from = Some(parent);
            s.expected = Some(relation.child);
            let name = {
                self.history.role = Role::Reader;
                let mut stream = self.proof.stream(&mut s, next.as_fd())?;
                s.operation = Op::ForwardHeldStat;
                self.held(&s, stream.as_fd(), Some(parent))?;
                let mut entry = 0;
                loop {
                    s.entry = Some(entry);
                    self.history.role = Role::Reader;
                    self.history.entry = None;
                    s.operation = Op::Read;
                    let name = self
                        .proof
                        .read(&s, &mut stream)?
                        .ok_or_else(|| s.stop(Reason::NoMatchingEntry))?;
                    entry += 1;
                    s.operation = Op::MatchEntry;
                    self.proof
                        .charge(&s, 1 + 2 * name.as_bytes_with_nul().len().div_ceil(64))?;
                    if matches!(name.to_bytes(), b"." | b"..") {
                        continue;
                    }
                    let name: Name = name.into();
                    self.history.role = Role::Parent;
                    s.operation = Op::EntryNamedStat;
                    let found = self.named(&s, next.as_fd(), &name, false)?.expect("entry");
                    self.proof.charge(&s, 1)?;
                    if s.candidate(relation.child, found)? {
                        break name;
                    }
                }
            };
            s.operation = Op::CopyRecovered;
            self.record(&s, Value::Recovered(name.clone()))?;
            self.down(s, next.as_fd(), &name, relation.child)?;
            self.history
                .recovered
                .insert((parent.object(), name.clone()), relation.child);
            self.history.names.push(name);
            owner = next;
        }
        Ok(())
    }

    fn resolve(mut self, input: Input<'_, '_, '_>) -> ProofResult<()> {
        let selection = self.whole(input)?;
        let bytes = self.site(Original, Op::DeclarationBytes, 0);
        self.proof.charge(
            &bytes,
            2 * input.path.to_bytes_with_nul().len().div_ceil(64),
        )?;
        let base = self.held(
            &self.site(Original, Op::BaseHeldStat, 0),
            input.manifest_parent,
            None,
        )?;
        self.history.role = Role::Root;
        let root = self.held(
            &self.site(Rooted, Op::RootHeldStat, 0),
            input.containment_root,
            None,
        )?;
        let (owner, offset, index) = self.prefix(input, base)?;
        self.suffix(
            owner.as_fd(),
            input.path,
            Span { offset },
            index,
            root,
            selection,
            Original,
        )?;
        self.ascend(owner.as_fd(), root)?;
        self.recover(owner)?;
        self.history.role = Role::Root;
        let mut cursor = Cursor::Base(input.containment_root);
        let mut current = self.held(
            &self.site(Rooted, Op::RootHeldStat, 0),
            cursor.as_fd(),
            Some(root),
        )?;
        for i in (0..self.history.names.len()).rev() {
            let name = self.history.names[i].clone();
            let mut s = self.site(Rooted, Op::ForwardNamedStat, i);
            s.recovered_prefix = true;
            s.from = Some(current);
            let child = self.history.ascent[i].child;
            s.expected = Some(child);
            let named = self
                .named(&s, cursor.as_fd(), &name, false)?
                .expect("recovered");
            self.check(&s, child, named)?;
            s.named = Some(named);
            let (owner, held) = self.down(s.clone(), cursor.as_fd(), &name, named)?;
            cursor = Cursor::Reached(owner);
            let (_, back) = self.up(s.clone(), cursor.as_fd(), held)?;
            self.history.role = Role::Cursor;
            self.check(&s, current, back)?;
            current = held;
        }
        let join = self.site(Rooted, Op::Join(ManifestJoinKind::RecoveredBase), index);
        self.check(&join, self.history.selected.expect("selected"), current)?;
        self.suffix(
            cursor.as_fd(),
            input.path,
            Span { offset },
            index,
            root,
            selection,
            Rooted,
        )?;
        if let Some(prior) = self.prior {
            self.history.role = Role::Cursor;
            self.proof.charge(&join, 1)?;
            if prior.facts.len() != self.history.facts.len() {
                return Err(join.stop(Reason::Changed));
            }
        }
        Ok(())
    }
}
