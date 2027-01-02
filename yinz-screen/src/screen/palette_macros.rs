//! Macros: running their steps, their palette rows, and the forms that write them.
//!
//! The steps run one at a time. Each is aimed at what its client has focused when its turn comes,
//! so a step acts on the pane or tab that the one before it opened. An action runs on its own
//! thread, which sends the rest of the macro back as [`ScreenInstruction::ContinueMacro`].
use super::{new_pane, new_tab, notify, Builtin, EntryKind, Screen};
use crate::screen::context_menu::Origin;
use crate::ui::command_palette::{Entry, Field, Form, FormAction, Outcome};
use crate::ClientId;
use std::collections::BTreeMap;
use std::path::PathBuf;
use yinz_bus::macros::{MacroEdit, MacroRun};
use yinz_bus::route::NotificationEnd;
use yinz_bus::screen::ScreenInstruction;
use yinz_bus::ServerInstruction;
use yinz_command_palette::command_palette::escape_literal;
use yinz_config::macros::commands::{PaletteCommand, Placement};
use yinz_config::macros::{checked_name, edit_fragment, Macro, Step};
use yinz_runtime::errors::prelude::*;
use yinz_types::command_palette::InputOptions;
use yinz_types::data::PaneId;
use yinz_types::geometry::Direction;
use yinz_types::input::actions::Action;
use yinz_types::input::command::RunCommandAction;
use yinz_types::input::options::Options;
use yinz_types::internal_ids::TabId;

const DELETE_MACRO: &str = "delete-macro:";
const CONFIRM_DELETE: &str = "confirm-delete-macro:";
const COMMANDS_HELP: &str = "One on each line, such as `split-right \"htop\"` or \
    `WriteChars \"make\\n\"`. `arg \"branch\"` asks for a value, and `{branch}` stands for it. \
    Shift-Enter starts a new line.";

/// What a step leaves to do.
enum Progress {
    /// The step is done.
    Done,
    /// The step runs elsewhere and continues the macro from there.
    Running,
}

pub(super) fn macro_entry_id(name: &str) -> String {
    format!("macro:{name}")
}

/// The palette rows of the macros, and the rows of the page that chooses one to edit.
pub(super) fn entries(macros: &BTreeMap<String, Macro>) -> Vec<(Entry, Builtin)> {
    let entry = |id, name: &str, it: &Macro, aliases, kind| Entry {
        id,
        label: escape_literal(name),
        description: escape_literal(&it.description),
        shortcut: String::new(),
        aliases,
        kind,
    };
    let rows = macros.iter().map(|(name, it)| {
        let mut aliases = it.aliases.clone();
        aliases.push("macro".into());
        (
            entry(macro_entry_id(name), name, it, aliases, EntryKind::Command),
            Builtin::Macro(name.clone()),
        )
    });
    let editors = macros.iter().map(|(name, it)| {
        (
            entry(
                format!("edit-macro:{name}"),
                name,
                it,
                it.aliases.clone(),
                EntryKind::Macro,
            ),
            Builtin::EditMacro(Some(name.clone())),
        )
    });
    rows.chain(editors).collect()
}

impl Screen {
    /// The action behind a palette row, aimed at this pane and tab. `Err` also covers the
    /// commands that have no action.
    pub(super) fn palette_action(
        &self,
        command: &PaletteCommand,
        pane: PaneId,
        tab: TabId,
    ) -> Result<Action, String> {
        let group = || {
            self.core
                .tab_group_ids
                .get(&tab)
                .copied()
                .filter(|_| self.tab_groups_enabled())
                .ok_or_else(|| "Tab groups are off".to_owned())
        };
        Ok(match command {
            PaletteCommand::NewPane {
                placement,
                name,
                cwd,
                program,
            } => {
                let cwd = directory(cwd.as_deref())?;
                let command = match (program.split_first(), cwd) {
                    (Some((program, args)), cwd) => Some(RunCommandAction {
                        command: PathBuf::from(program),
                        args: args.to_vec(),
                        cwd,
                        // The `Run` action of a key keeps the output on screen too.
                        hold_on_close: true,
                        ..Default::default()
                    }),
                    (None, Some(cwd)) => Some(self.shell_command_in(cwd)),
                    (None, None) => None,
                };
                let (direction, floating) = match placement {
                    Placement::Automatic => (
                        None,
                        self.core
                            .tabs
                            .get(&tab)
                            .is_some_and(|tab| tab.are_floating_panes_visible()),
                    ),
                    Placement::Tiled => (None, false),
                    Placement::Right => (Some(Direction::Right), false),
                    Placement::Down => (Some(Direction::Down), false),
                    Placement::Floating => (None, true),
                };
                new_pane(direction, name.clone(), command, floating)
            },
            PaletteCommand::NewTab { name, cwd } => {
                new_tab(name.clone(), directory(cwd.as_deref())?)
            },
            PaletteCommand::RenamePane(name) => Action::RenamePaneByPaneId {
                pane_id: Some(pane),
                name: name.clone().into_bytes(),
            },
            PaletteCommand::RenameTab(name) => Action::RenameTabById {
                id: tab,
                name: name.clone(),
            },
            PaletteCommand::RenameTabGroup(name) => Action::RenameTabGroup {
                id: group()?,
                name: name.clone(),
            },
            PaletteCommand::ClosePane => Action::CloseFocusByPaneId { pane_id: pane },
            PaletteCommand::CloseTab => Action::CloseTabById { id: tab },
            PaletteCommand::CloseTabGroup => Action::CloseTabGroup { id: group()? },
            PaletteCommand::NewTabGroup => {
                group()?;
                Action::NewTabGroup
            },
            PaletteCommand::SwitchTabGroup(name) => {
                group()?;
                let id = self
                    .core
                    .tab_groups
                    .keys()
                    .find(|id| self.tab_group_name(**id).as_ref() == Some(name))
                    .ok_or_else(|| format!("There is no tab group {name:?}"))?;
                Action::SwitchTabGroup { id: *id }
            },
            PaletteCommand::ToggleFullscreen => {
                Action::ToggleFocusFullscreenByPaneId { pane_id: pane }
            },
            PaletteCommand::ToggleFloating => {
                Action::TogglePaneEmbedOrFloatingByPaneId { pane_id: pane }
            },
            PaletteCommand::ToggleFloatingVisible => Action::ToggleFloatingPanesByTabId { id: tab },
            PaletteCommand::MovePane(None) => Action::BreakPane,
            PaletteCommand::MovePane(Some(Direction::Left)) => Action::BreakPaneLeft,
            PaletteCommand::MovePane(Some(_)) => Action::BreakPaneRight,
            PaletteCommand::MoveTab(direction) => Action::MoveTabByTabId {
                id: tab,
                direction: *direction,
            },
            PaletteCommand::Detach => Action::Detach,
            PaletteCommand::SwitchProject(_)
            | PaletteCommand::ChangeTheme { .. }
            | PaletteCommand::Open(_)
            | PaletteCommand::PluginAction { .. } => {
                return Err("This command has no action".into());
            },
        })
    }

    /// What a step that names a layout is read with.
    fn macro_options(&self) -> Options {
        Options {
            layout_dir: self.core.layout_dir.clone(),
            default_layout: self.core.default_layout_name.clone().map(PathBuf::from),
            ..Default::default()
        }
    }

    /// Run a macro by name, or open its form if `args` leaves a value out.
    pub(crate) fn run_macro(
        &mut self,
        client: ClientId,
        name: String,
        args: BTreeMap<String, String>,
        mut completion: Option<NotificationEnd>,
    ) {
        // Whatever drops the run before its last step is done must not read as success.
        if let Some(completion) = &mut completion {
            completion.require_confirmation(format!("Macro {name:?} did not finish"));
        }
        let steps = match self.core.macros.get(&name) {
            _ if self.get_active_pane_id(&client).is_none() => {
                Err("no client with an active pane is attached to this session".to_owned())
            },
            None => Err("there is no macro with this name".to_owned()),
            Some(it) if it.asks(&args) => it
                .check_values(&args)
                .and_then(|()| self.open_palette_root(client))
                .map(|()| {
                    self.show_macro_form(client, &name, &args);
                    None
                }),
            Some(it) => it.instantiate(&args, &self.macro_options()).map(Some),
        };
        match steps {
            Ok(Some(steps)) => self.send_macro(MacroRun::new(client, name, steps, completion)),
            Ok(None) => {
                if let Some(state) = self.palette.command_palettes.get_mut(&client) {
                    state.macro_caller = completion.map(|mut completion| {
                        completion.require_confirmation(format!(
                            "Macro {name:?} did not run: its form was closed"
                        ));
                        (name, completion)
                    });
                }
            },
            Err(error) => {
                self.fail_macro(MacroRun::new(client, name, vec![], completion), &error);
            },
        }
    }

    fn show_macro_form(&mut self, client: ClientId, name: &str, args: &BTreeMap<String, String>) {
        let Some(it) = self.core.macros.get(name) else {
            return;
        };
        let names = it.args.iter().map(|arg| arg.name.clone()).collect();
        let fields = it
            .args
            .iter()
            .map(|arg| {
                let value = args.get(&arg.name).or(arg.default.as_ref());
                let value = value.map(String::as_str);
                let label = escape_literal(arg.label());
                if !arg.choices.is_empty() {
                    Field::choice_of(&label, &arg.choices, value)
                } else if arg.number {
                    Field::input(&label, value.unwrap_or_default(), input("number", ""))
                } else {
                    Field::text(&label, value.unwrap_or_default())
                }
            })
            .collect();
        let form = Form::new(
            macro_entry_id(name),
            escape_literal(name),
            fields,
            "Run",
            false,
        );
        if let Some(state) = self.palette.command_palettes.get_mut(&client) {
            state.widget.open_form(form);
            state.macro_args = names;
        }
    }

    /// A chosen macro row, or its form with one value for each argument.
    pub(super) fn run_palette_macro(
        &mut self,
        client: ClientId,
        name: String,
        values: Option<Vec<String>>,
    ) {
        let steps = match self.core.macros.get(&name) {
            None => Err("This macro no longer exists".to_owned()),
            Some(it) if values.is_none() && !it.args.is_empty() => {
                self.show_macro_form(client, &name, &BTreeMap::new());
                self.palette
                    .refresh_plugin_palette(&self.core, client, false);
                return;
            },
            Some(it) => {
                let asked = self.palette.command_palettes.get(&client);
                let names = asked.into_iter().flat_map(|state| &state.macro_args);
                let values = names.cloned().zip(values.unwrap_or_default()).collect();
                it.instantiate(&values, &self.macro_options())
            },
        };
        match steps {
            Ok(steps) => {
                let caller = self.palette.command_palettes.get_mut(&client);
                let caller = caller.and_then(|state| state.macro_caller.take());
                let completion =
                    caller
                        .filter(|(asked, _)| *asked == name)
                        .map(|(_, mut completion)| {
                            completion
                                .require_confirmation(format!("Macro {name:?} did not finish"));
                            completion
                        });
                self.close_command_palette(client);
                self.send_macro(MacroRun {
                    announce: true,
                    ..MacroRun::new(client, name, steps, completion)
                });
            },
            Err(error) => self.show_palette_error(client, error),
        }
    }

    fn show_palette_error(&mut self, client: ClientId, error: String) {
        if let Some(state) = self.palette.command_palettes.get_mut(&client) {
            state.widget.set_error(error);
        }
    }

    /// The steps stay behind the instructions that are already queued, such as those of the keys
    /// before this one.
    fn send_macro(&self, run: MacroRun) {
        self.core
            .bus
            .senders
            .send_to_screen(ScreenInstruction::ContinueMacro(Box::new(run)))
            .context("continuing a macro")
            .non_fatal();
    }

    /// End a macro early, and say why.
    fn fail_macro(&self, mut run: MacroRun, error: &str) {
        let message = if run.step == 0 {
            format!("Macro {:?} did not run: {error}", run.name)
        } else {
            format!("Macro {:?} stopped at step {}: {error}", run.name, run.step)
        };
        log::error!("{message}");
        if let Some(completion) = &mut run.completion {
            completion.set_exit_status(1);
            completion.set_error_message(message.clone());
        }
        notify(&self.core.bus.senders, message);
    }

    /// Perform the next step, and those after it that need no other thread.
    pub(crate) fn continue_macro(&mut self, mut run: MacroRun) {
        if let Some(error) = run.error.take() {
            self.fail_macro(run, &error);
            return;
        }
        loop {
            let client = run.client_id;
            let attached = self.core.active_tab_ids.contains_key(&client);
            let Some(step) = run.steps.pop_front() else {
                if run.announce && attached {
                    notify(&self.core.bus.senders, format!("Completed: {}", run.name));
                }
                run.confirm_if_done();
                return;
            };
            run.step += 1;
            if !attached {
                self.fail_macro(run, "the client left the session");
                return;
            }
            // A step that opens the palette is the last, and the page it opens says enough.
            if step.opens_palette() {
                run.announce = false;
            }
            match self.run_macro_step(&mut run, step) {
                Ok(Progress::Done) => {},
                Ok(Progress::Running) => return,
                Err(error) => {
                    self.fail_macro(run, &error);
                    return;
                },
            }
        }
    }

    /// Takes `run` only if the step is still running when this returns.
    fn run_macro_step(&mut self, run: &mut MacroRun, step: Step) -> Result<Progress, String> {
        let client = run.client_id;
        let (Some(tab), Some(pane)) = (
            self.core.active_tab_ids.get(&client).copied(),
            self.get_active_pane_id(&client),
        ) else {
            return Err("no pane has focus".into());
        };
        let action = match step {
            Step::Action(action) => *action,
            Step::Palette(PaletteCommand::SwitchProject(name)) => {
                self.switch_project(client, name)?;
                return Ok(Progress::Done);
            },
            Step::Palette(PaletteCommand::Open(id)) => {
                self.open_palette_row(client, &id)?;
                return Ok(Progress::Done);
            },
            Step::Palette(PaletteCommand::PluginAction { provider, action }) => {
                self.open_palette_plugin_action(client, provider, action)?;
                return Ok(Progress::Done);
            },
            Step::Palette(PaletteCommand::ChangeTheme { name, save }) => {
                return self.change_macro_theme(run, name, save);
            },
            Step::Palette(command) => {
                let action = self.palette_action(&command, pane, tab)?;
                self.validate_palette_split(pane, tab, &action)?;
                if matches!(action, Action::MoveTabByTabId { .. }) && self.core.tabs.len() < 2 {
                    return Err("there is no other tab".into());
                }
                action
            },
        };
        self.run_overlay_actions(
            pane,
            vec![action],
            client,
            Origin::Macro(Box::new(run.take())),
            self.core.default_shell_action.clone(),
        );
        Ok(Progress::Running)
    }

    /// The server checks and stores the theme, and answers with `PaletteThemeSaved`.
    fn change_macro_theme(
        &mut self,
        run: &mut MacroRun,
        name: String,
        permanent: bool,
    ) -> Result<Progress, String> {
        let request = uuid::Uuid::new_v4();
        self.core
            .bus
            .senders
            .send_to_server(ServerInstruction::SavePaletteTheme {
                client: run.client_id,
                request,
                name,
                permanent,
                cancelled: Default::default(),
            })
            .map_err(|error| error.to_string())?;
        self.palette.macro_themes.insert(request, run.take());
        Ok(Progress::Running)
    }

    /// Whether the answer to this theme change belongs to a macro, which then continues.
    pub(super) fn macro_theme_saved(
        &mut self,
        request: uuid::Uuid,
        result: &Result<String, String>,
    ) -> bool {
        let Some(mut run) = self.palette.macro_themes.remove(&request) else {
            return false;
        };
        run.error = result.as_ref().err().cloned();
        self.continue_macro(run);
        true
    }

    /// Open the palette at its first page, whatever it shows now.
    fn open_palette_root(&mut self, client: ClientId) -> Result<(), String> {
        self.cancel_theme_preview(client);
        // An open palette acts on the pane that it was opened over, which an earlier step can
        // have moved the focus away from.
        let focused = self.get_active_pane_id(&client);
        let open = self.palette.command_palettes.get(&client);
        if open.is_some_and(|state| Some(state.context.pane_id) != focused) {
            self.close_command_palette(client);
        }
        if !self.palette.command_palette_is_open(client) && !self.create_command_palette(client) {
            return Err("the command palette cannot open here".into());
        }
        if let Some(state) = self.palette.command_palettes.get_mut(&client) {
            state.restart();
        }
        self.refresh_command_palettes();
        self.palette
            .refresh_plugin_palette(&self.core, client, false);
        Ok(())
    }

    /// Open the palette and choose one of its rows.
    fn open_palette_row(&mut self, client: ClientId, id: &str) -> Result<(), String> {
        self.open_palette_root(client)?;
        if self
            .palette
            .command_palettes
            .get(&client)
            .is_some_and(|state| state.actions.contains_key(id))
        {
            self.handle_palette_outcome(client, Outcome::Activate(id.to_owned()));
            return Ok(());
        }
        self.close_command_palette(client);
        Err(match id.strip_prefix("agent:") {
            Some(agent) => format!("the command palette cannot start the agent {agent:?}"),
            None => format!("the command palette has no row {id:?}"),
        })
    }

    fn open_palette_plugin_action(
        &mut self,
        client: ClientId,
        provider: String,
        action: String,
    ) -> Result<(), String> {
        let target = self.palette.plugin_action(client, provider, action)?;
        self.open_palette_root(client)?;
        self.palette.launch(&self.core, client, target);
        Ok(())
    }

    pub(super) fn open_macro_editor(&mut self, client: ClientId, id: String, name: Option<&str>) {
        let form = match name {
            None => Ok(macro_form(id, "", "", "", "Create")),
            Some(name) => self
                .core
                .macros
                .get(name)
                .ok_or_else(|| "This macro no longer exists".to_owned())
                .and_then(|it| {
                    let mut form = macro_form(id, name, &it.description, &it.body_text()?, "Save");
                    form.actions = vec![FormAction {
                        id: format!("{DELETE_MACRO}{name}"),
                        label: "Delete macro…".into(),
                        description: String::new(),
                    }];
                    Ok(form)
                }),
        };
        match form {
            Ok(form) => {
                if let Some(state) = self.palette.command_palettes.get_mut(&client) {
                    state.widget.open_form(form);
                }
                self.palette
                    .refresh_plugin_palette(&self.core, client, false);
            },
            Err(error) => self.show_palette_error(client, error),
        }
    }

    /// Store what the editor's form holds. A mistake stays in the form, with what was typed.
    pub(super) fn save_macro(
        &mut self,
        client: ClientId,
        replaces: Option<String>,
        values: &[String],
    ) {
        let value = |index: usize| values.get(index).map(String::as_str).unwrap_or_default();
        let edit = checked_name(value(0)).and_then(|name| {
            if replaces.as_ref() != Some(&name) && self.core.macros.contains_key(&name) {
                return Err(format!("There is already a macro {name:?}"));
            }
            let it = Macro::from_text(value(1), value(2), &self.macro_options())?;
            Ok((name, it))
        });
        match edit {
            Ok((name, it)) => {
                let label = format!("Save macro {name}");
                self.store_macros(client, label, replaces, Some((name, it)));
            },
            Err(error) => self.show_palette_error(client, error),
        }
    }

    /// Handle the buttons that delete a macro. Returns whether the outcome was one of them.
    pub(super) fn macro_palette_outcome(&mut self, client: ClientId, outcome: &Outcome) -> bool {
        let Outcome::Submit { id, .. } = outcome else {
            return false;
        };
        if let Some(name) = id.strip_prefix(DELETE_MACRO) {
            let form = Form::new(
                format!("{CONFIRM_DELETE}{name}"),
                escape_literal(&format!("Delete macro {name}?")),
                vec![],
                "Delete macro",
                true,
            );
            if let Some(state) = self.palette.command_palettes.get_mut(&client) {
                state.widget.open_form(form);
            }
            return true;
        }
        let Some(name) = id.strip_prefix(CONFIRM_DELETE) else {
            return false;
        };
        let label = format!("Delete macro {name}");
        self.store_macros(client, label, Some(name.to_owned()), None);
        true
    }

    /// Save a change of the macros. The page stays open until `macro_edit_done`, so a refusal
    /// loses nothing that was typed.
    fn store_macros(
        &mut self,
        client: ClientId,
        label: String,
        replaces: Option<String>,
        stored: Option<(String, Macro)>,
    ) {
        let definition = stored.as_ref().map(|(name, it)| (name.as_str(), it));
        let config = match edit_fragment(replaces.as_deref(), definition) {
            Ok(config) => config,
            Err(error) => return self.show_palette_error(client, error),
        };
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return;
        };
        let request = uuid::Uuid::new_v4();
        state.macro_edit = Some((request, state.widget.page()));
        state.widget.set_busy(true);
        let pane = state.context.pane_id;
        let removed = replaces.filter(|old| definition.is_none_or(|(name, _)| name != old));
        self.run_overlay_actions(
            pane,
            vec![Action::Reconfigure {
                config,
                write_to_disk: true,
            }],
            client,
            Origin::Edit(Box::new(MacroEdit {
                client_id: client,
                request,
                label,
                removed,
                stored,
                result: Ok(false),
            })),
            None,
        );
    }

    /// Close the page that asked for a change of the macros, or show in it why there was none.
    pub(crate) fn macro_edit_done(&mut self, edit: MacroEdit) {
        let MacroEdit {
            client_id: client,
            request,
            label,
            removed,
            stored,
            result,
        } = edit;
        let macros = &self.core.macros;
        // What the session has now is what counts. A configuration file that is read after the
        // one with the edits can still define the macro.
        let unchanged = stored
            .filter(|(name, it)| macros.get(name) != Some(it))
            .map(|(name, _)| name)
            .or(removed.filter(|name| macros.contains_key(name)));
        // The user can have left the page meanwhile.
        let page = self.palette.command_palettes.get_mut(&client);
        let page = page.filter(|state| state.macro_edit == Some((request, state.widget.page())));
        let waiting = page.is_some();
        if let (Err(error), Some(_), Some(state)) = (&result, &unchanged, page) {
            state.macro_edit = None;
            state.widget.set_busy(false);
            state.widget.set_error(error.clone());
            return;
        }
        let message = match (result, unchanged) {
            (Err(error), _) => format!("{label}: {error}"),
            (Ok(false), _) => format!("Completion not confirmed: {label}"),
            (Ok(true), Some(name)) => {
                format!("{label}: another configuration file still defines {name:?}")
            },
            (Ok(true), None) => format!("Completed: {label}"),
        };
        if waiting {
            self.close_command_palette(client);
        }
        notify(&self.core.bus.senders, message);
    }
}

fn directory(path: Option<&str>) -> Result<Option<PathBuf>, String> {
    let directory = path.map(yinz_runtime::shared::expand_path).transpose()?;
    if directory.as_ref().is_some_and(|path| !path.is_dir()) {
        return Err("Directory does not exist or is not accessible".into());
    }
    Ok(directory)
}

fn input(kind: &str, help: &str) -> InputOptions {
    InputOptions {
        kind: kind.into(),
        help: help.into(),
        error: String::new(),
        minimum: None,
        maximum: None,
    }
}

fn macro_form(id: String, name: &str, description: &str, body: &str, submit: &str) -> Form {
    let title = match name {
        "" => "Create macro".to_owned(),
        name => format!("Edit macro {name}"),
    };
    Form::new(
        id,
        escape_literal(&title),
        vec![
            Field::text("Name", name),
            Field::text("Description", description),
            Field::input("Commands", body, input("multiline", COMMANDS_HELP)),
        ],
        submit,
        false,
    )
}
