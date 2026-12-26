//! What the pages of all sections share: opening one, writing an entry from its form, and the
//! commands around the entries of a list.

use super::{
    action,
    actions::bare,
    advanced,
    advanced::{Advanced, Pages},
    bindings, confirm,
    format::{chords, clip_marked, count, describe_values, entry_label, title, DETAIL_CHARS},
    hooks, menu, message, plugin_lists, plugins, root_id, runners, send, show,
    table::Row,
    text, themes, variables,
    write::{back, write_form, Prepare, Question, Write, PERMANENT},
    InspectionCache,
};
use crate::{
    configuration_drafts::{
        groups_entries, key, within, ChangeKind, Draft, DraftChange, DraftNode, Inspection, Layer,
        NodeId,
    },
    session_palette::single_line,
};
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use yinz_plugin_sdk::{
    palette::{escape_literal, Choice, Field, Form, Response, Values},
    types::configuration::{timing, ConfigurationSnapshot, Destination, Edit, Node},
    Error, Host,
};

mod origins;
mod removed;
mod whole;
use origins::Origins;
pub(super) use removed::Removed;
use removed::{find, still_removed};
use whole::Whole;
pub(super) use whole::REPEATS;

/// Names no client. A draft opened for it shows the saved configuration.
const SAVED: &str = "";
/// What a list shows as the value of an entry that is gone.
pub(super) const REMOVED: &str = "Removed";
const RESTORE: &str = "Restore";
pub(super) const KEEP: &str = "Save session changes…";
/// A page names this many changes, each on one line.
const LINES: usize = 12;
const LINE_CHARS: usize = 120;

/// What outlasts the pages that show it.
#[derive(Default)]
pub(super) struct Memory {
    /// The drafts of the advanced editor by client and section, so that Esc loses nothing.
    drafts: RefCell<HashMap<(String, &'static str), Rc<Advanced>>>,
    origins: RefCell<Origins>,
    pub inspection: InspectionCache,
}

pub(super) type Kept = Rc<Memory>;

/// One section, as the client that opened the palette sees it.
#[derive(Clone)]
pub(super) struct Site {
    pub section: &'static text::Section,
    pub client: String,
    pub kept: Kept,
}

/// A section as it was when a page read it.
#[derive(Clone)]
pub(super) struct Opened {
    pub site: Site,
    pub draft: Draft,
    /// The list that a finished write goes back to.
    pub to: u64,
    /// When a change counts, if that is not at once. `None` follows the section.
    pub timing: Option<&'static str>,
    /// The edits of the whole section. Only [`Self::compared`] fills this in.
    pub wholes: Vec<Whole>,
}

/// What a form did to a draft.
pub(super) struct Changed {
    /// Such as `Ctrl b: Quit`.
    pub text: String,
    pub question: Option<Question>,
}

impl Changed {
    pub fn new(text: String) -> Self {
        Self {
            text,
            question: None,
        }
    }

    /// Ask before the entries in `taken` lose their place. An entry without values needs no
    /// line of its own.
    pub fn replacing(self, name: &str, path: &[String], taken: &[Node]) -> Result<Self, Error> {
        if taken.is_empty() {
            return Ok(self);
        }
        let values = describe_values(taken, path, false);
        let lines = (!values.is_empty()).then(|| format!("Now: {values}"));
        let question = format!("{name} is already in the list. Replace it?");
        Ok(Self {
            question: Question::new(&question, lines.into_iter().collect())?,
            ..self
        })
    }
}

/// The configuration that the pages of a section show: the saved one, if a running session does not
/// read the section, or else what the client has.
fn shown_for<'a>(snapshot: &ConfigurationSnapshot, client: &'a str, section: &str) -> &'a str {
    let timing = snapshot.section_timing.get(section);
    let saved_only = timing.map_or(["env", "plugin_runners"].contains(&section), |timing| {
        timing::permanent_only(timing)
    });
    if saved_only {
        SAVED
    } else {
        client
    }
}

/// The entries that the page of a section lists.
pub(super) fn listed<'a>(
    snapshot: &'a ConfigurationSnapshot,
    client: &str,
    section: &str,
) -> &'a [Node] {
    let nodes = snapshot.clients.get(shown_for(snapshot, client, section));
    let mut nodes = nodes.unwrap_or(&snapshot.saved).iter();
    let node = nodes.find(|node| node.name == section);
    node.map_or(&[], |node| &node.children)
}

/// The page of a section.
pub(super) fn page(host: &mut Host<'_>, site: &Site) -> Response {
    match site.section.name {
        "keybinds" => bindings::page(host, site),
        "context_menu" => menu::page(host, site),
        "env" => variables::page(host, site),
        "plugins" => plugins::page(host, site),
        "load_plugins" => plugin_lists::background(host, site),
        "overlay_tab_plugins" => plugin_lists::overlay(host, site),
        "plugin_text_sizes" => plugin_lists::text_sizes(host, site),
        "hooks" => hooks::page(host, site),
        "plugin_runners" => runners::page(host, site),
        _ => themes::page(host, site),
    }
}

/// The page of one entry by its position in the section. A key has its own.
pub(super) fn entry_page(host: &mut Host<'_>, opened: &Opened, indices: &[usize]) -> Response {
    let root = opened.root()?;
    let entry = indices
        .iter()
        .try_fold(root, |node, index| node.children().get(*index));
    let entry = entry.ok_or_else(|| message("The entry is no longer there"))?;
    match opened.site.section.name {
        "keybinds" => bindings::mode_page(host, &opened.site, &entry.node().name),
        "context_menu" => menu::form(opened, entry.id()),
        "env" => variables::form(opened, Some(entry)),
        "plugins" => plugins::form(opened, Some(entry)),
        "load_plugins" => plugin_lists::background_form(host, opened, entry),
        "overlay_tab_plugins" => plugin_lists::overlay_form(opened, entry),
        "plugin_text_sizes" => plugin_lists::text_size_form(opened, entry),
        "hooks" => hooks::form(opened, &entry.node().name),
        "plugin_runners" => runners::form(opened, Some(entry)),
        _ => themes::theme_page(host, &opened.site, &entry.node().name, opened.to),
    }
}

impl Site {
    /// Read the configuration. `to` is the list that a finished write goes back to.
    pub fn open(&self, host: &mut Host<'_>, to: u64) -> Result<Opened, Error> {
        self.at(self.kept.inspection.read(host)?, to)
    }

    /// A list has no view ID until the host opens it. Its choices take the return
    /// view from the activation request when they open a form.
    pub fn listing(&self, host: &mut Host<'_>) -> Result<Opened, Error> {
        self.open(host, 0)
    }

    pub fn at(&self, snapshot: Rc<ConfigurationSnapshot>, to: u64) -> Result<Opened, Error> {
        if self.section.name == REPEATS {
            self.kept.origins.borrow_mut().forget_old(&snapshot);
        }
        let client = shown_for(&snapshot, &self.client, self.section.name);
        let draft = Draft::open(snapshot.clone(), client, self.section.name).map_err(message)?;
        Ok(Opened {
            site: self.clone(),
            draft,
            to,
            timing: None,
            wholes: vec![],
        })
    }

    /// The title of a page below the section's own.
    pub fn title(&self, parts: &[&str]) -> String {
        let mut title = self.section.label.to_owned();
        for part in parts {
            title.push_str(" / ");
            title.push_str(part);
        }
        title
    }

    fn kept(&self) -> Option<Rc<Advanced>> {
        let kept = self.kept.drafts.borrow();
        kept.get(&(self.client.clone(), self.section.name)).cloned()
    }

    pub fn keep(&self, draft: Rc<Advanced>) {
        let key = (self.client.clone(), self.section.name);
        self.kept.drafts.borrow_mut().insert(key, draft);
    }

    pub fn discard(&self) {
        let key = (self.client.clone(), self.section.name);
        self.kept.drafts.borrow_mut().remove(&key);
    }

    /// Keep what the entries that this write changed were before.
    pub fn remember(&self, write: &Write, written: &ConfigurationSnapshot) {
        if self.section.name == REPEATS {
            let mut origins = self.kept.origins.borrow_mut();
            origins.add(&write.draft, &write.destination, written);
        }
    }

    /// The draft that the advanced editor continues, carried over to a newer configuration.
    pub fn advanced(&self, host: &mut Host<'_>) -> Result<Rc<Advanced>, Error> {
        let snapshot = self.kept.inspection.read(host)?;
        if let Some(kept) = self.kept().filter(|kept| kept.has_edits()) {
            kept.refresh(&snapshot);
            return Ok(kept);
        }
        let draft = Rc::new(Advanced::new(self.at(snapshot, 0)?.draft));
        self.keep(draft.clone());
        Ok(draft)
    }

    /// The rows that every section has around its entries.
    pub fn commands(&self, host: &mut Host<'_>, opened: &Opened) -> Result<Vec<Row>, Error> {
        let mut rows = self.unsaved_rows(None);
        let site = self.clone();
        rows.push(Row::bottom(
            "advanced",
            "Advanced editor…",
            "Edit every value, then apply all changes together.",
            move |host, request| {
                let draft = site.advanced(host)?;
                let (root, to) = (draft.root()?, request.scope().view);
                advanced::page(&Pages::new(&site, &draft, to), root, to)
            },
        ));
        rows.extend(opened.keep_row()?);
        rows.extend(opened.reset_rows());
        rows.extend(opened.removed_rows(host));
        Ok(rows)
    }

    /// What the advanced editor left for a review. Nothing if there are no changes. The rows
    /// lead back to `home`, or else to the page that shows them.
    pub fn unsaved_rows(&self, home: Option<u64>) -> Vec<Row> {
        let changes = self.kept().map_or(0, |kept| kept.changes());
        if changes == 0 {
            return vec![];
        }
        let (review, discard) = (self.clone(), self.clone());
        let status = format!("Unsaved changes: {changes}");
        vec![
            Row::status("status:unsaved", &status),
            Row::top(
                "review",
                "Review changes…",
                "See what changed, then apply it.",
                move |_, request| {
                    let kept = review.kept();
                    let kept = kept.ok_or_else(|| message("There are no changes to review"))?;
                    let to = home.unwrap_or(request.scope().view);
                    show(advanced::review(&review, &kept, to)?)
                },
            ),
            Row::top(
                "discard",
                "Discard changes…",
                "Drop them. Nothing was written yet.",
                move |_, request| {
                    let (site, to) = (discard.clone(), home.unwrap_or(request.scope().view));
                    let changes = count(changes, "unsaved change", "unsaved changes");
                    show(confirm(&format!("Discard {changes}?"), move |_| {
                        site.discard();
                        Ok(back(to, "Changes discarded"))
                    }))
                },
            ),
        ]
    }
}

impl Opened {
    pub fn root(&self) -> Result<&DraftNode, Error> {
        let root = self.draft.root();
        root.ok_or_else(|| message("The section was removed from this draft"))
    }

    /// The entries of the section.
    pub fn entries(&self) -> &[DraftNode] {
        self.draft.root().map_or(&[], DraftNode::children)
    }

    pub fn entry(&self, name: &str) -> Option<&DraftNode> {
        let mut entries = self.entries().iter();
        entries.find(|entry| key(&entry.node()) == name)
    }

    /// The lines of a description, and when a change counts.
    pub fn describe(&self, lines: impl IntoIterator<Item = String>) -> String {
        let timing = self.timing.or(self.draft.timing());
        let applies = timing.and_then(text::applies);
        let applies = applies.map(|applies| format!("{applies}."));
        let lines = lines.into_iter().chain(applies);
        let lines: Vec<_> = lines.filter(|line| !line.is_empty()).collect();
        escape_literal(&lines.join("\n"))
    }

    /// A form whose buttons apply `change` to the section.
    pub fn form(
        &self,
        title: &str,
        fields: Vec<Field>,
        change: impl Fn(&mut Draft, &Values) -> Result<Changed, Error> + 'static,
    ) -> Form {
        self.named_form(title, fields, vec![], change)
    }

    /// `path` is the entry that the page shows, with what each layer holds.
    fn named_form(
        &self,
        title: &str,
        fields: Vec<Field>,
        named: Vec<Vec<String>>,
        change: impl Fn(&mut Draft, &Values) -> Result<Changed, Error> + 'static,
    ) -> Form {
        let opened = self.clone();
        let prepare: Prepare = Rc::new(move |host, values: &Values, destination| {
            let change = |draft: &mut Draft| change(draft, values);
            let write = opened.write(host, destination, change)?;
            Ok(write.map(|mut write| {
                write.named = named.clone();
                write
            }))
        });
        let own = self.timing.map(timing::permanent_only);
        let permanent_only = own.unwrap_or_else(|| self.draft.permanent_only());
        let mut form = write_form(title, fields, permanent_only, self.to, prepare);
        form.description = self.describe([]);
        form
    }

    fn write(
        &self,
        host: &mut Host<'_>,
        destination: Destination,
        change: impl Fn(&mut Draft) -> Result<Changed, Error>,
    ) -> Result<Option<Write>, Error> {
        let mut draft = self.draft.clone();
        let mut changed = change(&mut draft)?;
        if draft.change_list().is_empty() {
            if destination == Destination::Session {
                return Ok(None);
            }
            // The session already holds this. Saving it still changes the saved configuration.
            let ordered = matches!(
                self.site.section.name,
                "context_menu" | "overlay_tab_plugins"
            );
            if !ordered {
                let snapshot = Rc::new(self.draft.snapshot().clone());
                draft = Draft::open(snapshot, SAVED, self.site.section.name).map_err(message)?;
                changed = change(&mut draft)?;
                if draft.change_list().is_empty() {
                    return Ok(None);
                }
            }
        }
        let text = changed.text;
        let changed_text = Rc::new(move |_: &ConfigurationSnapshot| text.clone());
        let mut write = Write::new(draft, destination, self.to, changed_text);
        write.first = changed.question.into_iter().collect();
        let site = self.site.clone();
        write.done = Rc::new(move |write, written| site.remember(write, written));
        self.finish_renames(host, &mut write)?;
        Ok(Some(write))
    }

    /// A form for one entry: what it holds in other layers, and buttons to take back what this
    /// palette changed or to remove it.
    pub fn entry_form(
        &self,
        id: NodeId,
        title: &str,
        help: &str,
        fields: Vec<Field>,
        buttons: Vec<Choice>,
        change: impl Fn(&mut Draft, &Values) -> Result<Changed, Error> + 'static,
    ) -> Result<Form, Error> {
        let path = self.draft.path(id).map_err(message)?;
        let mut form = self.named_form(title, fields, vec![path.clone()], change);
        let saved = self.saved_line(id, &path)?;
        form.description = self.describe([help.to_owned()].into_iter().chain(saved));
        form.actions.extend(buttons);
        form.actions.extend(self.reset_buttons(id)?);
        Ok(form)
    }

    /// Opens an entry in the advanced editor, for the values that its form does not have.
    pub fn advanced_button(&self, id: NodeId) -> Result<Choice, Error> {
        let path = self.draft.path(id).map_err(message)?;
        let entry = self.draft.entry(id).map_err(message)?.node();
        let (site, to) = (self.site.clone(), self.to);
        Ok(action("advanced", "Advanced editor…", move |host, _| {
            let draft = site.advanced(host)?;
            let id = draft.find(&path, &entry)?;
            advanced::page(&Pages::new(&site, &draft, to), id, to)
        }))
    }

    /// The saved values, if they are not those of the session.
    fn saved_line(&self, id: NodeId, path: &[String]) -> Result<Option<String>, Error> {
        if self.draft.permanent_only() {
            return Ok(None);
        }
        let only_here = || Some("Only this session has it. It is not saved.".into());
        let (snapshot, client) = (self.draft.snapshot(), &self.site.client);
        if path[0] == REPEATS {
            // The path does not tell which entry it is.
            let entry = self.draft.entry(id).map_err(message)?.node();
            return Ok(match self.saved_form(&entry) {
                Some(saved) if saved == entry => None,
                Some(saved) => Some(saved_values(&saved, path)),
                None => only_here(),
            });
        }
        let state = Inspection::new(snapshot, client).entry(path);
        let same = |a: &Node, b: &Node| a.properties == b.properties && a.children == b.children;
        Ok(match (state.saved, state.client) {
            (None, Some(_)) => only_here(),
            (Some(saved), Some(client))
                if !same(saved, client) || saved.arguments != client.arguments =>
            {
                // Layers can spell a key differently.
                if path[0] == "keybinds" && same(saved, client) {
                    return Ok(None);
                }
                Some(saved_values(saved, path))
            },
            _ => None,
        })
    }

    /// The entry that gives up a saved change of the only entry of its section. An older Yinz
    /// wrote the whole section with its first entry.
    fn forgotten(&self, id: NodeId) -> NodeId {
        let name = self.site.section.name;
        let mut managed = self.draft.snapshot().managed.iter();
        let whole = managed.all(|path| path[0] != name || path.len() == 1);
        let added = ["env", "plugin_runners", "plugin_text_sizes"].contains(&name);
        match self.draft.root() {
            Some(root) if added && whole && root.children().len() == 1 => root.id(),
            _ => id,
        }
    }

    /// Buttons that take back what this palette changed at one entry. If the entry took the
    /// place of another one, that one comes back.
    fn reset_buttons(&self, id: NodeId) -> Result<Vec<Choice>, Error> {
        let path = self.draft.path(id).map_err(message)?;
        let entry = self.draft.entry(id).map_err(message)?.node();
        let state = Inspection::new(self.draft.snapshot(), &self.site.client).entry(&path);
        let session = state.overridden && !self.draft.permanent_only();
        let label = title(&path);
        let mut buttons = vec![];
        for (offered, id_, name, destination, place) in [
            (
                session,
                "undo",
                "Undo session change",
                Destination::Session,
                "session change undone",
            ),
            (
                state.managed,
                "forget",
                "Forget saved change",
                Destination::Permanent,
                "saved change forgotten",
            ),
        ] {
            let mut wholes = self.wholes.iter();
            if let Some(whole) = wholes.find(|whole| whole.destination == destination) {
                buttons.extend(self.take_back_button(whole, &entry, [id_, name, place])?);
                continue;
            }
            // A change to the whole section covers its entries, and only the section can drop it.
            let id = match destination {
                Destination::Session => id,
                Destination::Permanent => self.forgotten(id),
            };
            let draft = self.draft.reset_only(id).ok().filter(|draft| {
                let edit = draft.edit(destination.clone());
                offered && edit.is_ok_and(|edit| edit.is_some())
            });
            let Some(draft) = draft else {
                continue;
            };
            let (opened, label) = (self.clone(), label.clone());
            let (path, entry) = (path.clone(), entry.clone());
            let reset = self.draft.path(id).map_err(message)?;
            buttons.push(action(id_, name, move |host, _| {
                let (mut draft, text) = (draft.clone(), label.clone());
                let changed = Rc::new(move |_: &ConfigurationSnapshot| text.clone());
                let around = opened.neighbors(host, &path, &entry, &destination);
                if let Some(removed) = &around.replaced {
                    draft.restore(removed.path.clone());
                }
                let mut write = Write::new(draft, destination.clone(), opened.to, changed);
                write.place = place;
                let part = path.last().map_or("", String::as_str);
                if !opened.uses(part, &destination).is_empty() {
                    let changes = opened.reset_changes(host, reset.clone(), &destination)?;
                    let deleted = |change: &DraftChange| change.kind == ChangeKind::Removed;
                    if changes.concat().iter().any(deleted) {
                        let lines = opened.reset_lines(&changes, &destination);
                        let question = format!("{name} to {label}?");
                        write.first.extend(Question::new(&question, lines)?);
                    }
                }
                let (opened, path) = (opened.clone(), path.clone());
                write.more = Rc::new(move |written| match &around.replaced {
                    Some(removed) => Some(format!("{} restored", removed.name(&opened))),
                    // An entry that is still there took no other one's place.
                    None => still_removed(&opened, &around.beside)
                        .filter(|_| !opened.lists(written, &path)),
                });
                write.run(host, None)
            }));
        }
        Ok(buttons)
    }

    /// A button that opens the page to remove an entry.
    pub fn remove_button(&self, id: NodeId, label: &str, warning: Option<String>) -> Choice {
        let (opened, name) = (self.clone(), label.to_owned());
        let button = format!("Remove {}…", self.site.section.entry.to_lowercase());
        action("remove", &button, move |_, _| {
            let path = opened.draft.path(id).map_err(message)?;
            let (at, text) = (path.clone(), format!("{name} removed"));
            let mut form = opened.named_form(
                &format!("Remove {name}?"),
                vec![],
                vec![path.clone()],
                move |draft, _| {
                    remove(draft, id, &at)?;
                    Ok(Changed::new(text.clone()))
                },
            );
            let values = opened.draft.entry(id).map_err(message)?.node();
            let values = describe_values(&[values], &path, false);
            let mut lines = vec![];
            if !values.is_empty() {
                lines.push(format!("Now: {values}"));
            }
            lines.extend(warning.clone());
            form.description = opened.describe([clip_marked(&lines.join("\n"), DETAIL_CHARS)]);
            show(form)
        })
    }

    /// The command that saves the session's changes to the whole section.
    fn keep_row(&self) -> Result<Option<Row>, Error> {
        let unsaved = self.against_saved()?;
        if self.draft.permanent_only() || unsaved.is_empty() {
            return Ok(None);
        }
        let site = self.site.clone();
        Ok(Some(Row::bottom(
            "keep",
            KEEP,
            "Save this whole section as the session has it now.",
            move |host, request| {
                let opened = site.open(host, request.scope().view)?;
                let changes = opened.against_saved()?;
                if changes.is_empty() {
                    return Err(message("There are no longer any session changes to save."));
                }
                show(opened.save_form(&changes, opened.to))
            },
        )))
    }

    /// The commands that take back every change to the section.
    pub fn reset_rows(&self) -> Vec<Row> {
        let snapshot = self.draft.snapshot();
        let name = self.site.section.name;
        let state = Inspection::new(snapshot, &self.site.client).entry(&[name.to_owned()]);
        let resets = [
            (
                state.overridden && !self.draft.permanent_only(),
                "undo-all",
                "Undo session changes…",
                "Go back to the saved section.",
                Destination::Session,
            ),
            (
                state.managed,
                "forget-all",
                "Forget saved changes…",
                "Go back to your own configuration file.",
                Destination::Permanent,
            ),
        ];
        let resets = resets.into_iter().filter(|(offered, ..)| *offered);
        let rows = resets.map(|(_, id, label, help, destination)| {
            let opened = self.clone();
            Row::bottom(id, label, help, move |host, request| {
                let opened = opened.site.open(host, request.scope().view)?;
                show(opened.reset_form(host, label, destination.clone())?)
            })
        });
        rows.collect()
    }

    /// Whether the page of the section lists the entry at this path in another inspection.
    fn lists(&self, snapshot: &ConfigurationSnapshot, path: &[String]) -> bool {
        let client = shown_for(snapshot, &self.site.client, self.site.section.name);
        let nodes = snapshot.clients.get(client).unwrap_or(&snapshot.saved);
        find(nodes, path).is_some()
    }

    /// How the session's section differs from the saved one.
    fn against_saved(&self) -> Result<Vec<DraftChange>, Error> {
        let (snapshot, name) = (self.draft.snapshot(), self.site.section.name);
        let session = self.draft.original();
        if self.draft.saved().map_err(message)? == session {
            return Ok(vec![]);
        }
        let session = match session {
            Some(session) => session.clone(),
            // The session has removed the last entry.
            None if groups_entries(&[name.to_owned()]) => bare(name),
            None => return Ok(vec![]),
        };
        let mut saved = Draft::open(Rc::new(snapshot.clone()), SAVED, name).map_err(message)?;
        saved.replace_section(session).map_err(message)?;
        Ok(saved.change_list())
    }

    fn save_form(&self, changes: &[DraftChange], to: u64) -> Form {
        let (draft, label) = (self.draft.clone(), self.site.section.label);
        let site = self.site.clone();
        let prepare: Prepare = Rc::new(move |_, _: &Values, destination| {
            let changed = Rc::new(move |_: &ConfigurationSnapshot| label.to_owned());
            let mut write = Write::new(draft.clone(), destination, to, changed);
            write.named = vec![vec![draft.name().to_owned()]];
            let site = site.clone();
            write.done = Rc::new(move |write, written| site.remember(write, written));
            Ok(Some(write))
        });
        let title = self.site.title(&["save session changes"]);
        let mut form = write_form(&title, vec![], true, to, prepare);
        form.description = escape_literal(&change_lines(changes));
        form
    }

    fn reset_form(
        &self,
        host: &mut Host<'_>,
        label: &str,
        destination: Destination,
    ) -> Result<Form, Error> {
        let (section, to) = (self.site.section, self.to);
        let draft = self
            .draft
            .reset_only(root_id(&self.draft)?)
            .map_err(message)?;
        let changes = self.reset_changes(host, vec![section.name.to_owned()], &destination)?;
        let mut lines = self.reset_lines(&changes, &destination);
        if section.name == "themes" {
            // An inspection has the names of the themes without their colors.
            let all = changes.concat();
            let gone = |name: &str| {
                all.iter()
                    .any(|change| change.path[1..] == [name.to_owned()])
            };
            let mut names = themes::changed_in(self.draft.snapshot(), &destination);
            names.retain(|name| !gone(name));
            if !names.is_empty() {
                let names = Vec::from_iter(names).join(", ");
                lines.push(format!("Brings back the earlier colors of: {names}"));
            }
        }
        if lines.is_empty() {
            lines.push("This changes no values.".into());
        }
        let label = label.trim_end_matches('…');
        let question = format!("{label} to {}?", section.label);
        let session = destination == Destination::Session;
        let mut form = confirm(&question, move |host| {
            let changed = Rc::new(move |_: &ConfigurationSnapshot| section.label.to_owned());
            let mut write = Write::new(draft.clone(), destination.clone(), to, changed);
            write.named = vec![vec![section.name.to_owned()]];
            write.place = if session {
                "session changes undone"
            } else {
                "saved changes forgotten"
            };
            write.run(host, None)
        });
        form.submit_label = label.into();
        let lines = lines.join("\n");
        form.description = escape_literal(&clip_marked(&lines, DETAIL_CHARS));
        Ok(form)
    }

    /// What a reset does to the layer that it writes. The second list is what else it does to
    /// this session, which loses its own changes with the saved ones. Only the host has the files.
    fn reset_changes(
        &self,
        host: &mut Host<'_>,
        path: Vec<String>,
        destination: &Destination,
    ) -> Result<[Vec<DraftChange>; 2], Error> {
        let snapshot = Rc::new(self.draft.snapshot().clone());
        let edit = Edit {
            revision: snapshot.revision.clone(),
            destination: destination.clone(),
            patches: vec![],
            reset: vec![path],
            preview: true,
        };
        let after = send(host, edit)?;
        let name = self.site.section.name;
        let changes = |client: &str| {
            let mut nodes = themes::nodes(&after, client).iter();
            let node = nodes.find(|node| node.name == name).cloned();
            let mut draft = Draft::open(snapshot.clone(), client, name).map_err(message)?;
            let node = node.unwrap_or_else(|| bare(name));
            draft.replace_section(node).map_err(message)?;
            Ok::<_, Error>(draft.change_list())
        };
        if *destination == Destination::Session {
            return Ok([changes(&self.site.client)?, vec![]]);
        }
        let saved = changes(SAVED)?;
        if self.draft.permanent_only() {
            return Ok([saved, vec![]]);
        }
        let known: Vec<_> = saved.iter().map(change_line).collect();
        let mut session = changes(&self.site.client)?;
        session.retain(|change| !known.contains(&change_line(change)));
        Ok([saved, session])
    }

    /// What a reset does to each entry, with what still names those that it deletes.
    fn reset_lines(
        &self,
        changes: &[Vec<DraftChange>; 2],
        destination: &Destination,
    ) -> Vec<String> {
        let titles = |kind: ChangeKind| {
            let mut titles: Vec<String> = vec![];
            for change in changes.iter().flatten().filter(|it| it.kind == kind) {
                let title = title(&change.path);
                if !titles.contains(&title) {
                    titles.push(title);
                }
            }
            titles
        };
        let mut lines = vec![];
        let deleted = titles(ChangeKind::Removed);
        let themes = self.site.section.name == "themes";
        lines.extend(match &deleted[..] {
            [] => None,
            [name] if themes => Some(format!("Deletes the theme {name} and all its colors")),
            names if themes => Some(format!(
                "Deletes these themes and all their colors: {}",
                names.join(", ")
            )),
            names => Some(format!("Deletes: {}", names.join(", "))),
        });
        for name in &deleted {
            let uses = self.uses(name, destination).join(", ");
            lines.extend(match uses.is_empty() {
                true => None,
                false if themes => Some(format!("{name} is in use as {uses}")),
                false => Some(format!("These still use {name}: {uses}")),
            });
        }
        let back = titles(ChangeKind::Added);
        if !back.is_empty() {
            lines.push(format!("Brings back: {}", back.join(", ")));
        }
        let mut others = vec![];
        for (changes, layer) in changes.iter().zip(["", "This session: "]) {
            let mut changes = changes.clone();
            changes.retain(|it| !matches!(it.kind, ChangeKind::Added | ChangeKind::Removed));
            let line = |change| format!("{layer}{}", change_line(change).trim_start_matches("~ "));
            others.extend(changes.iter().map(line));
        }
        lines.extend(clipped_lines(&others).lines().map(str::to_owned));
        lines
    }

    /// Where the session and, for a saved change, the saved configuration name this entry.
    fn uses(&self, name: &str, destination: &Destination) -> Vec<String> {
        let snapshot = self.draft.snapshot();
        let mut found: Vec<String> = vec![];
        for client in [&*self.site.client, SAVED] {
            if client == SAVED && *destination == Destination::Session {
                continue;
            }
            let uses = match self.site.section.name {
                "plugins" => plugins::uses(snapshot, client, name),
                "themes" => themes::used(themes::nodes(snapshot, client), name),
                _ => vec![],
            };
            for used in uses {
                if !found.contains(&used) {
                    found.push(used);
                }
            }
        }
        found
    }
}

/// `Saved: 50%`
fn saved_values(saved: &Node, path: &[String]) -> String {
    let values = describe_values(std::slice::from_ref(saved), path, false);
    let values = if values.is_empty() {
        "no values".into()
    } else {
        values
    };
    let values = clip_marked(&single_line(&values), LINE_CHARS);
    format!("Saved: {values}")
}

/// Put an entry in place of the one called `old`, or at the end. Returns the other entries that
/// lose their place to it.
pub(super) fn put(
    draft: &mut Draft,
    parent: NodeId,
    old: Option<&str>,
    node: Node,
) -> Result<Vec<Node>, Error> {
    let children = draft.entry(parent).map_err(message)?.children();
    let found = old.and_then(|old| {
        let mut children = children.iter();
        children.find(|child| key(&child.node()) == old)
    });
    let change = match found {
        Some(child) if child.node() == node => return Ok(vec![]),
        Some(child) => draft.stage_replace(child.id(), node),
        None => draft.stage_insert(parent, children.len(), node),
    };
    let change = change.map_err(message)?;
    let taken = change.collisions().iter().map(|(_, node)| node.clone());
    let taken = taken.collect();
    draft.apply(change, true).map_err(message)?;
    Ok(taken)
}

/// Remove an entry. A draft of the saved configuration knows it only by its path.
fn remove(draft: &mut Draft, id: NodeId, path: &[String]) -> Result<(), Error> {
    if draft.entry(id).is_ok() {
        return draft.remove(id).map_err(message);
    }
    let mut node = draft.root();
    for part in &path[1..] {
        node = node.and_then(|node| {
            let mut children = node.children().iter();
            children.find(|child| key(&child.node()) == *part)
        });
    }
    match node.map(DraftNode::id) {
        Some(id) => draft.remove(id).map_err(message),
        None => Ok(()),
    }
}

/// Changes as lines: `+` for added, `-` for removed and `~` for changed.
pub(super) fn change_lines(changes: &[DraftChange]) -> String {
    let lines: Vec<_> = changes.iter().map(change_line).collect();
    clipped_lines(&lines)
}

pub(super) fn clipped_lines(lines: &[String]) -> String {
    let more = lines.len().saturating_sub(LINES);
    let shown = lines.iter().take(LINES);
    let mut shown: Vec<_> = shown
        .map(|line| clip_marked(&single_line(line), LINE_CHARS))
        .collect();
    if more > 0 {
        shown.push(format!("…and {more} more"));
    }
    shown.join("\n")
}

fn change_line(change: &DraftChange) -> String {
    let path = &change.path;
    let name = |node: &Option<Node>| {
        let mut path = path.clone();
        if let (Some(node), Some(part)) = (node, path.last_mut()) {
            *part = key(node);
        }
        title(&path)
    };
    let values = |node: &Option<Node>| describe_values(node.as_slice(), path, false);
    let with = |sign: &str, name: String, values: String| {
        if values.is_empty() {
            format!("{sign} {name}")
        } else {
            format!("{sign} {name}: {values}")
        }
    };
    match change.kind {
        ChangeKind::Added => with("+", name(&change.new), values(&change.new)),
        ChangeKind::Removed => with("-", name(&change.old), values(&change.old)),
        ChangeKind::Changed => {
            let (old, new) = (name(&change.old), name(&change.new));
            let name = if old == new {
                new
            } else {
                format!("{old} → {new}")
            };
            let mut shown = [values(&change.old), values(&change.new)];
            if shown[0] == shown[1] {
                // The label of an action leaves out most of its values.
                let all = |node: &Option<Node>| describe_values(node.as_slice(), &[], false);
                shown = [all(&change.old), all(&change.new)];
            }
            let [old, new] = shown;
            let blank = |text: String| {
                if text.is_empty() {
                    "nothing".into()
                } else {
                    text
                }
            };
            format!("~ {name}: {} → {}", blank(old), blank(new))
        },
        ChangeKind::Reordered => {
            let children = change.new.as_ref().map_or(&[][..], |node| &node.children);
            let names = children.iter().map(|child| match child.name.as_str() {
                "bind" => chords(child),
                name => entry_label(path, name),
            });
            let names = names.collect::<Vec<_>>().join(", ");
            if path.len() == 1 {
                return format!("~ New order: {names}");
            }
            format!("~ {}, new order: {names}", title(path))
        },
        ChangeKind::Reset => format!("- {} (goes back to its earlier value)", title(path)),
    }
}

/// The session's earlier changes that Save permanently leaves out, if there are any.
pub(super) fn left_out_lines(draft: &Draft) -> Option<String> {
    let left_out = draft.left_out().unwrap_or_default();
    if left_out.is_empty() {
        return None;
    }
    let lines = left_out.iter().map(|value| {
        debug_assert!(matches!(value.layer, Layer::Client(_)));
        let values = describe_values(&value.current, &value.path, value.section);
        format!("{}: {values}", title(&value.path))
    });
    let lines: Vec<_> = lines.collect();
    Some(format!(
        "{PERMANENT} leaves out these earlier session changes:\n{}",
        clipped_lines(&lines)
    ))
}
