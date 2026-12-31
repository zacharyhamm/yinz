//! The Configuration pane: keybinding presets, the leader editor and the first-run setup.

use crate::{
    common_ui::{effective_default_mode, theme_changed},
    configuration_ownership::{Choice, OwnershipStore, PendingPreset, Record},
    configuration_presets::{generate, Preset},
    configuration_rebind::{
        BindingConflict, Conflict, FamilyOwnership, Intent, ModifierField, RebindDraft,
    },
    configuration_render::{
        self as layout, leader_name, Leader, Paging, MODIFIERS, PRESET_PRIMARY, PRESET_SECONDARY,
    },
    project_wizard::{pre_dispatch, Action, Draft, Mode, Phase, View, Wizard},
};
use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    types::{
        data::{BareKey, EventType, InputMode, KeyWithModifier, ModeInfo, RebindOutcome},
        internal_ids::PluginId,
    },
    ui::{
        dialog_event, finish_frame, Button, Dialog, Form, FormEvent, Rect, RenderBuffer, Select,
        Text, TextInput,
    },
    Capabilities, Event, Host, Plugin, PluginCommand as Command, TypedReply,
};

const APPLIED: &str = "Configuration applied to current session.";
const SAVED: &str = "Applied and saved to config.d/yinz-managed.kdl.";
const NOT_SAVED: &str = "Applied to this session, but not saved.";
const NOT_REMEMBERED: &str =
    "Which shortcuts belong to each leader was not remembered, so this editor may ask next time.";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Screen {
    #[default]
    Rebind,
    Presets,
    Project,
}

/// Shown until the next key, which only dismisses it.
struct Notice {
    text: String,
    /// The server reports only a failure to save a preset. Such a failure disproves this text.
    preset_saved: bool,
}

impl Notice {
    fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            preset_saved: false,
        }
    }
}

/// The question which live shortcuts belong to a leader.
struct Confirmation {
    field: ModifierField,
    choices: Vec<Choice>,
    selected: usize,
    /// How far the selected choice is scrolled when it does not fit.
    offset: usize,
    paging: Paging,
    /// The choices changed while the user was looking at them.
    changed: bool,
    /// The user has seen the selected choice as it is now.
    drawn: bool,
}

/// A save failure that the rebinding's own reply already reported.
type ReportedFailure = (Option<String>, String);

#[derive(Default)]
pub struct Configuration {
    setup: bool,
    screen: Screen,
    info: Option<ModeInfo>,
    /// A failed write, shown before anything else.
    failure: Option<String>,
    notice: Option<Notice>,
    reported: Option<ReportedFailure>,
    leaders: RebindDraft,
    store: Option<OwnershipStore>,
    focus: Option<ModifierField>,
    modifier: usize,
    confirmation: Option<Confirmation>,
    preset: Option<Preset>,
    /// The last preset that was sent and is not live yet.
    pending: Option<PendingPreset>,
    project: Option<ProjectForm>,
    closed: bool,
}

impl Configuration {
    fn mode_changed(&mut self, info: ModeInfo, host: &mut Host<'_>) {
        let base_changed = self.info.as_ref().is_some_and(|previous| {
            effective_default_mode(previous) != effective_default_mode(&info)
        });
        self.info = Some(info);
        if base_changed {
            self.focus = None;
            self.modifier = 0;
            self.confirmation = None;
            if !self.setup {
                self.preset = None;
            }
        }
        if !self.check_preset(host) {
            self.refresh_leaders(host);
        }
        if self.leaders.unconfirmed(ModifierField::Primary) {
            self.leaders.cancel_capture();
        }
        self.refresh_confirmation();
    }

    /// The client's state with every change the server has confirmed. Updates can trail those.
    fn live(&self) -> Option<ModeInfo> {
        let mut info = self.info.clone()?;
        if let Some(expected) = self.leaders.expected() {
            info.keybinds = expected.keybinds;
        }
        Some(info)
    }

    fn refresh_leaders(&mut self, host: &mut Host<'_>) {
        // First-run setup never shows the leaders.
        let Some(info) = self.info.as_ref().filter(|_| !self.setup) else {
            return;
        };
        self.leaders.refresh(info, None);
        if !self.leaders.needs_recognition() {
            return;
        }
        let records = match &mut self.store {
            Some(store) => store.records(info, host).unwrap_or_else(|error| {
                host.log(&format!("{error:#}"));
                vec![]
            }),
            None => vec![],
        };
        self.leaders.recognize(&records.iter().collect::<Vec<_>>());
    }

    /// Returns whether it took over the pending preset from the current bindings.
    fn check_preset(&mut self, host: &mut Host<'_>) -> bool {
        let Some(info) = self.live().filter(|_| self.pending.is_some()) else {
            return false;
        };
        // After a preset was sent, the last update is as good as the editor's own state.
        let current = self.info.clone().unwrap_or_default();
        let Some((info, record)) = self.pending.as_ref().and_then(|pending| {
            [current, info]
                .into_iter()
                .find_map(|info| pending.confirm(&info).map(|record| (info, record)))
        }) else {
            return false;
        };
        self.pending = None;
        if !self.setup {
            self.leaders.restore(&info, record.clone());
        }
        if let Err(error) = self.remember(&record, false, &info, host) {
            host.log(&error);
            if !self.setup {
                self.notice = Some(match self.notice.take() {
                    Some(notice) => Notice {
                        text: format!("{} {NOT_REMEMBERED}", notice.text),
                        ..notice
                    },
                    None => Notice::new(NOT_REMEMBERED),
                });
            }
        }
        true
    }

    fn remember(
        &mut self,
        record: &Record,
        saved: bool,
        info: &ModeInfo,
        host: &mut Host<'_>,
    ) -> Result<(), String> {
        match &mut self.store {
            Some(store) => store
                .remember(record, saved, info, host)
                .map_err(|error| format!("{error:#}")),
            None => Ok(()),
        }
    }

    fn switch_screen(&mut self) {
        self.notice = None;
        self.reset_leaders();
        self.preset = None;
        self.screen = match self.screen {
            Screen::Rebind => Screen::Presets,
            _ => Screen::Rebind,
        };
    }

    fn reset_leaders(&mut self) {
        self.leaders.reset();
        self.focus = None;
        self.modifier = 0;
    }

    fn key(&mut self, key: KeyWithModifier, host: &mut Host<'_>) -> bool {
        if self.failure.take().is_some() {
            return true;
        }
        if self.confirmation.is_some() {
            if self.notice.take().is_none() {
                self.confirmation_key(&key);
            }
            return true;
        }
        if !self.setup && key == KeyWithModifier::new(BareKey::Tab) {
            self.switch_screen();
            return true;
        }
        if self.notice.take().is_some() {
            return true;
        }
        match self.screen {
            Screen::Rebind => {
                self.rebind_key(key, host);
                true
            },
            _ => self.preset_key(&key, host),
        }
    }

    fn rebind_key(&mut self, key: KeyWithModifier, host: &mut Host<'_>) {
        match self.leaders.key(key.clone()) {
            Some(Intent::Apply) => self.apply_leaders(false, host),
            Some(Intent::Save) => self.apply_leaders(true, host),
            Some(Intent::Reset) => self.reset_leaders(),
            Some(Intent::Close) => self.close(host),
            Some(Intent::CaptureCancelled | Intent::Captured) => self.focus = None,
            // Enter always leaves a mode, so it cannot be the toggle. Wait for another key.
            Some(Intent::ReservedExit) => {},
            None if !key.key_modifiers.is_empty() || self.info.is_none() => {},
            None => match key.bare_key {
                BareKey::Char(' ') => self.select(),
                BareKey::Left | BareKey::Right | BareKey::Up | BareKey::Down => {
                    self.move_selection(key.bare_key);
                },
                _ => {},
            },
        }
    }

    fn select(&mut self) {
        let Some(field) = self.focus else {
            return;
        };
        if self.leaders.unconfirmed(field) {
            self.confirmation = Some(Confirmation {
                field,
                choices: self.leaders.choices(field),
                selected: 0,
                offset: 0,
                paging: Paging::default(),
                changed: false,
                drawn: false,
            });
        } else if field == ModifierField::Primary && self.leaders.unlock_first() {
            self.leaders.begin_capture();
        } else {
            self.leaders
                .toggle_modifier(field, MODIFIERS[self.modifier]);
        }
    }

    fn move_selection(&mut self, key: BareKey) {
        use ModifierField::{Primary, Secondary};

        let last = MODIFIERS.len() - 1;
        let (focus, modifier) = match (self.focus, key) {
            (None, _) => (Primary, 0),
            // The toggle takes one row, so every direction leaves it.
            (Some(Primary), _) if self.leaders.unlock_first() => (Secondary, 0),
            (Some(Secondary), BareKey::Left | BareKey::Right) if self.leaders.unlock_first() => {
                (Primary, 0)
            },
            (Some(Secondary), BareKey::Up) if self.leaders.unlock_first() && self.modifier == 0 => {
                (Primary, 0)
            },
            (Some(Secondary), BareKey::Down)
                if self.leaders.unlock_first() && self.modifier == last =>
            {
                (Primary, 0)
            },
            (Some(focus), BareKey::Up) => (focus, self.modifier.saturating_sub(1)),
            (Some(focus), BareKey::Down) => (focus, (self.modifier + 1).min(last)),
            (Some(Primary), _) => (Secondary, self.modifier),
            (Some(Secondary), _) => (Primary, self.modifier),
        };
        self.focus = Some(focus);
        self.modifier = modifier;
    }

    /// Follow the live bindings while the question is open.
    fn refresh_confirmation(&mut self) {
        let Some(open) = &mut self.confirmation else {
            return;
        };
        if !self.leaders.unconfirmed(open.field) {
            self.confirmation = None;
            return;
        }
        let choices = self.leaders.choices(open.field);
        if choices == open.choices {
            return;
        }
        let before = open.choices.get(open.selected);
        let same_leader = choices
            .iter()
            .position(|choice| Some(&choice.leader) == before.map(|before| &before.leader));
        if same_leader.and_then(|index| choices.get(index)) != before {
            open.changed = true;
            open.offset = 0;
        }
        open.selected = same_leader.unwrap_or(0);
        open.choices = choices;
        open.drawn = !open.changed;
    }

    fn confirmation_key(&mut self, key: &KeyWithModifier) {
        let Some(open) = &mut self.confirmation else {
            return;
        };
        if !key.key_modifiers.is_empty() {
            return;
        }
        match key.bare_key {
            BareKey::Esc => self.confirmation = None,
            BareKey::Enter if open.drawn => {
                let field = open.field;
                if let Some(choice) = open.choices.get(open.selected) {
                    self.leaders.confirm(field, choice);
                }
                self.confirmation = None;
            },
            // A choice that does not fit scrolls before the next one is selected.
            BareKey::Down => {
                open.changed = false;
                if open.offset < open.paging.max {
                    open.offset = (open.offset + open.paging.step).min(open.paging.max);
                } else if open.selected + 1 < open.choices.len() {
                    open.selected += 1;
                    open.offset = 0;
                }
            },
            BareKey::Up => {
                open.changed = false;
                if open.offset > 0 {
                    open.offset = open.offset.saturating_sub(open.paging.step);
                } else if open.selected > 0 {
                    open.selected -= 1;
                }
            },
            _ => {},
        }
    }

    fn apply_leaders(&mut self, save: bool, host: &mut Host<'_>) {
        let plan = match self.leaders.plan_live() {
            Ok(plan) => plan,
            Err(conflict) => {
                let reason = conflict_text(&conflict, self.leaders.unlock_first());
                self.notice = Some(Notice::new(format!("Nothing changed. {reason}")));
                return;
            },
        };
        let Some(expected) = self.leaders.expected() else {
            let reason = conflict_text(&Conflict::SnapshotUnavailable, false);
            self.notice = Some(Notice::new(format!("Nothing changed. {reason}")));
            return;
        };
        self.reported = None;
        let outcome = host.call(
            Command::RebindKeysGuarded {
                keys_to_rebind: plan.edits.keys_to_rebind.clone(),
                keys_to_unbind: plan.edits.keys_to_unbind.clone(),
                write_config_to_disk: save,
                expected: Box::new(expected),
            },
            |reply| match reply {
                TypedReply::Rebind(outcome) => Some(outcome),
                _ => None,
            },
        );
        let saved = matches!(outcome, Ok(RebindOutcome::Saved));
        let mut text = match outcome {
            Ok(RebindOutcome::Applied) => APPLIED.to_owned(),
            Ok(RebindOutcome::Saved) => SAVED.to_owned(),
            Ok(RebindOutcome::AppliedNotSaved { file_path, reason }) => {
                let file_path = file_path.map(|path| path.display().to_string());
                // A small pane cuts off the end, so the outcome comes before the long details.
                let text = format!(
                    "{NOT_SAVED} {}",
                    write_failure(file_path.as_deref(), Some(&reason))
                );
                self.reported = Some((file_path, reason));
                text
            },
            Ok(RebindOutcome::Conflict { reason }) => {
                // The server has other bindings than this editor, so take the next update as it is.
                self.leaders.refused();
                self.refresh_leaders(host);
                self.notice = Some(Notice::new(format!("Nothing changed: {reason}")));
                return;
            },
            Err(error) => {
                let text = if pre_dispatch(&error, "RebindKeysGuarded") {
                    format!("Nothing changed: {}", error.into_user())
                } else {
                    self.leaders.refused();
                    format!(
                        "The change may have been applied: {}. Check your keys before you try again.",
                        error.into_user()
                    )
                };
                self.notice = Some(Notice::new(text));
                return;
            },
        };
        self.pending = None;
        let unchanged =
            plan.edits.keys_to_rebind.is_empty() && plan.edits.keys_to_unbind.is_empty();
        self.leaders.adopt(&plan);
        self.reset_leaders();
        if let (Some(record), Some(info)) = (self.leaders.record(), self.live()) {
            let unknown = [&record.ownership.primary, &record.ownership.secondary]
                .contains(&&FamilyOwnership::Unknown);
            // Without a change, an unanswered question must not replace an earlier answer.
            if (saved || !(unchanged && unknown))
                && let Err(error) = self.remember(&record, saved, &info, host)
            {
                host.log(&error);
                text = format!("{text} {NOT_REMEMBERED}");
            }
        }
        self.notice = Some(Notice::new(text));
    }

    fn preset_key(&mut self, key: &KeyWithModifier, host: &mut Host<'_>) -> bool {
        let modifiers: Vec<_> = key.key_modifiers.iter().collect();
        let ctrl = modifiers == [&yinz_plugin_sdk::types::data::KeyModifier::Ctrl];
        match key.bare_key {
            BareKey::Char('c') if ctrl => self.close(host),
            BareKey::Char('a') if ctrl && !self.setup => match self.preset {
                Some(preset) => self.apply_preset(preset, true, host),
                None => return false,
            },
            _ if !modifiers.is_empty() => return false,
            BareKey::Esc => self.close(host),
            BareKey::Down => {
                self.preset = match self.preset {
                    None => Some(Preset::Default),
                    Some(Preset::Default) => Some(Preset::UnlockFirst),
                    Some(Preset::UnlockFirst) => None,
                };
            },
            BareKey::Up => {
                self.preset = match self.preset {
                    None => Some(Preset::UnlockFirst),
                    Some(Preset::UnlockFirst) => Some(Preset::Default),
                    Some(Preset::Default) => None,
                };
            },
            BareKey::Enter => match self.preset {
                Some(preset) => self.apply_preset(preset, self.setup, host),
                None => self.preset = Some(Preset::Default),
            },
            _ => return false,
        }
        true
    }

    fn apply_preset(&mut self, preset: Preset, save: bool, host: &mut Host<'_>) {
        let (primary, secondary) = ([PRESET_PRIMARY].into(), [PRESET_SECONDARY].into());
        let source = generate(preset, &primary, &secondary);
        let mode = match preset {
            Preset::Default => InputMode::Normal,
            Preset::UnlockFirst => InputMode::Locked,
        };
        // The server processes both commands in order, so the mode sees the new bindings.
        let sent = host
            .command(Command::Reconfigure(source, save))
            .and_then(|_| host.command(Command::SwitchToMode(mode)));
        if let Err(error) = sent {
            self.notice = Some(Notice::new(format!(
                "Could not apply the preset: {}",
                error.into_user()
            )));
            return;
        }
        self.pending = Some(PendingPreset {
            preset,
            primary,
            secondary,
        });
        if self.setup {
            match ProjectForm::start(host) {
                Ok(project) => {
                    self.screen = Screen::Project;
                    self.project = Some(project);
                },
                Err(error) => {
                    self.notice = Some(Notice::new(format!("Could not continue setup: {error}")));
                },
            }
        } else {
            self.preset = None;
            self.notice = Some(Notice {
                text: if save { SAVED } else { APPLIED }.into(),
                preset_saved: save,
            });
        }
        self.check_preset(host);
    }

    fn write_failed(&mut self, path: Option<String>, reason: Option<String>) -> bool {
        let failure = (path, reason.clone().unwrap_or_default());
        if self.reported.as_ref() == Some(&failure) {
            self.reported = None;
            return false;
        }
        if self
            .notice
            .as_ref()
            .is_some_and(|notice| notice.preset_saved)
        {
            self.notice = None;
        }
        if let Some(project) = &mut self.project {
            project.notice = Some(
                "The keybinding preset could not be saved. You can retry it later in Configuration.",
            );
        } else {
            self.failure = Some(write_failure(failure.0.as_deref(), reason.as_deref()));
        }
        true
    }

    fn close(&mut self, host: &mut Host<'_>) {
        self.closed = true;
        if let Err(error) = host.command(Command::CloseSelf) {
            self.closed = false;
            self.notice = Some(Notice::new(error.into_user().to_string()));
        }
    }

    fn message(&self) -> Option<&str> {
        self.failure
            .as_deref()
            .or_else(|| self.notice.as_ref().map(|notice| notice.text.as_str()))
    }

    fn leader(&self, field: ModifierField) -> Leader<'_> {
        if self.info.is_none() {
            return Leader::Waiting;
        }
        if self.leaders.unconfirmed(field) {
            let choices = self.leaders.choices(field);
            let leaders: Vec<_> = choices
                .iter()
                .filter_map(|choice| choice.leader.as_ref())
                .collect();
            return Leader::Unconfirmed {
                found: match leaders.as_slice() {
                    [] => "None found".into(),
                    [leader] => leader.to_string(),
                    _ => format!("{} found", leaders.len()),
                },
            };
        }
        match field {
            ModifierField::Primary if self.leaders.is_capturing() => Leader::Capturing,
            ModifierField::Primary if self.leaders.unlock_first() => {
                Leader::Toggle(self.leaders.unlock())
            },
            ModifierField::Primary => Leader::Modifiers(self.leaders.primary()),
            ModifierField::Secondary => Leader::Modifiers(self.leaders.secondary()),
        }
    }

    fn frame(&mut self, rows: usize, columns: usize) -> String {
        if let Some(open) = &mut self.confirmation {
            let name = leader_name(open.field, self.leaders.unlock_first());
            let message = self
                .failure
                .as_deref()
                .or_else(|| self.notice.as_ref().map(|notice| notice.text.as_str()))
                .or_else(|| {
                    open.changed
                        .then_some("Your keybindings changed. Check the choice again.")
                });
            let (frame, paging) = layout::confirmation(
                &layout::Confirmation {
                    name,
                    choices: &open.choices,
                    selected: open.selected,
                    offset: open.offset,
                    message,
                },
                rows,
                columns,
            );
            open.paging = paging;
            open.offset = open.offset.min(paging.max);
            open.drawn = rows > 0 && columns > 0;
            return frame;
        }
        let default = ModeInfo::default();
        let mode = self.info.as_ref().unwrap_or(&default);
        match (self.screen, self.setup) {
            (Screen::Rebind, _) => layout::rebind(
                &layout::Rebind {
                    mode,
                    unlock_first: self.leaders.unlock_first(),
                    primary: self.leader(ModifierField::Primary),
                    secondary: self.leader(ModifierField::Secondary),
                    focus: self.focus,
                    modifier: self.modifier,
                    message: self.message(),
                },
                rows,
                columns,
            ),
            (_, true) => layout::setup_presets(self.preset, self.message(), rows, columns),
            (_, false) => layout::presets(mode, self.preset, self.message(), rows, columns),
        }
    }
}

impl Plugin for Configuration {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };

    fn pane(_: &BTreeMap<String, String>) -> bool {
        true
    }

    fn load(&mut self, configuration: BTreeMap<String, String>, host: &mut Host<'_>) {
        self.setup = configuration
            .get("is_setup_wizard")
            .is_some_and(|value| value == "true");
        send(
            host,
            subscribe([
                EventType::Key,
                EventType::FailedToWriteConfigToDisk,
                EventType::ModeUpdate,
            ]),
        );
        match host.get_plugin_ids() {
            Ok(ids) => self.store = Some(OwnershipStore::new(ids.host_id, ids.client_id)),
            Err(error) => host.log(&error.to_string()),
        }
        if self.setup {
            self.screen = Screen::Presets;
            self.preset = Some(Preset::Default);
            rename(1, host);
        } else {
            let id = PluginId::new(host.context().plugin.id);
            send(host, Command::RenamePluginPane(id, "Configuration".into()));
        }
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        if self.closed {
            return false;
        }
        match event {
            Event::ModeUpdate(info) => {
                let mut theme = self.info.as_ref().map(|info| info.style.colors);
                let themed = theme_changed(&mut theme, &info);
                self.mode_changed(info, host);
                self.project.is_none() || themed
            },
            Event::FailedToWriteConfigToDisk { file_path, reason } => {
                self.write_failed(file_path, reason)
            },
            event => match (&mut self.project, event) {
                (Some(project), event) => project.update(event, host),
                (None, Event::Key(key)) => self.key(key, host),
                _ => false,
            },
        }
    }

    fn render(&mut self, rows: usize, columns: usize, host: &mut Host<'_>) -> String {
        let Some(project) = &mut self.project else {
            return self.frame(rows, columns);
        };
        let buffer = project.render(rows, columns, host);
        finish_frame(host, buffer).unwrap_or_else(|error| {
            host.log(&error.to_string());
            String::new()
        })
    }

    fn unload(&mut self, host: &mut Host<'_>) {
        if let Some(project) = &self.project {
            project.wizard.unload(host);
        }
    }
}

/// The second and third step of the first-run setup. `Wizard` owns the work and the drafts,
/// and the dialogs own what the user is typing.
struct ProjectForm {
    wizard: Wizard,
    existing: Dialog,
    create: Dialog,
    launch: Option<Dialog>,
    notice: Option<&'static str>,
}

impl ProjectForm {
    fn start(host: &mut Host<'_>) -> Result<Self, String> {
        host.command(subscribe([EventType::Mouse, EventType::PastedText]))
            .map_err(|error| error.into_user().to_string())?;
        let wizard = Wizard::start(host).map_err(|error| format!("{error:#}"))?;
        rename(2, host);
        let directory = wizard.view().draft.directory;
        Ok(Self {
            wizard,
            existing: project_dialog(Mode::Existing, &directory),
            create: project_dialog(Mode::Create, &directory),
            launch: None,
            notice: None,
        })
    }

    fn dialog(&mut self, mode: Mode) -> &mut Dialog {
        match (&mut self.launch, mode) {
            (Some(launch), _) => launch,
            (None, Mode::Existing) => &mut self.existing,
            (None, Mode::Create) => &mut self.create,
        }
    }

    /// Show what the wizard did since the last event. Its callbacks run after `update`.
    fn sync(&mut self, host: &mut Host<'_>) -> View {
        let view = self.wizard.view();
        if let Some(project) = &view.project {
            if self.launch.is_none() {
                self.launch = Some(launch_dialog(
                    &format!("{}\n{}", project.name, project.root.display()),
                    &view.providers,
                ));
                rename(3, host);
            }
            if view.phase == Phase::LaunchUnconfirmed
                && let Some(launch) = &mut self.launch
            {
                let form = launch.form_mut();
                for (id, label) in LAUNCH_BUTTONS {
                    if let Some(button) = form.button_by_id_mut(id)
                        && !button.is_disabled()
                    {
                        *button = Button::new(label).disabled(true);
                        form.focus_on("finish");
                    }
                }
            }
        } else if let Some(input) = self
            .dialog(view.mode)
            .form_mut()
            .field_by_id_mut("path")
            .and_then(|field| field.input_mut())
            && input.get_text() != view.draft.directory
        {
            input.set_text(view.draft.directory.clone());
        }
        view
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        let view = self.sync(host);
        let form_event = match &event {
            Event::Key(key) => {
                if view.phase == Phase::Browsing {
                    // The key was meant for the picker.
                    return true;
                }
                if *key == KeyWithModifier::new(BareKey::Esc) {
                    self.wizard.act(Action::Skip, host);
                    return true;
                }
                if view.phase == Phase::Pending {
                    return false;
                }
                let dialog = self.dialog(view.mode);
                if *key == KeyWithModifier::new(BareKey::Char('f')).with_ctrl_modifier()
                    && dialog.form().focused_id() == Some("path")
                {
                    self.wizard.act(Action::Browse, host);
                    return true;
                }
                dialog_event(dialog, &event)
            },
            Event::Mouse(_) | Event::PastedText(_)
                if matches!(view.phase, Phase::Browsing | Phase::Pending) =>
            {
                return view.phase == Phase::Browsing;
            },
            Event::Mouse(_) => dialog_event(self.dialog(view.mode), &event),
            Event::PastedText(text) => {
                match self.dialog(view.mode).form_mut().insert_pasted_text(text) {
                    Some(id) => FormEvent::FieldChanged(id),
                    None => return false,
                }
            },
            _ => {
                self.wizard.update(event, host);
                return false;
            },
        };
        if view.project.is_none() {
            let form = self.dialog(view.mode).form();
            let draft = Draft {
                directory: form.text("path").to_owned(),
                name: form.text("name").to_owned(),
                folder: form.text("folder").to_owned(),
            };
            if draft != view.draft {
                self.wizard.act(Action::Edit(draft), host);
            }
        }
        match &form_event {
            FormEvent::Cancel => self.wizard.act(Action::Skip, host),
            FormEvent::FieldChanged(id) if id == "mode" => self.switch_mode(view.mode, host),
            FormEvent::ButtonPressed(id) => {
                self.notice = None;
                let action = match id.as_str() {
                    "open" => Action::Submit,
                    "agent" => {
                        let provider = self.dialog(view.mode).form().text("provider").to_owned();
                        Action::LaunchAgent(provider)
                    },
                    "terminal" => Action::OpenTerminal,
                    _ => Action::Finish,
                };
                self.wizard.act(action, host);
            },
            _ => {},
        }
        form_event.should_render()
    }

    fn switch_mode(&mut self, from: Mode, host: &mut Host<'_>) {
        let selected = self
            .dialog(from)
            .form()
            .select_by_id("mode")
            .and_then(Select::selected_index);
        let mode = if selected == Some(1) {
            Mode::Create
        } else {
            Mode::Existing
        };
        self.wizard.act(Action::Select(mode), host);
        // Each form keeps its own choice, so a return shows the form the user left.
        for mode in [Mode::Existing, Mode::Create] {
            let form = self.dialog(mode).form_mut();
            if let Some(select) = form.select_by_id_mut("mode") {
                select.select_index(usize::from(mode == Mode::Create));
            }
        }
        self.dialog(mode).form_mut().focus_on("path");
    }

    fn render(&mut self, rows: usize, columns: usize, host: &mut Host<'_>) -> RenderBuffer {
        let view = self.sync(host);
        self.frame(&view, rows, columns)
    }

    fn frame(&mut self, view: &View, rows: usize, columns: usize) -> RenderBuffer {
        if view.creating {
            return layout::creating(&view.status, rows, columns);
        }
        let help = match (view.project.is_some(), columns < 30) {
            (_, true) => "Tab Enter Esc",
            (true, false) => "Tab next · Enter select · Esc skip",
            (false, false) if rows < 12 || columns < 50 => "^F browse · Tab · Enter · Esc",
            (false, false) => "Ctrl-f browse folder · Tab next · Enter select · Esc skip",
        };
        let status: Vec<_> = [Some(view.status.as_str()), self.notice]
            .into_iter()
            .flatten()
            .filter(|line| !line.is_empty())
            .collect();
        let status = (!status.is_empty()).then(|| Text::new(status.join("\n")));
        let dialog = self.dialog(view.mode);
        dialog.set_help(Some(Text::new(help)));
        dialog.set_status(status);
        dialog.render_buffer(Rect::new(0, 0, columns, rows))
    }
}

const LAUNCH_BUTTONS: [(&str, &str); 2] =
    [("agent", "Launch agent"), ("terminal", "Open terminal")];

fn project_dialog(mode: Mode, directory: &str) -> Dialog {
    let create = mode == Mode::Create;
    let select = Select::new(["Use existing folder", "Create new project"])
        .with_selected(usize::from(create));
    let (path, button, message) = if create {
        (
            "Parent directory",
            "Create project",
            "Create a new Git project. The parent directory must already exist.",
        )
    } else {
        (
            "Folder or local Git repository",
            "Use folder",
            "Choose an existing local folder. You can add more projects later.",
        )
    };
    let mut form = Form::new().select("mode", "Project", select).field(
        "path",
        path,
        TextInput::new(directory.to_owned()),
    );
    if create {
        form = form.field("folder", "New folder name", TextInput::empty());
    }
    form = form
        .field("name", "Project name (optional)", TextInput::empty())
        .button("open", Button::new(button));
    form.focus_on("path");
    Dialog::new(Text::new("Choose your first project"), form)
        .message(Text::new(message))
        .wrap_text(true)
}

fn launch_dialog(project: &str, providers: &[String]) -> Dialog {
    let providers = Select::new(providers).with_selected(0);
    let mut form = Form::new().select("provider", "Agent provider", providers);
    for (id, label) in LAUNCH_BUTTONS {
        form = form.button(id, Button::new(label));
    }
    form = form.button("finish", Button::new("Finish without launching"));
    Dialog::new(Text::new("Start working"), form)
        .message(Text::new(project))
        .wrap_text(true)
}

fn rename(step: usize, host: &mut Host<'_>) {
    let id = PluginId::new(host.context().plugin.id);
    let title = format!("First Run Setup Wizard (Step {step}/3)");
    send(host, Command::RenamePluginPane(id, title));
}

fn subscribe<const N: usize>(events: [EventType; N]) -> Command {
    Command::Subscribe(events.into())
}

fn send(host: &mut Host<'_>, command: Command) {
    if let Err(error) = host.command(command) {
        host.log(&error.to_string());
    }
}

fn write_failure(path: Option<&str>, reason: Option<&str>) -> String {
    let mut text = "Failed to write configuration file".to_owned();
    match path {
        Some(path) => text.push_str(&format!(": {path}")),
        None => text.push('.'),
    }
    if let Some(reason) = reason {
        text.push_str(&format!(" {reason}"));
    }
    text
}

fn conflict_text(conflict: &Conflict, unlock_first: bool) -> String {
    let (mode, key, reason) = match conflict {
        Conflict::SnapshotUnavailable => {
            return "Your keybindings have not arrived yet. Try again.".into()
        },
        Conflict::OwnershipRequired(field) => {
            return format!(
                "Confirm the {} first: select it and press <SPACE>.",
                leader_name(*field, unlock_first)
            )
        },
        Conflict::Binding { mode, key, reason } => (mode, key, reason),
    };
    match reason {
        BindingConflict::Occupied { .. } | BindingConflict::AlreadyBound => {
            format!("{key} already has a binding in {mode:?} mode. Choose another leader.")
        },
        BindingConflict::CompetingDestinations { .. } => {
            format!("{key} would need two actions in {mode:?} mode. Choose different leaders.")
        },
        BindingConflict::ProtectedExit => {
            format!("{key} always leaves {mode:?} mode, so it cannot be changed here.")
        },
        BindingConflict::AmbiguousToggle => format!(
            "{key} also leaves a mode without being its toggle. Change it in the configuration file."
        ),
        BindingConflict::ModifiedExitNeedsCompleteToggle => format!(
            "{key} is not the toggle in {mode:?} mode, so a key with Enter or Esc cannot replace it. Choose another key."
        ),
        BindingConflict::MissingPrimaryAnchor | BindingConflict::MissingToggleAnchor => {
            format!("{key} no longer leaves {mode:?} mode. Confirm this leader first.")
        },
        BindingConflict::UnsupportedNewPaneMode => {
            format!("The New Pane shortcut {key} in {mode:?} mode cannot move with the leader.")
        },
        BindingConflict::LastLockedExit => {
            format!("No key that your keyboard can send would leave Locked mode without {key}.")
        },
        BindingConflict::WriteTargetUnavailable
        | BindingConflict::Layered
        | BindingConflict::UnderlayMismatch { .. } => {
            format!("{key} in {mode:?} mode is set by another part of the configuration.")
        },
    }
}

#[cfg(test)]
#[path = "unit/configuration.rs"]
mod tests;
