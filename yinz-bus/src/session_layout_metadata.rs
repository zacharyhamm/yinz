use crate::ClientId;
use crate::PaneId;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use yinz_runtime::common_path::common_path_all;
use yinz_types::internal_ids::{PluginId, TerminalId};
use yinz_types::pane_size::{PaneGeom, Viewport};
use {
    yinz_session::session_serialization::extract_command_and_args,
    yinz_session::session_serialization::extract_edit_and_line_number,
    yinz_session::session_serialization::extract_plugin_and_config,
    yinz_types::data::LayoutMetadata,
    yinz_types::data::PaneMetadata,
    yinz_types::data::TabMetadata,
    yinz_types::input::command::{ResumableAgent, RunCommand},
    yinz_types::input::layout::Layout,
    yinz_types::input::layout::Run,
    yinz_types::input::layout::RunPlugin,
    yinz_types::input::layout::RunPluginOrAlias,
    yinz_types::input::layout::TiledPaneLayout,
    yinz_types::input::plugins::PluginAliases,
    yinz_types::session_manifest::GlobalLayoutManifest,
    yinz_types::session_manifest::PaneLayoutManifest,
    yinz_types::session_manifest::TabLayoutManifest,
};

#[derive(Default, Debug, Clone)]
pub struct SessionLayoutMetadata {
    default_layout: Box<Layout>,
    server_cwd: PathBuf,
    global_cwd: Option<PathBuf>,
    pub default_shell: Option<PathBuf>,
    pub default_editor: Option<PathBuf>,
    tabs: Vec<TabLayoutMetadata>,
    client_timezones: BTreeMap<ClientId, Option<String>>,
}

impl SessionLayoutMetadata {
    pub fn set_client_timezones(&mut self, timezones: BTreeMap<ClientId, Option<String>>) {
        self.client_timezones = timezones;
    }
    pub fn client_timezone(&self, client: ClientId) -> Option<String> {
        self.client_timezones.get(&client).cloned().flatten()
    }
    pub fn new(default_layout: Box<Layout>) -> Self {
        SessionLayoutMetadata {
            default_layout,
            ..Default::default()
        }
    }
    /// The saved global cwd comes from live terminals. Anchor explicit template
    /// paths to their startup base first, leaving unspecified paths inheritable.
    pub fn set_layout_dirs(&mut self, server_cwd: &Path, startup_cwd: Option<&Path>) {
        self.server_cwd = server_cwd.to_owned();
        let base = startup_cwd.map(|cwd| server_cwd.join(cwd));
        let base = base.as_deref().unwrap_or(server_cwd);
        let Some((tiled, floating)) = &mut self.default_layout.template else {
            return;
        };
        let tiled = tiled
            .warp_slots_mut()
            .into_iter()
            .map(|p| (&mut p.run, &mut p.pane_tabs));
        let floating = floating.iter_mut().map(|p| (&mut p.run, &mut p.pane_tabs));
        for (run, tabs) in tiled.chain(floating) {
            if let Some(run) = run {
                let cwd = match &*run {
                    Run::Plugin(plugin) => plugin.get_initial_cwd(),
                    other => other.get_cwd(),
                };
                if !run.is_remote() && cwd.is_some_and(|path| path.is_relative()) {
                    run.add_cwd(base);
                }
            }
            if let Some(tabs) = tabs {
                for tab in &mut tabs.tabs {
                    if tab
                        .initial_cwd
                        .as_ref()
                        .is_some_and(|path| path.is_relative())
                    {
                        tab.add_cwd(base);
                    }
                }
            }
        }
    }
    pub fn update_default_shell(&mut self, default_shell: PathBuf) {
        let shell = self.default_shell.get_or_insert(default_shell).as_path();
        for pane in self.tabs.iter_mut().flat_map(TabLayoutMetadata::panes_mut) {
            if let Some(Run::Command(command)) = &pane.run
                && Self::is_default_shell(Some(shell), command)
            {
                pane.run = None;
            }
        }
    }
    pub fn list_clients_metadata(&self) -> String {
        ClientMetadata::render_many(self.all_clients_metadata(), &self.default_editor)
    }
    pub fn all_clients_metadata(&self) -> BTreeMap<ClientId, ClientMetadata> {
        let mut clients_metadata: BTreeMap<ClientId, ClientMetadata> = BTreeMap::new();
        for tab in &self.tabs {
            let panes = if tab.hide_floating_panes {
                &tab.tiled_panes
            } else {
                &tab.floating_panes
            };
            for pane in panes {
                for focused_client in &pane.focused_clients {
                    clients_metadata.insert(
                        *focused_client,
                        ClientMetadata {
                            pane_id: pane.id,
                            command: pane.run.clone(),
                        },
                    );
                }
            }
        }
        clients_metadata
    }
    fn panes(&self) -> impl Iterator<Item = &PaneLayoutMetadata> {
        self.tabs.iter().flat_map(TabLayoutMetadata::panes)
    }

    pub fn is_dirty(&self) -> bool {
        let pane_count = self.panes().filter(|pane| !pane.is_transient_ui()).count();
        if pane_count != self.default_layout.pane_count() {
            return true;
        }
        self.panes().any(|pane| {
            !pane.metadata.is_empty()
                || pane
                    .pane_tabs
                    .as_ref()
                    .is_some_and(|group| group.tabs.iter().any(|slot| !slot.metadata.is_empty()))
                || match &pane.run {
                    Some(Run::Command(command)) => {
                        !Self::is_default_shell(self.default_shell.as_deref(), command)
                    },
                    Some(Run::EditFile(..)) => true,
                    _ => false,
                }
        })
    }

    // The host can see a launcher or wrapper. Replacing the command with that
    // process, a local shell or an editor would lose the target or resume data.
    fn preserve_command(command: &RunCommand) -> bool {
        !command.target.is_local() || command.resume_agent.is_some()
    }

    // `env` replaces itself with the agent, so the running process no longer shows a model,
    // effort or permission mode that its provider passes through the environment.
    fn keep_option_assignments(launched: &RunCommand, running: &mut RunCommand) {
        use yinz_types::agent::kind_from_program_and_args as kind;
        let assignments =
            yinz_agent_runtime::launch::option_assignments(&launched.command, &launched.args);
        if assignments.is_empty()
            || kind(&launched.command, &launched.args) != kind(&running.command, &running.args)
            || running
                .command
                .file_name()
                .is_some_and(|name| name == "env")
        {
            return;
        }
        let program = std::mem::replace(&mut running.command, "env".into());
        running
            .args
            .insert(0, program.to_string_lossy().into_owned());
        running.args.splice(0..0, assignments);
    }

    fn is_default_shell(default_shell: Option<&Path>, command: &RunCommand) -> bool {
        !Self::preserve_command(command)
            && default_shell == Some(command.command.as_path())
            && command.args.is_empty()
    }
}

impl SessionLayoutMetadata {
    pub fn add_tab(
        &mut self,
        name: String,
        is_focused: bool,
        hide_floating_panes: bool,
        user_named: bool,
        tiled_panes: Vec<PaneLayoutMetadata>,
        floating_panes: Vec<PaneLayoutMetadata>,
    ) {
        self.tabs.push(TabLayoutMetadata {
            name: Some(name),
            is_focused,
            hide_floating_panes,
            user_named,
            tab_group: None,
            group_focused: false,
            tiled_panes,
            floating_panes,
            free_area: None,
        })
    }
    /// The area that the tiled panes of the last tab leave free, if all of them are bars.
    pub fn set_last_tab_free_area(&mut self, free_area: Option<Viewport>) {
        if let Some(tab) = self.tabs.last_mut() {
            tab.free_area = free_area;
        }
    }
    pub fn set_last_tab_group(
        &mut self,
        group: Option<yinz_types::tab_bar::TabGroupInfo>,
        focused: bool,
    ) {
        if let Some(tab) = self.tabs.last_mut() {
            tab.tab_group = group;
            tab.group_focused = focused;
        }
    }
    pub fn all_terminal_ids(&self) -> Vec<TerminalId> {
        self.panes()
            .filter_map(|pane| match pane.id {
                PaneId::Terminal(id) => Some(id),
                PaneId::Plugin(_) => None,
            })
            .collect()
    }
    pub fn all_plugin_ids(&self) -> Vec<PluginId> {
        self.panes()
            .filter_map(|pane| match pane.id {
                PaneId::Plugin(id) => Some(id),
                PaneId::Terminal(_) => None,
            })
            .collect()
    }
    pub fn remove_plugin_from_layout(&mut self, plugin_id_to_remove: PluginId) {
        for tab in &mut self.tabs {
            // Filter tiled panes
            tab.tiled_panes.retain(|pane| {
                if let PaneId::Plugin(id) = pane.id {
                    id != plugin_id_to_remove
                } else {
                    true
                }
            });

            // Filter floating panes
            tab.floating_panes.retain(|pane| {
                if let PaneId::Plugin(id) = pane.id {
                    id != plugin_id_to_remove
                } else {
                    true
                }
            });
        }
    }
    pub fn update_terminal_commands(
        &mut self,
        mut terminal_ids_to_commands: HashMap<TerminalId, Vec<String>>,
    ) {
        for pane in self.tabs.iter_mut().flat_map(TabLayoutMetadata::panes_mut) {
            if matches!(&pane.run, Some(Run::Command(command)) if Self::preserve_command(command)) {
                continue;
            }
            if let PaneId::Terminal(id) = pane.id
                && let Some(command) = terminal_ids_to_commands.remove(&id)
            {
                let mut command_line = command.into_iter();
                if let Some(name) = command_line.next() {
                    let mut run = RunCommand::new(PathBuf::from(name));
                    run.args = command_line.collect();
                    if let Some(Run::Command(launched)) = &pane.run {
                        Self::keep_option_assignments(launched, &mut run);
                    }
                    pane.run = (!Self::is_default_shell(self.default_shell.as_deref(), &run))
                        .then_some(Run::Command(run));
                }
            }
        }
    }
    pub fn update_terminal_cwds(&mut self, mut terminal_ids_to_cwds: HashMap<TerminalId, PathBuf>) {
        // A global cwd in KDL also prefixes SSH panes. Local process discovery
        // has no directory for those panes, so keep local paths on their panes.
        fn remote_tile(tile: &TiledPaneLayout) -> bool {
            tile.run.as_ref().is_some_and(Run::is_remote) || tile.children.iter().any(remote_tile)
        }
        // A tab or swap template can contain the only SSH command in the session.
        // Saving a local prefix would also rewrite that command on the next load.
        let layout = &self.default_layout;
        let has_remote = self
            .panes()
            .any(|pane| pane.run.as_ref().is_some_and(Run::is_remote))
            || layout.template.as_ref().is_some_and(|(tile, floats)| {
                remote_tile(tile)
                    || floats
                        .iter()
                        .any(|pane| pane.run.as_ref().is_some_and(Run::is_remote))
            })
            || layout
                .swap_tiled_layouts
                .iter()
                .any(|(steps, _)| steps.values().any(remote_tile))
            || layout.swap_floating_layouts.iter().any(|(steps, _)| {
                steps
                    .values()
                    .flatten()
                    .any(|pane| pane.run.as_ref().is_some_and(Run::is_remote))
            });
        self.global_cwd = if has_remote {
            None
        } else {
            common_path_all(terminal_ids_to_cwds.values().map(|p| p.as_path()))
        };
        if let Some(common_path_between_cwds) = &self.global_cwd {
            terminal_ids_to_cwds.values_mut().for_each(|p| {
                if let Ok(stripped) = p.strip_prefix(common_path_between_cwds) {
                    *p = PathBuf::from(stripped)
                }
            });
        }
        for pane in self.tabs.iter_mut().flat_map(TabLayoutMetadata::panes_mut) {
            if let PaneId::Terminal(id) = pane.id
                && let Some(cwd) = terminal_ids_to_cwds.remove(&id)
            {
                pane.cwd = Some(cwd);
            }
        }
    }
    pub fn update_plugin_cmds(
        &mut self,
        mut plugin_ids_to_run_plugins: HashMap<PluginId, RunPlugin>,
    ) {
        for pane in self.tabs.iter_mut().flat_map(TabLayoutMetadata::panes_mut) {
            if let PaneId::Plugin(id) = pane.id
                && !pane.projected
                && let Some(run_plugin) = plugin_ids_to_run_plugins.remove(&id)
            {
                pane.run = Some(Run::Plugin(RunPluginOrAlias::RunPlugin(run_plugin)));
            }
        }
    }
    pub fn update_default_editor(&mut self, default_editor: &Option<PathBuf>) {
        self.default_editor = Some(crate::pty::default_editor_command(default_editor.clone()));
    }
    pub fn detect_editor_panes(&mut self) {
        let default_editor = match &self.default_editor {
            Some(e) => e.clone(),
            None => return,
        };
        let editor_binary_name = default_editor
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();

        let is_vim_family = |name: &str| matches!(name, "vim" | "nvim" | "emacs" | "nano" | "kak");
        let is_helix = |name: &str| matches!(name, "hx" | "helix");
        // Narrow vi/vim lineage used for cross-matching.
        // These are argument-compatible and commonly aliased to one another.
        let is_vi_vim = |name: &str| matches!(name, "vi" | "vim" | "nvim");

        let configured_is_vi_vim = is_vi_vim(&editor_binary_name);
        let configured_is_helix = is_helix(&editor_binary_name);

        let upgrade_pane = |pane: &mut PaneLayoutMetadata| {
            if let Some(Run::Command(run_command)) = &pane.run {
                if Self::preserve_command(run_command) {
                    return;
                }
                let command_binary_name = run_command
                    .command
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string();
                let is_editor = !editor_binary_name.is_empty()
                    && (command_binary_name == editor_binary_name
                        || run_command.command == default_editor
                        || (configured_is_vi_vim && is_vi_vim(&command_binary_name))
                        || (configured_is_helix && is_helix(&command_binary_name)));
                if !is_editor {
                    return;
                }

                let args = &run_command.args;
                let binary = &command_binary_name;

                // An option or a Vim startup instruction is not an editor filename.
                // Keep the command intact so restore does not open a spurious file.
                if args
                    .iter()
                    .any(|arg| arg.is_empty() || arg.starts_with('-'))
                    || ((is_vim_family(binary) || is_vi_vim(binary))
                        && args.last().is_some_and(|arg| arg.starts_with('+')))
                {
                    return;
                }
                let edit_file: Option<(PathBuf, Option<usize>)> = if is_vim_family(binary) {
                    match args.len() {
                        1 => args.first().map(|f| (PathBuf::from(f), None)),
                        2 => match (args.first(), args.get(1)) {
                            (Some(line_arg), Some(file)) => line_arg
                                .strip_prefix('+')
                                .and_then(|n| n.parse::<usize>().ok())
                                .map(|line| (PathBuf::from(file), Some(line))),
                            _ => None,
                        },
                        _ => None,
                    }
                } else if is_helix(binary) {
                    if args.len() == 1 {
                        args.first().map(|arg| {
                            if let Some(colon_pos) = arg.rfind(':') {
                                let file_part = &arg[..colon_pos];
                                if let Some(line) = arg
                                    .get(colon_pos + 1..)
                                    .and_then(|s| s.parse::<usize>().ok())
                                {
                                    return (PathBuf::from(file_part), Some(line));
                                }
                            }
                            (PathBuf::from(arg.as_str()), None)
                        })
                    } else {
                        None
                    }
                } else {
                    if args.len() == 1 {
                        args.first().map(|f| (PathBuf::from(f), None))
                    } else {
                        None
                    }
                };

                if let Some((file_path, line_number)) = edit_file {
                    pane.run = Some(Run::EditFile(file_path, line_number, None));
                }
            }
        };

        self.tabs
            .iter_mut()
            .flat_map(TabLayoutMetadata::panes_mut)
            .for_each(upgrade_pane);
    }
    pub fn update_plugin_aliases_in_default_layout(&mut self, plugin_aliases: &PluginAliases) {
        self.default_layout
            .populate_plugin_aliases_in_layout(plugin_aliases);
    }
    pub fn to_layout_metadata(&self) -> LayoutMetadata {
        // Get current timestamp for both creation and update time
        let current_time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs().to_string())
            .unwrap_or_default();

        // Convert all tabs
        let tabs = self.tabs.iter().map(|tab| tab.to_tab_metadata()).collect();

        LayoutMetadata {
            tabs,
            creation_time: current_time.clone(),
            update_time: current_time,
        }
    }
}

impl From<SessionLayoutMetadata> for GlobalLayoutManifest {
    fn from(mut val: SessionLayoutMetadata) -> Self {
        // Live plugins have already received the startup prefix. Any remaining
        // relative directory is relative to the server, not the saved terminals.
        for tab in &mut val.tabs {
            for pane in tab.tiled_panes.iter_mut().chain(&mut tab.floating_panes) {
                if let Some(Run::Plugin(plugin)) = &mut pane.run
                    && let Some(cwd) = plugin.get_initial_cwd()
                    && cwd.is_relative()
                {
                    plugin.add_initial_cwd(&val.server_cwd.join(cwd));
                }
            }
        }
        GlobalLayoutManifest {
            default_layout: val.default_layout,
            default_shell: val.default_shell,
            global_cwd: val.global_cwd,
            tabs: val
                .tabs
                .into_iter()
                .map(|t| (t.name.clone().unwrap_or_default(), t.into()))
                .collect(),
        }
    }
}

impl From<TabLayoutMetadata> for TabLayoutManifest {
    fn from(val: TabLayoutMetadata) -> Self {
        TabLayoutManifest {
            tiled_panes: val.tiled_panes.into_iter().map(|t| t.into()).collect(),
            floating_panes: val.floating_panes.into_iter().map(|t| t.into()).collect(),
            free_area: val.free_area,
            is_focused: val.is_focused,
            hide_floating_panes: val.hide_floating_panes,
            user_named: val.user_named,
            tab_group: val.tab_group,
            group_focused: val.group_focused,
        }
    }
}

impl TabLayoutMetadata {
    fn panes(&self) -> impl Iterator<Item = &PaneLayoutMetadata> {
        self.tiled_panes.iter().chain(&self.floating_panes)
    }

    fn panes_mut(&mut self) -> impl Iterator<Item = &mut PaneLayoutMetadata> {
        self.tiled_panes.iter_mut().chain(&mut self.floating_panes)
    }

    fn to_tab_metadata(&self) -> TabMetadata {
        let panes = self
            .panes()
            .map(PaneLayoutMetadata::to_pane_metadata)
            .collect();
        TabMetadata {
            panes,
            name: self.name.clone(),
        }
    }
}

impl From<PaneLayoutMetadata> for PaneLayoutManifest {
    fn from(val: PaneLayoutMetadata) -> Self {
        PaneLayoutManifest {
            pane_tabs: val.pane_tabs,
            geom: val.geom,
            run: val.run,
            cwd: val.cwd,
            is_borderless: val.is_borderless,
            exclude_from_sync: val.exclude_from_sync,
            title: val.title,
            is_focused: val.is_focused,
            pane_contents: val.pane_contents,
            metadata: val.metadata,
            default_fg: val.default_fg,
            default_bg: val.default_bg,
        }
    }
}

#[derive(Default, Debug, Clone)]
pub struct TabLayoutMetadata {
    name: Option<String>,
    tiled_panes: Vec<PaneLayoutMetadata>,
    floating_panes: Vec<PaneLayoutMetadata>,
    free_area: Option<Viewport>,
    is_focused: bool,
    hide_floating_panes: bool,
    user_named: bool,
    tab_group: Option<yinz_types::tab_bar::TabGroupInfo>,
    group_focused: bool,
}

#[derive(Debug, Clone)]
pub struct PaneLayoutMetadata {
    projected: bool,
    metadata: yinz_types::data::PaneMetadataMap,
    pub pane_tabs: Option<yinz_types::pane_tabs::PaneTabsLayout>,
    id: PaneId,
    geom: PaneGeom,
    run: Option<Run>,
    cwd: Option<PathBuf>,
    is_borderless: bool,
    exclude_from_sync: bool,
    title: Option<String>,
    is_focused: bool,
    pane_contents: Option<String>,
    focused_clients: Vec<ClientId>,
    default_fg: Option<String>,
    default_bg: Option<String>,
}

impl PaneLayoutMetadata {
    fn is_transient_ui(&self) -> bool {
        if let Some(Run::Plugin(plugin)) = &self.run {
            return matches!(
                plugin.location_string().as_str(),
                "yinz:session-manager" | "yinz:plugin-manager" | "yinz:configuration-manager"
            );
        }
        false
    }

    // Keep the source ID for extraction, but never refresh this run from the source guest.
    pub fn project_plugin(&mut self, plugin: RunPluginOrAlias) {
        self.projected = true;
        self.run = Some(Run::Plugin(plugin));
        self.title = None;
    }

    /// For a saved session: resume this pane's agent on restore only if it is running now.
    ///
    /// A restored pane's `run` still carries the record it was started from, which says nothing
    /// about whether that agent is still alive, so it goes first. A pane left without a record
    /// keeps the ordinary suspended-command restore, as does an agent with no session, which has
    /// no conversation to resume.
    pub fn with_resumable_agent(mut self, saved: Option<ResumableAgent>) -> Self {
        self = self.without_resume_agent();
        let saved = saved.filter(|saved| {
            let agent = &saved.agent;
            agent.state != yinz_types::agent::AgentState::Exited
                && agent
                    .session_id
                    .as_deref()
                    .is_some_and(|id| !id.trim().is_empty())
        });
        if let Some(saved) = saved {
            let mut command = match self.run.take() {
                Some(Run::Command(command)) => command,
                run => yinz_types::input::command::RunCommand {
                    cwd: run.and_then(|run| run.get_cwd()),
                    ..Default::default()
                },
            };
            if command.command.as_os_str().is_empty() {
                command.command = yinz_agent_runtime::launch::binary_for(&saved.agent.kind).into();
                // Otherwise the serializer would still omit the command just chosen.
                command.remote_default_shell = false;
            }
            command.resume_agent = Some(Box::new(saved));
            self.run = Some(Run::Command(command));
        }
        self
    }

    /// For anything but a saved session: a layout loaded while this pane is live would otherwise
    /// start a second copy of a conversation that is still running.
    pub fn without_resume_agent(mut self) -> Self {
        if let Some(Run::Command(command)) = self.run.as_mut() {
            command.resume_agent = None;
        }
        self
    }

    pub fn with_sync_exclusion(mut self, excluded: bool) -> Self {
        self.exclude_from_sync = excluded;
        self
    }

    pub fn with_pane_state(
        mut self,
        metadata: &yinz_types::data::PaneMetadataMap,
        tabs: Option<(&yinz_types::pane_tabs::PaneTabsInfo, Option<usize>)>,
        pending_tabs: Option<&yinz_types::pane_tabs::PaneTabsLayout>,
        live_metadata: impl Fn(PaneId) -> Option<yinz_types::data::PaneMetadataMap>,
    ) -> Self {
        // Terminal-backed groups are runtime-only; layout descriptors can only restore plugins.
        self.pane_tabs = match tabs {
            Some((tabs, blank_slot)) => tabs.layout_with_metadata(blank_slot, live_metadata),
            None => pending_tabs.cloned().and_then(|mut layout| {
                layout
                    .tabs
                    .get_mut(layout.active)?
                    .metadata
                    .clone_from(metadata);
                Some(layout)
            }),
        };
        if self.pane_tabs.is_none() {
            self.metadata.clone_from(metadata);
        }
        self
    }

    pub fn new(
        id: PaneId,
        geom: PaneGeom,
        is_borderless: bool,
        mut run: Option<Run>,
        title: Option<String>,
        is_focused: bool,
        pane_contents: Option<String>,
        focused_clients: Vec<ClientId>,
        default_fg: Option<String>,
        default_bg: Option<String>,
    ) -> Self {
        // Strictness belongs to the original launch. A restored pane may start elsewhere.
        if let Some(Run::Command(command)) = run.as_mut() {
            command.require_cwd = false;
        }
        PaneLayoutMetadata {
            projected: false,
            metadata: Default::default(),
            pane_tabs: None,
            id,
            geom,
            run,
            cwd: None,
            is_borderless,
            exclude_from_sync: false,
            title,
            is_focused,
            pane_contents,
            focused_clients,
            default_fg,
            default_bg,
        }
    }

    fn to_pane_metadata(&self) -> PaneMetadata {
        // Try to extract a meaningful name from the pane
        // Priority: explicit title > command name > file name > plugin location
        let name = self.title.clone().or_else(|| {
            self.run.as_ref().and_then(|run| match run {
                Run::Command(cmd) => Some(cmd.command.display().to_string()),
                Run::EditFile(path, _, _) => {
                    path.file_name().map(|n| n.to_string_lossy().to_string())
                },
                Run::Plugin(plugin) => Some(plugin.location_string()),
                Run::Cwd(_) => None,
            })
        });

        let is_plugin = matches!(self.id, PaneId::Plugin(_));

        // Detect if this is a builtin plugin
        let is_builtin_plugin = self
            .run
            .as_ref()
            .map(|run| match run {
                Run::Plugin(plugin) => plugin.is_builtin_plugin(),
                _ => false,
            })
            .unwrap_or(false);

        PaneMetadata {
            name,
            is_plugin,
            is_builtin_plugin,
        }
    }
}

pub struct ClientMetadata {
    pane_id: PaneId,
    command: Option<Run>,
}
impl ClientMetadata {
    pub fn stringify_pane_id(&self) -> String {
        match self.pane_id {
            PaneId::Terminal(terminal_id) => format!("terminal_{}", terminal_id),
            PaneId::Plugin(plugin_id) => format!("plugin_{}", plugin_id),
        }
    }
    pub fn stringify_command(&self, editor: &Option<PathBuf>) -> String {
        let stringified = match &self.command {
            Some(Run::Command(..)) => {
                let (command, args) = extract_command_and_args(&self.command);
                command.map(|c| format!("{} {}", c, args.join(" ")))
            },
            Some(Run::EditFile(..)) => {
                let (file_to_edit, _line_number) = extract_edit_and_line_number(&self.command);
                editor.as_ref().and_then(|editor| {
                    file_to_edit
                        .map(|file_to_edit| format!("{} {}", editor.display(), file_to_edit))
                })
            },
            Some(Run::Plugin(..)) => {
                let (plugin, _plugin_config) = extract_plugin_and_config(&self.command);
                plugin.map(|p| p.to_string())
            },
            _ => None,
        };
        stringified.unwrap_or("N/A".to_owned())
    }
    pub fn get_pane_id(&self) -> PaneId {
        self.pane_id
    }
    pub fn render_many(
        clients_metadata: BTreeMap<ClientId, ClientMetadata>,
        default_editor: &Option<PathBuf>,
    ) -> String {
        let mut lines = vec![Self::render_row(
            "CLIENT_ID",
            "YINZ_PANE_ID",
            "RUNNING_COMMAND",
        )];
        for (client_id, client_metadata) in clients_metadata.iter() {
            lines.push(Self::render_row(
                client_id,
                client_metadata.stringify_pane_id(),
                client_metadata.stringify_command(default_editor),
            ));
        }
        lines.join("\n")
    }
    /// One line of `yinz action list-clients`. The header goes through here too,
    /// so it and the rows share one set of column widths: CLIENT_ID 10 (a u32 id), YINZ_PANE_ID
    /// 14 (room for `terminal_12345`, wider than its 12-character name), and
    /// RUNNING_COMMAND 15.
    fn render_row(
        client_id: impl fmt::Display,
        pane_id: impl fmt::Display,
        running_command: impl fmt::Display,
    ) -> String {
        const CLIENT_ID_WIDTH: usize = 10;
        const PANE_ID_WIDTH: usize = 14;
        const RUNNING_COMMAND_WIDTH: usize = 15;
        format!(
            "{client_id: <CLIENT_ID_WIDTH$} {pane_id: <PANE_ID_WIDTH$} \
             {running_command: <RUNNING_COMMAND_WIDTH$}"
        )
    }
}

#[cfg(test)]
#[path = "unit/session_layout_metadata.rs"]
mod pane_tabs_tests;

#[cfg(test)]
#[path = "unit/session_layout_metadata_inline_tests.rs"]
mod tests;
