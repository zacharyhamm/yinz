use crate::session_palette::subsequence;
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashSet},
    rc::Rc,
};
use yinz_errors::prelude::Result as Formatted;
use yinz_plugin_sdk::{
    palette::{
        self, choice, escape_literal, multiline, sanitize, text, ActionList, Choice, Form, Input,
        Outcome, Page, Request, Response, Root, Source, Values,
    },
    protocol::DumpSessionLayout,
    types::{
        data::{EventType, LayoutInfo, LayoutMetadata, LayoutParsingError},
        internal_ids::TabId,
    },
    Capabilities, Error, Event, Host, Plugin, PluginCommand, TypedReply,
};

const PAGE: usize = 98;
/// Escaping can grow each character to five bytes. This stays below the 256 KiB reply limit.
const DETAIL_CHARS: usize = 16_384;

pub type FormatError = fn(LayoutParsingError) -> Formatted<String>;
pub type FormatSource = fn(&str) -> Formatted<String>;

/// Lists, opens, saves and manages layouts. One inventory serves every client.
#[derive(Clone)]
pub struct LayoutPalette(Rc<State>);

struct State {
    /// Unset until the first inventory event.
    layouts: RefCell<Option<Rc<Vec<Layout>>>>,
    format_error: FormatError,
    format_source: FormatSource,
}

#[derive(Clone)]
struct Layout {
    /// The JSON pair of builtin flag and raw name.
    id: String,
    name: String,
    file: Option<String>,
    contents: Contents,
}

#[derive(Clone)]
enum Contents {
    Valid(LayoutInfo),
    Invalid(LayoutParsingError),
}

impl Layout {
    fn valid(info: LayoutInfo) -> Self {
        let (id, name, file) = match &info {
            LayoutInfo::BuiltIn(name) => (layout_id(true, name), name.clone(), None),
            LayoutInfo::File(file, _) => (
                layout_id(false, file),
                file.rsplit('/').next().unwrap_or_default().to_owned(),
                Some(file.clone()),
            ),
            LayoutInfo::Stringified(_) => (
                json(serde_json::json!([false, false])),
                "Inline layout".into(),
                None,
            ),
        };
        Self {
            id,
            name,
            file,
            contents: Contents::Valid(info),
        }
    }

    fn invalid(name: String, error: LayoutParsingError) -> Self {
        Self {
            id: layout_id(false, &name),
            name: name.clone(),
            file: Some(name),
            contents: Contents::Invalid(error),
        }
    }

    fn is_invalid(&self) -> bool {
        matches!(self.contents, Contents::Invalid(_))
    }

    fn info(&self) -> Result<LayoutInfo, Error> {
        match &self.contents {
            Contents::Valid(info) => Ok(info.clone()),
            Contents::Invalid(_) => Err(message(
                "Fix this layout's errors before opening or applying it",
            )),
        }
    }

    fn file(&self) -> Result<String, Error> {
        self.file
            .clone()
            .ok_or_else(|| message("This layout has no file"))
    }

    fn single_tab(&self) -> bool {
        match &self.contents {
            Contents::Valid(LayoutInfo::BuiltIn(_)) => true,
            Contents::Valid(LayoutInfo::File(_, metadata)) => metadata.tabs.len() == 1,
            _ => false,
        }
    }

    fn display_name(&self) -> String {
        let name = sanitize(&self.name).replace(['\n', '\t'], " ");
        if name.trim().is_empty() {
            format!("Unnamed layout {}", json(self.name.as_str().into()))
        } else {
            name
        }
    }

    fn summary(&self) -> String {
        match &self.contents {
            Contents::Invalid(_) => "Invalid layout — view diagnostics or edit".into(),
            Contents::Valid(LayoutInfo::BuiltIn(_)) => "Built-in".into(),
            Contents::Valid(LayoutInfo::File(_, metadata)) => {
                format!("Custom · {} tabs", metadata.tabs.len())
            },
            Contents::Valid(LayoutInfo::Stringified(_)) => "Custom · 0 tabs".into(),
        }
    }
}

impl Plugin for LayoutPalette {
    const CAPABILITIES: Capabilities = Capabilities {
        palette: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        let mut layouts = self.choice("layouts", "Layouts…", |this, _, _| {
            Ok(Outcome::View(this.list(0, "")))
        });
        layouts.aliases = [
            "layout manager",
            "open layout",
            "apply layout",
            "edit layout",
            "rename layout",
            "delete layout",
        ]
        .map(String::from)
        .into();
        let root = Root::Static(vec![
            layouts,
            self.choice("save-layout", "Save session as layout…", Self::save_session),
            self.choice("import-layout", "Import layout…", |this, _, request| {
                this.import(&request.values.unwrap_or_default())
            }),
        ]);
        let subscription = PluginCommand::Subscribe([EventType::AvailableLayoutInfo].into());
        if let Err(error) = host.command(subscription) {
            host.log(&error.to_string());
        }
        if let Err(error) = palette::register(host, "layouts", "Layouts", root) {
            host.log(&error.to_string());
        }
    }

    fn update(&mut self, event: Event, _: &mut Host<'_>) -> bool {
        if let Event::AvailableLayoutInfo(valid, invalid) = event {
            let invalid = invalid
                .into_iter()
                .map(|layout| Layout::invalid(layout.layout_name, layout.error));
            self.store(valid.into_iter().map(Layout::valid).chain(invalid));
        }
        false
    }
}

impl LayoutPalette {
    /// The formatters live above this crate because they need the layout parser.
    pub fn new(format_error: FormatError, format_source: FormatSource) -> Self {
        Self(Rc::new(State {
            layouts: RefCell::default(),
            format_error,
            format_source,
        }))
    }

    fn choice(
        &self,
        id: &str,
        label: &str,
        run: impl Fn(&Self, &mut Host<'_>, Request) -> Response + 'static,
    ) -> Choice {
        let this = self.clone();
        Choice::new(id, &escape_literal(label), move |host, request| {
            run(&this, host, request)
        })
    }

    /// Callbacks keep only the layout ID, so each run sees the latest entry.
    fn layout_choice(
        &self,
        id: &str,
        label: &str,
        layout: &str,
        run: fn(&Self, &mut Host<'_>, &str) -> Response,
    ) -> Choice {
        let layout = layout.to_owned();
        self.choice(id, label, move |this, host, _| run(this, host, &layout))
    }

    fn form(
        &self,
        title: &str,
        fields: Vec<palette::Field>,
        submit_label: &str,
        submit: impl Fn(&Self, &mut Host<'_>, Request) -> Response + 'static,
    ) -> Form {
        let this = self.clone();
        let mut form = Form::new(title, fields, move |host, request| {
            submit(&this, host, request)
        });
        form.submit_label = submit_label.into();
        form
    }

    fn store(&self, layouts: impl Iterator<Item = Layout>) {
        let layouts = Rc::new(layouts.collect());
        self.0.layouts.replace(Some(layouts));
    }

    /// Put `added` in place of any entries with the same ID or the `removed` ID.
    fn replace(&self, layouts: &[Layout], removed: &str, added: Option<Layout>) {
        let added_id = added.as_ref().map(|layout| layout.id.clone());
        let kept = layouts
            .iter()
            .filter(|layout| layout.id != removed && Some(&layout.id) != added_id.as_ref())
            .cloned();
        self.store(added.into_iter().chain(kept));
    }

    fn inventory(&self, host: &mut Host<'_>) -> Result<Rc<Vec<Layout>>, Error> {
        let known = self.0.layouts.borrow().clone();
        if let Some(layouts) = known {
            return Ok(layouts);
        }
        let sessions = ask(host, PluginCommand::GetSessionList, |reply| match reply {
            TypedReply::SessionList(sessions) => Some(sessions),
            _ => None,
        })?;
        let session = sessions
            .live_sessions
            .into_iter()
            .find(|session| session.is_current_session)
            .ok_or_else(|| message("Current session is no longer available"))?;
        let layouts = session.available_layouts.into_iter().map(Layout::valid);
        Ok(Rc::new(layouts.collect()))
    }

    fn current(&self, host: &mut Host<'_>, id: &str) -> Result<Layout, Error> {
        find(&self.inventory(host)?, id)
    }

    fn list(&self, page: usize, previous_query: &str) -> Page {
        let this = self.clone();
        let query = previous_query.to_owned();
        Page::Actions(ActionList {
            title: "Layouts".into(),
            initial_query: previous_query.into(),
            source: Some(Source::new(move |host, request| {
                this.discover(host, page, &query, &request.query)
            })),
            ..Default::default()
        })
    }

    fn discover(
        &self,
        host: &mut Host<'_>,
        page: usize,
        previous_query: &str,
        query: &str,
    ) -> Response {
        let inventory = self.inventory(host)?;
        let wanted = query.to_lowercase();
        // `a.kdl` and `a.KDL` share a name. The host rejects lists with repeated IDs.
        let mut seen = HashSet::new();
        let mut found: Vec<_> = inventory
            .iter()
            .filter(|layout| seen.insert(&layout.id))
            .filter(|layout| subsequence(&wanted, &layout.display_name().to_lowercase()))
            .collect();
        found.sort_by(|a, b| a.name.cmp(&b.name));
        // A new query starts at its first page. A shrunken list keeps its last page.
        let page = if query == previous_query {
            page.min(found.len().div_ceil(PAGE).saturating_sub(1))
        } else {
            0
        };
        let mut actions: Vec<_> = found
            .iter()
            .skip(page * PAGE)
            .take(PAGE)
            .map(|layout| {
                let mut action = self.layout_choice(
                    &layout.id,
                    &layout.display_name(),
                    &layout.id,
                    Self::manage,
                );
                action.description = layout.summary();
                action
            })
            .collect();
        let turn = |id, label, page| {
            let query = query.to_owned();
            self.choice(id, label, move |this, _, _| {
                Ok(Outcome::View(this.list(page, &query)))
            })
        };
        if page > 0 {
            actions.push(turn("page:previous", "Previous layouts…", page - 1));
        }
        if (page + 1) * PAGE < found.len() {
            actions.push(turn("page:next", "More layouts…", page + 1));
        }
        Ok(Outcome::Actions(actions))
    }

    fn details(&self, layout: &Layout) -> String {
        match &layout.contents {
            Contents::Invalid(error) => {
                let text = (self.0.format_error)(error.clone()).unwrap_or_else(|_| match error {
                    LayoutParsingError::KdlError { kdl_error, .. } => {
                        kdl_error.error_message.clone()
                    },
                    LayoutParsingError::SyntaxError => "The layout could not be parsed".into(),
                });
                detail_text(&text)
            },
            Contents::Valid(LayoutInfo::BuiltIn(_)) => {
                "Built-in layout. Save your session as a custom layout to edit or share it.".into()
            },
            Contents::Valid(LayoutInfo::File(_, metadata)) => metadata_text(metadata),
            Contents::Valid(LayoutInfo::Stringified(_)) => String::new(),
        }
    }

    fn manage(&self, host: &mut Host<'_>, id: &str) -> Response {
        let layout = self.current(host, id)?;
        let mut actions = vec![];
        if !layout.is_invalid() {
            actions.push(self.layout_choice("open", "Open layout in new tabs", id, Self::open));
            actions.push(self.layout_choice("apply", "Apply layout…", id, Self::apply));
        }
        let details = if layout.is_invalid() {
            "Layout diagnostics…"
        } else {
            "Layout details…"
        };
        actions.push(
            self.layout_choice("details", details, id, |this, host, id| {
                let layout = this.current(host, id)?;
                Ok(Outcome::View(Page::Text {
                    title: "Layout details".into(),
                    text: this.details(&layout),
                }))
            }),
        );
        if layout.file.is_some() {
            actions.push(self.layout_choice("edit", "Edit layout in editor", id, Self::edit));
            actions.push(self.layout_choice("rename", "Rename layout…", id, Self::rename));
            actions.push(self.layout_choice("delete", "Delete layout…", id, Self::delete));
        }
        Ok(Outcome::View(Page::Actions(ActionList {
            title: escape_literal(&layout.display_name()),
            description: self.details(&layout),
            actions,
            ..Default::default()
        })))
    }

    fn open(&self, host: &mut Host<'_>, id: &str) -> Response {
        let layout = self.current(host, id)?;
        let command = PluginCommand::NewTabsWithLayoutInfo(layout.info()?);
        let tabs = ask(host, command, |reply| match reply {
            TypedReply::TabIds(tabs) => Some(tabs),
            _ => None,
        })?;
        if layout.single_tab()
            && let Some(tab) = tabs.first()
        {
            acknowledge(host, PluginCommand::RenameTabWithId(*tab, layout.name))?;
        }
        complete("Layout opened")
    }

    fn apply(&self, host: &mut Host<'_>, id: &str) -> Response {
        let layout = self.current(host, id)?;
        layout.info()?;
        let fields = vec![
            options(
                "retain",
                "Retain existing panes",
                &["None", "Terminals", "Plugins", "Both"],
                "None",
            )?,
            options(
                "target",
                "Target",
                &["Current tab", "All tabs"],
                if layout.single_tab() {
                    "Current tab"
                } else {
                    "All tabs"
                },
            )?,
        ];
        let id = id.to_owned();
        let mut form = self.form(
            &format!("Apply layout: {}", escape_literal(&layout.display_name())),
            fields,
            "Apply layout",
            move |this, host, request| {
                let values = request.values.unwrap_or_default();
                let retain = value(&values, "retain", "None");
                let command = PluginCommand::OverrideLayout(
                    this.current(host, &id)?.info()?,
                    matches!(retain, "Terminals" | "Both"),
                    matches!(retain, "Plugins" | "Both"),
                    value(&values, "target", "All tabs") == "Current tab",
                    BTreeMap::new(),
                );
                acknowledge(host, command)?;
                complete("Layout application requested")
            },
        );
        form.description = "Replaces the selected tabs' layout. Panes you do not retain will close, stopping their processes.".into();
        form.confirmation = true;
        Ok(Outcome::View(Page::Form(form)))
    }

    fn edit(&self, host: &mut Host<'_>, id: &str) -> Response {
        let command = PluginCommand::EditLayout {
            layout_name: self.current(host, id)?.file()?,
            context: BTreeMap::new(),
        };
        succeed(host, command)?;
        complete("Layout editor opened")
    }

    fn rename(&self, host: &mut Host<'_>, id: &str) -> Response {
        let file = self.current(host, id)?.file()?;
        let id = id.to_owned();
        let form = self.form(
            "Rename layout",
            vec![text_field("name", "Name", &file)?],
            "Rename",
            move |this, host, request| {
                let layouts = this.inventory(host)?;
                let old = find(&layouts, &id)?;
                let values = request.values.unwrap_or_default();
                let name = value(&values, "name", "").to_owned();
                if name.trim().is_empty() {
                    return Err(message("Layout name cannot be empty"));
                }
                let command = PluginCommand::RenameLayout {
                    old_layout_name: old.file()?,
                    new_layout_name: name.clone(),
                };
                succeed(host, command)?;
                let renamed = match old.contents {
                    Contents::Invalid(error) => Layout::invalid(name, error),
                    Contents::Valid(LayoutInfo::File(_, metadata)) => {
                        Layout::valid(LayoutInfo::File(name, metadata))
                    },
                    Contents::Valid(info) => Layout::valid(info),
                };
                this.replace(&layouts, &id, Some(renamed));
                complete("Layout renamed")
            },
        );
        Ok(Outcome::View(Page::Form(form)))
    }

    fn delete(&self, host: &mut Host<'_>, id: &str) -> Response {
        let layout = self.current(host, id)?;
        let id = id.to_owned();
        let mut form = self.form(
            &format!("Delete layout: {}", escape_literal(&layout.display_name())),
            vec![],
            "Delete layout",
            move |this, host, _| {
                let layouts = this.inventory(host)?;
                let command = PluginCommand::DeleteLayout {
                    layout_name: find(&layouts, &id)?.file()?,
                };
                succeed(host, command)?;
                this.replace(&layouts, &id, None);
                complete("Layout deleted")
            },
        );
        form.description =
            "Permanently removes this saved layout file. Running tabs and panes keep running."
                .into();
        form.confirmation = true;
        Ok(Outcome::View(Page::Form(form)))
    }

    fn save(
        &self,
        host: &mut Host<'_>,
        values: &Values,
        source: String,
        metadata: LayoutMetadata,
    ) -> Response {
        let mut name = value(values, "name", "").to_owned();
        if name.is_empty() {
            name = ask(
                host,
                PluginCommand::GenerateRandomName,
                |reply| match reply {
                    TypedReply::String(name) => Some(name),
                    _ => None,
                },
            )?;
        }
        if name.trim().is_empty() {
            return Err(message("Layout name cannot be only whitespace"));
        }
        let command = PluginCommand::SaveLayout {
            layout_name: name.clone(),
            layout_kdl: source,
            overwrite: false,
        };
        succeed(host, command)?;
        // The file exists by now, so a failed inventory read must not report a failed save.
        match self.inventory(host) {
            Ok(layouts) => {
                let layout = Layout::valid(LayoutInfo::File(name, metadata));
                let id = layout.id.clone();
                self.replace(&layouts, &id, Some(layout));
            },
            Err(error) => host.log(&error.to_string()),
        }
        complete("Layout saved")
    }

    fn save_session(&self, host: &mut Host<'_>, request: Request) -> Response {
        let (_, metadata) = dump(host, &request)?;
        let values = request.values.unwrap_or_default();
        let mut form = self.form(
            "Save session as layout",
            vec![
                text_field("name", "Name (optional)", value(&values, "name", ""))?,
                options(
                    "target",
                    "Save",
                    &["All tabs", "Current tab"],
                    value(&values, "target", "All tabs"),
                )?,
            ],
            "Save layout",
            |this, host, request| {
                let (source, metadata) = dump(host, &request)?;
                this.save(host, &request.values.unwrap_or_default(), source, metadata)
            },
        );
        form.description = format!(
            "Save captures the selected tabs' current state.  \nPreview:  \n{}",
            metadata_text(&metadata)
        );
        form.actions = vec![self.choice("refresh", "Refresh layout preview", Self::save_session)];
        Ok(Outcome::View(Page::Form(form)))
    }

    fn import(&self, values: &Values) -> Response {
        let source = multiline(
            "layout",
            "Layout KDL",
            Input {
                initial_value: value(values, "layout", "").into(),
                help: Some("Paste a layout. Shift+Enter inserts a newline.".into()),
                ..Default::default()
            },
        )
        .map_err(Error::Message)?;
        let form = self.form(
            "Import layout",
            vec![
                text_field("name", "Name (optional)", value(values, "name", ""))?,
                source,
            ],
            "Preview layout",
            |this, host, request| this.preview_import(host, &request.values.unwrap_or_default()),
        );
        Ok(Outcome::View(Page::Form(form)))
    }

    fn preview_import(&self, host: &mut Host<'_>, values: &Values) -> Response {
        let source = value(values, "layout", "").to_owned();
        if source.trim().is_empty() {
            return Err(message("Please paste a layout first"));
        }
        let parsed = host.call(
            PluginCommand::ParseLayout(source.clone()),
            |reply| match reply {
                TypedReply::LayoutMetadata(metadata) => Some(metadata),
                _ => None,
            },
        );
        let metadata = match parsed {
            Ok(metadata) => metadata,
            Err(Error::Host(reason)) => {
                let diagnostic = (self.0.format_source)(&source).unwrap_or_default();
                return Ok(Outcome::View(Page::Text {
                    title: "Invalid layout".into(),
                    text: detail_text(&format!("{}\n{diagnostic}", reason.trim())),
                }));
            },
            Err(error) => return Err(error),
        };
        let description = metadata_text(&metadata);
        let draft = source.clone();
        let mut form = self.form(
            "Save imported layout",
            vec![text_field(
                "name",
                "Name (optional)",
                value(values, "name", ""),
            )?],
            "Save layout",
            move |this, host, request| {
                let values = request.values.unwrap_or_default();
                this.save(host, &values, source.clone(), metadata.clone())
            },
        );
        form.description = description;
        form.actions = vec![
            self.choice("edit", "Edit layout KDL…", move |this, _, request| {
                let mut values = request.values.unwrap_or_default();
                values.insert("layout".into(), draft.clone());
                this.import(&values)
            }),
        ];
        Ok(Outcome::View(Page::Form(form)))
    }
}

fn message(text: &str) -> Error {
    Error::Message(text.into())
}

fn complete(notification: &str) -> Response {
    Ok(Outcome::Complete {
        notification: notification.into(),
        view: None,
    })
}

/// Run one command, showing the host's own words if it refuses.
fn ask<T>(
    host: &mut Host<'_>,
    command: PluginCommand,
    extract: impl FnOnce(TypedReply) -> Option<T>,
) -> Result<T, Error> {
    host.call(command, extract).map_err(|error| match error {
        Error::Host(reason) => Error::Message(reason),
        error => error,
    })
}

fn acknowledge(host: &mut Host<'_>, command: PluginCommand) -> Result<(), Error> {
    ask(host, command, |reply| match reply {
        TypedReply::Unit(()) => Some(()),
        _ => None,
    })
}

fn succeed(host: &mut Host<'_>, command: PluginCommand) -> Result<(), Error> {
    let done = ask(host, command, |reply| match reply {
        TypedReply::Boolean(done) => Some(done),
        _ => None,
    })?;
    if done {
        Ok(())
    } else {
        Err(message("Host did not complete the operation"))
    }
}

fn dump(host: &mut Host<'_>, request: &Request) -> Result<(String, LayoutMetadata), Error> {
    let target = request.values.as_ref().and_then(|v| v.get("target"));
    let tab_index = if target.is_some_and(|target| target == "Current tab") {
        let tab = usize::try_from(request.context.tab_id)
            .map_err(|_| message("Current tab is no longer available"))?;
        Some(TabId::new(tab))
    } else {
        None
    };
    let command = PluginCommand::DumpSessionLayout { tab_index };
    let DumpSessionLayout { layout, metadata } = ask(host, command, |reply| match reply {
        TypedReply::DumpSessionLayout(dump) => Some(dump),
        _ => None,
    })?;
    let metadata = metadata.ok_or_else(|| message("Failed to retrieve session layout metadata"))?;
    Ok((layout, metadata))
}

fn find(layouts: &[Layout], id: &str) -> Result<Layout, Error> {
    layouts
        .iter()
        .find(|layout| layout.id == id)
        .cloned()
        .ok_or_else(|| message("Layout no longer exists"))
}

fn value<'a>(values: &'a Values, id: &str, fallback: &'a str) -> &'a str {
    values.get(id).map_or(fallback, String::as_str)
}

fn text_field(id: &str, label: &str, initial_value: &str) -> Result<palette::Field, Error> {
    let settings = Input {
        initial_value: initial_value.into(),
        ..Default::default()
    };
    text(id, label, settings).map_err(Error::Message)
}

fn options(
    id: &str,
    label: &str,
    options: &[&str],
    selected: &str,
) -> Result<palette::Field, Error> {
    let options = options.iter().copied().map(String::from).collect();
    choice(id, label, options, Some(selected.into())).map_err(Error::Message)
}

fn layout_id(builtin: bool, name: &str) -> String {
    json(serde_json::json!([builtin, name]))
}

/// JSON leaves DEL and C1 controls raw. The host rejects an action list that contains any.
fn json(value: serde_json::Value) -> String {
    let mut escaped = String::new();
    for c in value.to_string().chars() {
        if c.is_control() {
            escaped.push_str(&format!("\\u{:04x}", u32::from(c)));
        } else {
            escaped.push(c);
        }
    }
    escaped
}

/// Bound and escape text for display. Layout contents never pass through here.
fn detail_text(value: &str) -> String {
    let mut text = sanitize(value);
    if let Some((end, _)) = text.char_indices().nth(DETAIL_CHARS) {
        text.truncate(end);
        text.push_str("\n\n[Details truncated; saved and imported layout contents are unchanged.]");
    }
    escape_literal(&text)
}

fn metadata_text(metadata: &LayoutMetadata) -> String {
    let mut lines = vec![];
    for (label, time) in [
        ("Created", &metadata.creation_time),
        ("Updated", &metadata.update_time),
    ] {
        if !time.is_empty() {
            lines.push(format!("{label}: {time}"));
        }
    }
    for tab in &metadata.tabs {
        lines.push(format!("Tab: {}", tab.name.as_deref().unwrap_or("Unnamed")));
        for pane in &tab.panes {
            let name = pane.name.as_deref().unwrap_or("Terminal");
            let kind = if pane.is_builtin_plugin {
                " (built-in plugin)"
            } else {
                ""
            };
            lines.push(format!("  {name}{kind}"));
        }
    }
    detail_text(&lines.join("  \n"))
}

#[cfg(test)]
#[path = "unit/layout_palette.rs"]
mod tests;
