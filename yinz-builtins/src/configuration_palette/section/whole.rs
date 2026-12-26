//! Edits that wrote a whole section because it can list an entry several times. Such entries have
//! no path of their own, so a change to one of them takes the place of every record in the
//! section. What happened to each entry then shows only in a comparison with the layer below.

use super::{
    super::plugin_lists::replace,
    removed::{still_removed, Removed},
    *,
};

/// The section that can list an entry several times, with other options each time.
pub(in super::super) const REPEATS: &str = "load_plugins";

/// What one kind of edit did to the entries of the section.
#[derive(Clone)]
pub(in super::super) struct Whole {
    pub(super) destination: Destination,
    /// The entries that a reset of the section brings back.
    below: Vec<Node>,
    now: Vec<Node>,
    /// The entries that were changed, before and after. Any others were removed or added, as far
    /// as these pages know.
    changed: Vec<[Node; 2]>,
}

impl Whole {
    fn new(destination: Destination, below: &[Node], now: &[Node], origins: &Origins) -> Self {
        let mut whole = Self {
            destination,
            below: below.to_vec(),
            now: now.to_vec(),
            changed: vec![],
        };
        let [gone, new] = whole.changes();
        let changed = new.into_iter().filter_map(|new| {
            let old = origins.of(&whole.destination, new)?;
            gone.contains(&old).then(|| [old.clone(), new.clone()])
        });
        whole.changed = changed.collect();
        whole
    }

    /// The entries that are no longer there as they were, and those that are there instead or
    /// were added.
    fn changes(&self) -> [Vec<&Node>; 2] {
        [(&self.below, &self.now), (&self.now, &self.below)].map(|(nodes, others)| {
            let mut others: Vec<_> = others.iter().collect();
            let mut left: Vec<_> = nodes.iter().collect();
            left.retain(|node| {
                let same = others.iter().position(|other| other == node);
                same.map(|index| others.swap_remove(index)).is_none()
            });
            left
        })
    }

    /// What this entry was before its change, if that is certain.
    fn earlier(&self, entry: &Node) -> Option<&Node> {
        let mut changed = self.changed.iter();
        changed.find_map(|[old, new]| (new == entry).then_some(old))
    }

    /// The entries that are gone. One that only has other values now is not.
    pub(super) fn removed(&self) -> Vec<&Node> {
        let [mut gone, _] = self.changes();
        gone.retain(|node| self.changed.iter().all(|[old, _]| old != *node));
        gone
    }

    /// Whether nothing else differs once `now` gives way to `earlier`.
    fn ends_with(&self, now: Option<&Node>, earlier: Option<&Node>) -> bool {
        let [gone, new] = self.changes();
        gone.into_iter().eq(earlier) && new.into_iter().eq(now)
    }
}

impl Opened {
    /// What a session edit of the whole section did, if there was one.
    pub(super) fn session_whole(&self) -> Option<Whole> {
        let (snapshot, section) = (self.draft.snapshot(), self.site.section.name);
        let mut records = snapshot.overrides.iter().filter(|patch| !patch.reset);
        let written = records.any(|patch| patch.path == [REPEATS]);
        if section != REPEATS || !written || self.draft.permanent_only() {
            return None;
        }
        Some(self.against_session())
    }

    /// Whether a saved edit wrote the whole section.
    pub(super) fn saved_as_whole(&self) -> bool {
        let mut managed = self.draft.snapshot().managed.iter();
        self.site.section.name == REPEATS && managed.any(|path| *path == [REPEATS])
    }

    /// What a saved edit of the whole section did, if there was one. Only the host has the files.
    pub(super) fn saved_whole(&self, host: &mut Host<'_>) -> Option<Whole> {
        if !self.saved_as_whole() {
            return None;
        }
        let snapshot = self.draft.snapshot();
        let now = listed(snapshot, SAVED, REPEATS);
        let below = send(
            host,
            Edit {
                revision: snapshot.revision.clone(),
                destination: Destination::Permanent,
                patches: vec![],
                reset: vec![vec![REPEATS.to_owned()]],
                preview: true,
            },
        );
        // Without an answer there is nothing to offer.
        if below.is_err() {
            self.site.kept.inspection.forget();
        }
        let below = below.as_ref();
        let below = below.map_or(now, |below| listed(below, SAVED, REPEATS));
        let origins = self.site.kept.origins.borrow();
        Some(Whole::new(Destination::Permanent, below, now, &origins))
    }

    /// How the session's entries differ from the saved ones, whatever the reason.
    fn against_session(&self) -> Whole {
        let snapshot = self.draft.snapshot();
        let [below, now] =
            [SAVED, &self.site.client].map(|client| listed(snapshot, client, REPEATS));
        let origins = self.site.kept.origins.borrow();
        Whole::new(Destination::Session, below, now, &origins)
    }

    /// For the page of an entry, whose buttons and texts depend on those edits.
    pub(in super::super) fn compared(&self, host: &mut Host<'_>) -> Self {
        let wholes = self.session_whole().into_iter();
        Self {
            wholes: wholes.chain(self.saved_whole(host)).collect(),
            ..self.clone()
        }
    }

    /// The saved entry that this one of the session is, or was before a change. Nothing if there
    /// is none or if that is not certain.
    pub(in super::super) fn saved_form(&self, entry: &Node) -> Option<Node> {
        let session = self.against_session();
        if session.below.contains(entry) {
            return Some(entry.clone());
        }
        if self.session_whole().is_none() {
            // Edits of one entry follow its name, if no other entry has the same.
            let named = |nodes: &[Node]| -> Vec<Node> {
                let nodes = nodes.iter().filter(|node| node.name == entry.name);
                nodes.cloned().collect()
            };
            if let ([saved], [_]) = (&named(&session.below)[..], &named(&session.now)[..]) {
                return Some(saved.clone());
            }
        }
        session.earlier(entry).cloned()
    }

    /// Whether the list does not have this entry.
    pub(super) fn lacks(&self, node: &Node) -> bool {
        !listed(self.draft.snapshot(), &self.site.client, REPEATS).contains(node)
    }

    /// A draft that puts `earlier` in the place of `now`, in the layer that the edit wrote.
    /// If this takes back the last change, the record of the section goes too.
    pub(super) fn take_back(
        &self,
        whole: &Whole,
        now: Option<&Node>,
        earlier: Option<&Node>,
    ) -> Result<Draft, Error> {
        let client = match whole.destination {
            Destination::Session => self.site.client.as_str(),
            Destination::Permanent => SAVED,
        };
        let snapshot = Rc::new(self.draft.snapshot().clone());
        let mut draft = Draft::open(snapshot, client, REPEATS).map_err(message)?;
        let root = root_id(&draft)?;
        if whole.ends_with(now, earlier) {
            return draft.reset_only(root).map_err(message);
        }
        let children = draft.root().map_or(&[][..], DraftNode::children);
        let found = now.and_then(|now| children.iter().find(|entry| entry.node() == *now));
        match (found.map(DraftNode::id), earlier) {
            (Some(id), Some(earlier)) => replace(&mut draft, id, earlier.clone())?,
            (Some(id), None) => draft.remove(id).map_err(message)?,
            (None, Some(earlier)) => {
                let added = draft.insert_beside(root, earlier.clone());
                added.map_err(message)?;
            },
            (None, None) => {},
        }
        Ok(draft)
    }

    /// The button that takes back what an edit of the whole section did to one entry. Nothing if
    /// it left this entry alone. An entry whose earlier values are not certain goes away, and the
    /// message names those that can be restored.
    pub(super) fn take_back_button(
        &self,
        whole: &Whole,
        entry: &Node,
        [id, name, place]: [&'static str; 3],
    ) -> Result<Option<Choice>, Error> {
        let stands_for = match whole.destination {
            Destination::Session => Some(entry.clone()),
            Destination::Permanent => self.saved_form(entry),
        };
        let Some(now) = stands_for.filter(|now| whole.changes()[1].contains(&now)) else {
            return Ok(None);
        };
        let earlier = whole.earlier(&now);
        let draft = self.take_back(whole, Some(&now), earlier)?;
        let path = vec![REPEATS.to_owned(), now.name.clone()];
        let (certain, destination) = (earlier.is_some(), whole.destination.clone());
        let opened = self.clone();
        Ok(Some(action(id, name, move |host, _| {
            let label = title(&path);
            let changed = Rc::new(move |_: &ConfigurationSnapshot| label.clone());
            let mut write = Write::new(draft.clone(), destination.clone(), opened.to, changed);
            write.place = place;
            let site = opened.site.clone();
            write.done = Rc::new(move |write, written| site.remember(write, written));
            let mut others = vec![];
            if !certain {
                others = opened.removed(host);
                others.retain(|other: &Removed| {
                    other.path == path
                        && other.is_saved() == (destination == Destination::Permanent)
                });
            }
            let opened = opened.clone();
            write.more = Rc::new(move |_| still_removed(&opened, &others));
            write.run(host, None)
        })))
    }
}
