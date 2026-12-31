//! The file browser. It opens files and terminals, and answers folder and file picks.

use crate::common_ui::theme_changed;
use std::{
    collections::BTreeMap,
    ops::Range,
    path::{Path, PathBuf},
};
use yinz_plugin_sdk::{
    types::{
        data::{
            BareKey, EventType, FileMetadata, FileToOpen, KeyModifier, KeyWithModifier,
            MessageToPlugin, Mouse, PipeSource,
        },
        pick::{PickCommand, PickKind, PickOptions},
        style::Styling,
    },
    ui::{
        fuzzy_filter, list_window, serialize_text_with_coordinates,
        text::{sanitize, truncate_with_ellipsis, width},
        Text,
    },
    Capabilities, Error, Event, Host, PipeMessage, Plugin, PluginCommand, TypedReply,
};

const PATH_LABEL: usize = "PATH: ".len();
const ENTER: &str = "<ENTER>";

#[derive(Default)]
pub struct Strider {
    /// Where / returns. A structured pick can start in a different folder from its caller.
    initial_cwd: String,
    /// The folder on screen, or the file that was just chosen from it.
    current: String,
    file_chosen: bool,
    hide_hidden: bool,
    /// A structured pick toggles hidden files only when its refreshed listing arrives.
    toggle_hidden: bool,
    close_on_selection: bool,
    entries: Vec<Entry>,
    selected: Option<usize>,
    search: String,
    matches: Vec<Match>,
    selected_match: usize,
    rows: usize,
    /// The list rows on screen, until the list changes.
    drawn: Option<Drawn>,
    /// The pipe message that asked this browser for a path.
    request: Option<PipeMessage>,
    /// Whether the host opened this browser for a pick.
    structured: bool,
    pick: Option<PickOptions>,
    /// A pick takes no input but Esc until its folder is listed.
    loading: bool,
    /// Whether a pick has listed a folder.
    ready: bool,
    /// Why the last open or pick failed.
    error: String,
    /// A pick that could not start. It can only be answered with `error`.
    failed: bool,
    /// The host accepted the answer. More input may already be queued.
    answered: bool,
    /// Whether the host has yet to confirm the current folder.
    changing: bool,
    /// Scans of the current folder that have not answered. Listings do not name their folder, so
    /// one more than this means that one of them came from an earlier folder.
    expected: usize,
    /// Earlier scans whose replies might be mistaken for the current folder's.
    earlier: usize,
    /// Whether the selection and search results may come from an earlier folder's listing.
    stale: bool,
    theme: Option<Styling>,
}

#[derive(Clone)]
struct Entry {
    path: String,
    /// The name as one display line. Searches match it so that highlights line up.
    label: String,
    is_dir: bool,
    size: u64,
}

struct Match {
    entry: Entry,
    highlights: Vec<usize>,
}

struct Drawn {
    top: usize,
    first: usize,
    end: usize,
}

impl Plugin for Strider {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        pipe: true,
        ..Capabilities::NONE
    };

    fn pane(_: &BTreeMap<String, String>) -> bool {
        true
    }

    fn load(&mut self, configuration: BTreeMap<String, String>, host: &mut Host<'_>) {
        let enabled = |key| configuration.get(key).is_some_and(|value| value == "true");
        self.hide_hidden = !enabled("show_hidden_files");
        self.close_on_selection = enabled("close_on_selection");
        self.structured = enabled("structured_picker");
        if let Err(error) = self.start(configuration.get("caller_cwd"), host) {
            let reason = refusal(error, host);
            self.fail(reason, host);
        }
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        if let Event::ModeUpdate(mode) = &event {
            return theme_changed(&mut self.theme, mode);
        }
        if self.answered {
            if !self.structured
                && !self.error.is_empty()
                && matches!(&event, Event::Key(key) if is_escape(key))
            {
                self.close_after_answer(host);
                return true;
            }
            return false;
        }
        if self.failed {
            let cancelled = self.structured && matches!(&event, Event::Key(key) if is_escape(key));
            if cancelled {
                self.complete(Err(self.error.clone()), host);
            }
            return cancelled;
        }
        match event {
            Event::FileSystemUpdate(paths) => self.listed(paths, host),
            Event::HostFolderChanged(path) => self.folder_changed(&path, host),
            Event::FailedToChangeHostFolder(reason) if self.structured => {
                let reason = reason.unwrap_or_else(|| "Cannot read directory".into());
                self.folder_refused(reason, host);
                true
            },
            Event::Key(key) => self.key_pressed(&key, host),
            Event::Mouse(mouse) if !self.loading => self.mouse_event(mouse, host),
            _ => false,
        }
    }

    fn pipe(&mut self, message: PipeMessage, host: &mut Host<'_>) -> bool {
        if self.answered || self.failed || !message.is_private || message.name != "filepicker" {
            return false;
        }
        if message
            .args
            .get("open_directly")
            .is_some_and(|value| value == "true")
        {
            self.request = None;
            self.close_on_selection = true;
            return true;
        }
        if let PipeSource::Cli(pipe) = &message.source {
            send(host, PluginCommand::BlockCliPipeInput(pipe.clone()));
        }
        self.request = Some(message);
        true
    }

    fn render(&mut self, rows: usize, columns: usize, _: &mut Host<'_>) -> String {
        self.rows = rows;
        self.drawn = None;
        if rows == 0 || columns == 0 {
            return String::new();
        }
        let mut frame = Frame {
            rows,
            columns,
            output: String::new(),
        };
        self.render_search(&mut frame);
        self.render_path(&mut frame);
        if self.list_top() == 4 && rows > 4 {
            let hint = Text::new("(<↓↑> - Navigate, <TAB> - Select)")
                .color_range(3, 1..5)
                .color_range(3, 18..23);
            frame.line(3, &hint);
        }
        self.render_list(&mut frame);
        self.render_help(&mut frame);
        frame.output
    }
}

/// Loading and folders.
impl Strider {
    fn start(&mut self, caller_cwd: Option<&String>, host: &mut Host<'_>) -> Result<(), Error> {
        let initial_cwd = host.get_plugin_ids()?.initial_cwd;
        self.initial_cwd = initial_cwd.to_string_lossy().into_owned();
        let events = [
            EventType::Key,
            EventType::Mouse,
            EventType::CustomMessage,
            EventType::Timer,
            EventType::FileSystemUpdate,
            EventType::HostFolderChanged,
            EventType::PermissionRequestResult,
            EventType::ModeUpdate,
        ];
        host.command(PluginCommand::Subscribe(events.into()))?;
        if self.structured {
            let request = host.call(
                PluginCommand::Pick(PickCommand::Request),
                |reply| match reply {
                    TypedReply::Pick(request) => Some(request),
                    _ => None,
                },
            )?;
            // Without a request this is an ordinary browser.
            self.structured = request.is_some();
            if let Some(request) = request {
                let cwd = request.cwd.to_string_lossy();
                let folder = match request.options.roots.iter().flatten().next() {
                    Some(root) => join(&cwd, root),
                    None => cwd.into_owned(),
                };
                self.hide_hidden = request.options.hidden != Some(true);
                self.pick = Some(request.options);
                self.loading = true;
                let events = [EventType::FailedToChangeHostFolder];
                host.command(PluginCommand::Subscribe(events.into()))?;
                host.command(PluginCommand::ChangeHostFolder(folder.into()))?;
                return Ok(());
            }
        }
        self.current = self.initial_cwd.clone();
        let elsewhere = caller_cwd.filter(|path| **path != self.initial_cwd);
        if !elsewhere.is_some_and(|path| self.change_folder(path.clone(), host)) {
            self.scan(host);
        }
        Ok(())
    }

    /// End a pick that cannot start, so that its caller is answered and can pick again.
    fn fail(&mut self, reason: String, host: &mut Host<'_>) {
        self.failed = true;
        self.error = reason;
        if self.structured {
            self.complete(Err(self.error.clone()), host);
        }
    }

    /// Ask for another folder. A refusal leaves the current one on screen.
    fn change_folder(&mut self, path: String, host: &mut Host<'_>) -> bool {
        let command = PluginCommand::ChangeHostFolder(PathBuf::from(&path));
        if let Err(error) = host.command(command) {
            let reason = refusal(error, host);
            if self.structured {
                self.folder_refused(reason, host);
            }
            return false;
        }
        if self.structured {
            self.loading = true;
            self.error.clear();
        } else {
            self.show_folder(path);
            self.changing = true;
            self.stale = false;
        }
        true
    }

    fn parent_folder(&mut self, host: &mut Host<'_>) {
        self.change_folder(parent(&self.current), host);
    }

    fn show_folder(&mut self, path: String) {
        self.current = path;
        self.error.clear();
        self.file_chosen = false;
        self.entries.clear();
        self.selected = None;
        self.clear_search();
    }

    fn folder_changed(&mut self, path: &Path, host: &mut Host<'_>) -> bool {
        if self.structured {
            self.show_folder(path.to_string_lossy().into_owned());
            if !self.ready {
                self.initial_cwd.clone_from(&self.current);
            }
        } else if Path::new(&self.current) != path {
            // The user has already moved on from this folder.
            return false;
        } else if !std::mem::take(&mut self.changing) {
            // This folder was requested twice with another one between. The scan after the first
            // confirmation may have read the other one.
            self.stale = true;
        }
        if !self.structured {
            self.earlier += self.expected;
        }
        self.expected = 0;
        self.scan(host);
        true
    }

    fn folder_refused(&mut self, reason: String, host: &mut Host<'_>) {
        self.toggle_hidden = false;
        if self.ready {
            self.loading = false;
            self.error = reason;
        } else {
            self.fail(reason, host);
        }
    }

    fn scan(&mut self, host: &mut Host<'_>) {
        match host.command(PluginCommand::ScanHostFolder("/host".into())) {
            Ok(_) => self.expected += 1,
            Err(error) => {
                let reason = refusal(error, host);
                if self.structured {
                    self.folder_refused(reason, host);
                }
            },
        }
    }

    fn listed(&mut self, paths: Vec<(PathBuf, Option<FileMetadata>)>, host: &mut Host<'_>) -> bool {
        if self.changing || self.file_chosen {
            return false;
        }
        let first = self.entries.is_empty();
        self.drawn = None;
        if std::mem::take(&mut self.toggle_hidden) {
            self.hide_hidden = !self.hide_hidden;
        }
        self.entries = paths
            .into_iter()
            .filter_map(|(path, metadata)| self.entry(&path, metadata.unwrap_or_default()))
            .collect();
        self.entries
            .sort_by(|a, b| (!a.is_dir, &a.path).cmp(&(!b.is_dir, &b.path)));
        if self.structured {
            // A pick lists a folder once, so nothing in an earlier listing may be chosen.
            self.loading = false;
            self.ready = true;
            self.stale = true;
        }
        if std::mem::take(&mut self.stale) {
            self.selected = None;
            self.refilter();
        } else if first {
            // The search may have been typed before there was anything to find.
            self.refilter();
        }
        if !self.structured {
            match self.expected.checked_sub(1) {
                Some(expected) => self.expected = expected,
                None => {
                    self.earlier = self.earlier.saturating_sub(1);
                    self.scan(host);
                    self.stale = true;
                },
            }
        }
        true
    }

    fn entry(&self, path: &Path, metadata: FileMetadata) -> Option<Entry> {
        let path = path.to_string_lossy();
        let path = match path.strip_prefix("/host") {
            Some("") => self.current.clone(),
            Some(rest) if rest.starts_with('/') => join(&self.current, &rest[1..]),
            _ => join(&self.current, &path),
        };
        let name = components(&path).next_back().unwrap_or_default();
        let shown = !metadata.is_symlink
            && !(self.hide_hidden && name.starts_with('.'))
            && (metadata.is_dir || self.can_choose(name));
        let label = one_line(name);
        shown.then_some(Entry {
            path,
            label,
            is_dir: metadata.is_dir,
            size: metadata.len,
        })
    }

    fn can_choose(&self, file: &str) -> bool {
        let Some(pick) = &self.pick else { return true };
        if pick.kind == PickKind::Directory {
            return false;
        }
        let file = file.to_lowercase();
        pick.extensions.as_ref().is_none_or(|extensions| {
            extensions.is_empty()
                || extensions
                    .iter()
                    .any(|extension| file.ends_with(&format!(".{}", extension.to_lowercase())))
        })
    }
}

/// Input.
impl Strider {
    fn key_pressed(&mut self, key: &KeyWithModifier, host: &mut Host<'_>) -> bool {
        if self.structured && is_escape(key) {
            self.complete(Ok(None), host);
            return true;
        }
        if self.loading {
            return false;
        }
        if key.has_only_modifiers(&[KeyModifier::Ctrl]) {
            return self.control_pressed(key.bare_key, host);
        }
        match key.bare_key {
            // A terminal without alternate key reporting may send Shift+/ for a question
            // mark. An unresolved chord must never activate a folder shortcut.
            BareKey::Char('/' | '.') if !key.has_no_modifiers() => return false,
            // Native keys can retain Shift alongside the character produced by the layout.
            BareKey::Char(character)
                if key.has_no_modifiers() || key.has_only_modifiers(&[KeyModifier::Shift]) =>
            {
                self.type_character(character, host)
            },
            _ if !key.has_no_modifiers() => return false,
            BareKey::Backspace => {
                if self.search.pop().is_some() {
                    self.refilter();
                } else {
                    self.parent_folder(host);
                }
            },
            BareKey::Esc => {
                if self.searching() {
                    self.clear_search();
                } else {
                    self.selected = None;
                }
            },
            BareKey::Up => self.move_selection(false),
            BareKey::Down => self.move_selection(true),
            BareKey::Right | BareKey::Tab | BareKey::Enter => self.open_selection(host),
            BareKey::Left => self.parent_folder(host),
            _ => return false,
        }
        true
    }

    fn control_pressed(&mut self, key: BareKey, host: &mut Host<'_>) -> bool {
        match key {
            BareKey::Enter if self.picks_folder() => {
                self.complete(Ok(Some(self.current.clone())), host);
                true
            },
            BareKey::Char('c') if self.searching() => {
                self.clear_search();
                true
            },
            BareKey::Char('c') => {
                self.parent_folder(host);
                false
            },
            BareKey::Char('e') => {
                let folder = if self.file_chosen {
                    parent(&self.current)
                } else {
                    self.current.clone()
                };
                if self.change_folder(folder, host) {
                    if self.structured {
                        self.toggle_hidden = true;
                    } else {
                        self.hide_hidden = !self.hide_hidden;
                    }
                }
                true
            },
            _ => false,
        }
    }

    fn type_character(&mut self, character: char, host: &mut Host<'_>) {
        let search = format!("{}{character}", self.search);
        match search.as_str() {
            ".." => self.parent_folder(host),
            "/" => {
                self.change_folder(self.initial_cwd.clone(), host);
            },
            _ => {
                self.search = search;
                self.refilter();
            },
        }
    }

    fn mouse_event(&mut self, mouse: Mouse, host: &mut Host<'_>) -> bool {
        let (line, click) = match mouse {
            Mouse::ScrollDown(_) => {
                self.move_selection(true);
                return true;
            },
            Mouse::ScrollUp(_) => {
                self.move_selection(false);
                return true;
            },
            Mouse::LeftClick(line, _) => (line, true),
            Mouse::Hover(line, _) => (line, false),
            _ => return false,
        };
        let Some(index) = self.entry_at(line) else {
            return false;
        };
        let again = self.selection() == Some(index);
        self.select(index);
        if click && again {
            self.open_selection(host);
        }
        true
    }

    /// The entry drawn on this line.
    fn entry_at(&self, line: isize) -> Option<usize> {
        let drawn = self.drawn.as_ref()?;
        let offset = usize::try_from(line).ok()?.checked_sub(drawn.top)?;
        Some(drawn.first + offset).filter(|index| *index < drawn.end)
    }

    fn searching(&self) -> bool {
        !self.search.is_empty()
    }

    fn clear_search(&mut self) {
        self.search.clear();
        self.refilter();
    }

    fn refilter(&mut self) {
        self.drawn = None;
        self.selected_match = 0;
        self.matches.clear();
        if self.searching() {
            let labels: Vec<_> = self.entries.iter().map(|e| e.label.clone()).collect();
            self.matches = fuzzy_filter(&labels, &self.search)
                .into_iter()
                .map(|found| Match {
                    entry: self.entries[found.index].clone(),
                    highlights: found.indices,
                })
                .collect();
        }
    }

    fn listed_count(&self) -> usize {
        if self.searching() {
            self.matches.len()
        } else {
            self.entries.len()
        }
    }

    fn listed_entry(&self, index: usize) -> Option<(&Entry, &[usize])> {
        if self.searching() {
            let found = self.matches.get(index)?;
            Some((&found.entry, &found.highlights))
        } else {
            Some((self.entries.get(index)?, &[]))
        }
    }

    fn selection(&self) -> Option<usize> {
        if self.searching() {
            Some(self.selected_match)
        } else {
            self.selected
        }
    }

    fn select(&mut self, index: usize) {
        if self.searching() {
            self.selected_match = index;
        } else {
            self.selected = Some(index);
        }
    }

    fn move_selection(&mut self, down: bool) {
        let last = self.listed_count().saturating_sub(1);
        match self.selection() {
            Some(index) if down => self.select((index + 1).min(last)),
            Some(index) => self.select(index.saturating_sub(1).min(last)),
            None if down => self.select(0),
            None => {},
        }
    }
}

/// Opening and answering.
impl Strider {
    fn open_selection(&mut self, host: &mut Host<'_>) {
        if self.stale {
            return;
        }
        let selected = self.selection().and_then(|index| self.listed_entry(index));
        let selected = selected.map(|(entry, _)| (entry.path.clone(), entry.is_dir));
        // A missing scan may never answer. Check the entry on activation instead of waiting.
        if self.earlier > 0
            && let Some((path, is_dir)) = &selected
        {
            let Some(name) = Path::new(path).file_name() else {
                return;
            };
            let command = PluginCommand::FsMetadata {
                path: Path::new("/host").join(name),
                follow_symlinks: false,
            };
            match host.command(command) {
                Ok(TypedReply::FsMetadata(Some(entry)))
                    if !entry.is_symlink && entry.is_dir == *is_dir => {},
                Err(error) => {
                    refusal(error, host);
                    return;
                },
                _ => return,
            }
        }
        // Keep the listing and selection until the host accepts the file. This also lets the
        // user choose a different entry if a picker answer is refused.
        let (path, file_chosen) = match selected {
            Some((path, true)) => {
                self.change_folder(path, host);
                return;
            },
            Some((path, false)) => (path, true),
            None => {
                self.clear_search();
                (self.current.clone(), self.file_chosen)
            },
        };
        if self.structured {
            if file_chosen {
                self.complete(Ok(Some(path)), host);
            }
            return;
        }
        if let Some(request) = self.request.clone() {
            self.answer(request, path, host);
            return;
        }
        let file = FileToOpen {
            path: real_path(&path),
            line_number: None,
            cwd: file_chosen.then(|| real_path(&parent(&path))),
        };
        let context = BTreeMap::new();
        let command = match (file_chosen, self.close_on_selection) {
            (false, false) => PluginCommand::OpenTerminal(file),
            (false, true) => PluginCommand::OpenTerminalInPlaceOfPlugin(file, true),
            (true, false) => PluginCommand::OpenFile(file, context),
            (true, true) => PluginCommand::OpenFileInPlaceOfPlugin(file, true, context),
        };
        if let Err(error) = host.command(command) {
            self.error = refusal(error, host);
        } else if file_chosen {
            self.show_folder(path);
            self.file_chosen = true;
        } else {
            self.error.clear();
        }
    }

    /// Send the current path to the plugin or command line that asked for it, then close.
    fn answer(&mut self, request: PipeMessage, path: String, host: &mut Host<'_>) {
        match request.source {
            PipeSource::Plugin(plugin) => {
                let message = MessageToPlugin {
                    destination_plugin_id: Some(plugin),
                    message_name: "filepicker_result".into(),
                    message_payload: Some(path),
                    message_args: request.args,
                    ..Default::default()
                };
                // The caller still needs its path, so a refusal leaves the browser open.
                if let Err(error) = host.command(PluginCommand::MessageToPlugin(message)) {
                    self.error = refusal(error, host);
                    return;
                }
            },
            PipeSource::Cli(pipe) => {
                let output = PluginCommand::CliPipeOutput(pipe.clone(), path);
                send(host, output);
                send(host, PluginCommand::UnblockCliPipeInput(pipe));
            },
            PipeSource::Keybind => return,
        }
        self.answered = true;
        self.close_after_answer(host);
    }

    fn close_after_answer(&mut self, host: &mut Host<'_>) {
        // A failed close does not undo delivery. Esc can retry just the close.
        self.error = match host.command(PluginCommand::CloseSelf) {
            Ok(_) => String::new(),
            Err(error) => format!("Esc to retry closing. {}", refusal(error, host)),
        };
    }

    fn complete(&mut self, result: Result<Option<String>, String>, host: &mut Host<'_>) {
        let command = PluginCommand::Pick(PickCommand::Complete { result });
        match host.command(command) {
            Ok(_) => {
                if !self.failed {
                    self.error.clear();
                }
                self.answered = true;
            },
            // Preserve the setup error so Esc retries the original response.
            Err(error) if self.failed => host.log(&error.to_string()),
            Err(error) => self.error = refusal(error, host),
        }
    }
}

/// Drawing.
impl Strider {
    fn picks_folder(&self) -> bool {
        self.pick
            .as_ref()
            .is_some_and(|pick| pick.kind == PickKind::Directory)
    }

    /// The first list row. A short pick drops the navigation hint to keep room for an entry.
    fn list_top(&self) -> usize {
        if self.structured && self.rows < 6 {
            2
        } else {
            4
        }
    }

    fn render_search(&self, frame: &mut Frame) {
        // Keep the end in view, where the next character goes.
        let mut shown = self.search.as_str();
        while width(shown) + "FIND: _".len() > frame.columns {
            let mut rest = shown.chars();
            if rest.next().is_none() {
                break;
            }
            shown = rest.as_str();
        }
        let end = 7 + shown.chars().count();
        frame.header(0, &format!("FIND: {shown}_"), [(2, 0..6), (3, 6..end)]);
    }

    fn render_path(&self, frame: &mut Frame) {
        let path = one_line(&self.current);
        if self.stale {
            let status = if self.expected == 0 {
                "Refresh failed"
            } else {
                "Refreshing"
            };
            frame.header(1, &format!("{status} {path}"), [(3, 0..status.len())]);
            return;
        }
        let tip = if self.picks_folder() {
            "Browse"
        } else if self.structured {
            "Browse/select file"
        } else if self.request.is_some() {
            "Select"
        } else if self.file_chosen {
            "Open in editor"
        } else {
            "Open terminal here"
        };
        let room_for_tip = frame.columns > PATH_LABEL + width(&path) + width(tip) + 13;
        let (path, action) = if room_for_tip {
            (path, format!(" ({ENTER} - {tip})"))
        } else {
            let path = shorten(&path, frame.columns.saturating_sub(20));
            (path, format!(" {ENTER}"))
        };
        let path_end = PATH_LABEL + path.chars().count();
        let enter = path_end + if room_for_tip { 2 } else { 1 };
        frame.header(
            1,
            &format!("PATH: {path}{action}"),
            [
                (0, PATH_LABEL..path_end),
                (2, 0..PATH_LABEL),
                (3, enter..enter + ENTER.len()),
            ],
        );
    }

    fn render_list(&mut self, frame: &mut Frame) {
        let top = self.list_top();
        let footer = if self.structured { 1 } else { 3 };
        let room = frame.rows.saturating_sub(top + footer);
        let (first, _, end) = list_window(self.listed_count(), room, self.selection());
        for (row, index) in (top..).zip(first..end) {
            let Some((entry, highlights)) = self.listed_entry(index) else {
                break;
            };
            let (name, size) = if entry.is_dir {
                (format!("{}/", entry.label), String::new())
            } else {
                (entry.label.clone(), readable_size(entry.size))
            };
            let used = width(&name) + width(&size);
            let line = if used < frame.columns {
                format!("{name}{}{size}", " ".repeat(frame.columns - used))
            } else {
                let padding = frame.columns.saturating_sub(width(&name));
                format!("{name}{}", " ".repeat(padding))
            };
            let mut text = Text::new(line);
            if entry.is_dir {
                text = text.color_all(0);
            }
            if !highlights.is_empty() {
                text = text.color_indices(3, highlights.to_vec());
            }
            if self.selection() == Some(index) {
                text = text.selected();
            }
            frame.line(row, &text);
        }
        self.drawn = Some(Drawn { top, first, end });
    }

    fn render_help(&self, frame: &mut Frame) {
        let keys = |help: &str, ranges: [Range<usize>; 3]| {
            ranges
                .into_iter()
                .fold(Text::new(help), |text, range| text.color_range(3, range))
        };
        let text = if !self.error.is_empty() {
            Text::new(one_line(&self.error))
        } else if self.picks_folder() {
            Text::new("Enter: browse | Ctrl+Enter: select folder | Esc: cancel | Ctrl+E: hidden")
        } else if self.structured {
            Text::new("Enter: browse/select file | Esc: cancel | Ctrl+E: hidden")
        } else if frame.columns > 78 {
            keys(
                "Help: go back with <Ctrl c>, go to root with /, <Ctrl e> - toggle hidden files",
                [19..27, 45..46, 48..56],
            )
        } else if frame.columns > 56 {
            keys(
                "Help: <Ctrl c> - back, / - root, <Ctrl e> - hidden files",
                [6..14, 23..24, 33..41],
            )
        } else if frame.columns > 25 {
            keys("<Ctrl c> - back, / - root", [0..8, 17..18, 0..0])
        } else {
            return;
        };
        // The search and path lines matter more than help in a tiny pane.
        if frame.rows > 2 {
            frame.line(frame.rows - 1, &text);
        }
    }
}

/// Serialized lines, clipped at the pane's edge.
struct Frame {
    rows: usize,
    columns: usize,
    output: String,
}

impl Frame {
    /// A line that keeps the pane's own background after its text.
    fn header<const N: usize>(
        &mut self,
        row: usize,
        content: &str,
        colors: [(usize, Range<usize>); N],
    ) {
        if row < self.rows {
            let content = truncate_with_ellipsis(content, self.columns, "");
            let count = content.chars().count();
            let text = colors
                .into_iter()
                .fold(Text::new(content), |text, (level, range)| {
                    text.color_range(level, range.start..range.end.min(count))
                });
            self.output
                .push_str(&serialize_text_with_coordinates(&text, 0, row, None, None));
        }
    }

    /// A line that fills the pane's width.
    fn line(&mut self, row: usize, text: &Text) {
        if row < self.rows {
            self.output.push_str(&serialize_text_with_coordinates(
                text,
                0,
                row,
                Some(self.columns),
                None,
            ));
        }
    }
}

/// Send a command and log a refusal.
fn send(host: &mut Host<'_>, command: PluginCommand) {
    if let Err(error) = host.command(command) {
        refusal(error, host);
    }
}

/// Log a refused command and return the host's own words.
fn refusal(error: Error, host: &mut Host<'_>) -> String {
    host.log(&error.to_string());
    error.into_user().to_string()
}

fn is_escape(key: &KeyWithModifier) -> bool {
    key.bare_key == BareKey::Esc && key.key_modifiers.is_empty()
}

fn components(path: &str) -> impl DoubleEndedIterator<Item = &str> {
    path.split('/').filter(|part| !part.is_empty())
}

/// The folder that holds `path`. The root is its own parent.
fn parent(path: &str) -> String {
    let mut parts: Vec<_> = components(path).collect();
    parts.pop();
    let root = if path.starts_with('/') { "/" } else { "" };
    format!("{root}{}", parts.join("/"))
}

/// A path to open a pane with. The host reads `/host` as the plugin's own folder, so a real folder
/// of that name has to be spelled in a way that does not start with it. The names that only an
/// external plugin has for its folders are spelled the same way.
fn real_path(path: &str) -> PathBuf {
    let own_folder = matches!(
        components(path).next(),
        Some("host" | "data" | "cache" | "tmp")
    );
    if own_folder && path.starts_with('/') {
        return format!("/..{path}").into();
    }
    path.into()
}

fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() || name.starts_with('/') {
        return name.to_owned();
    }
    let separator = if folder.ends_with('/') { "" } else { "/" };
    format!("{folder}{separator}{name}")
}

fn one_line(text: &str) -> String {
    sanitize(text).replace('\n', " ")
}

/// Cut folder names to their first character, outermost first, until the path fits.
fn shorten(path: &str, columns: usize) -> String {
    let mut excess = width(path).saturating_sub(columns);
    let parts: Vec<_> = components(path)
        .map(|part| {
            let first = part.chars().next().map_or(0, char::len_utf8);
            let kept = if excess > 0 { &part[..first] } else { part };
            excess = excess.saturating_sub(width(part) - width(kept).min(width(part)));
            kept
        })
        .collect();
    let root = if path.starts_with('/') { "/" } else { "" };
    format!("{root}{}", parts.join("/"))
}

/// At most two decimals, in powers of 1000.
fn readable_size(bytes: u64) -> String {
    let mut scale = 1;
    let mut unit = "B";
    for larger in ["kB", "MB", "GB", "TB", "PB", "EB"] {
        if u128::from(bytes) < scale * 1000 {
            break;
        }
        scale *= 1000;
        unit = larger;
    }
    let hundredths = (u128::from(bytes) * 100 + scale / 2) / scale;
    let number = format!("{}.{:02}", hundredths / 100, hundredths % 100);
    let number = number.trim_end_matches('0').trim_end_matches('.');
    format!("{number} {unit}")
}

#[cfg(test)]
#[path = "unit/strider.rs"]
mod tests;
