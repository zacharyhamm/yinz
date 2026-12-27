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
                if cwd.is_some_and(|path| path.is_relative()) {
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
        if self.default_shell.is_none() {
            self.default_shell = Some(default_shell);
        }
        for tab in self.tabs.iter_mut() {
            for tiled_pane in tab.tiled_panes.iter_mut() {
                if let Some(Run::Command(run_command)) = tiled_pane.run.as_mut()
                    && !run_command.target.is_bubblewrap()
                    && run_command.resume_agent.is_none()
                    && Self::is_default_shell(
                        self.default_shell.as_ref(),
                        &run_command.command.display().to_string(),
                        &run_command.args,
                    )
                {
                    tiled_pane.run = None;
                }
            }
            for floating_pane in tab.floating_panes.iter_mut() {
                if let Some(Run::Command(run_command)) = floating_pane.run.as_mut()
                    && !run_command.target.is_bubblewrap()
                    && run_command.resume_agent.is_none()
                    && Self::is_default_shell(
                        self.default_shell.as_ref(),
                        &run_command.command.display().to_string(),
                        &run_command.args,
                    )
                {
                    floating_pane.run = None;
                }
            }
        }
    }
    pub fn list_clients_metadata(&self) -> String {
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
        ClientMetadata::render_many(clients_metadata, &self.default_editor)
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
    pub fn is_dirty(&self) -> bool {
        // here we check to see if the serialized layout would be different than the base one, and
        // thus is "dirty". A layout is considered dirty if one of the following is true:
        // 1. The current number of panes is different than the number of panes in the base layout
        //    (meaning a pane was opened or closed)
        // 2. A pane carries shared metadata
        // 3. One or more terminal panes are running a command that is not the default shell
        let base_layout_pane_count = self.default_layout.pane_count();
        let current_pane_count = self.pane_count();
        if current_pane_count != base_layout_pane_count {
            return true;
        }
        for tab in &self.tabs {
            if tab
                .tiled_panes
                .iter()
                .chain(&tab.floating_panes)
                .any(|pane| {
                    !pane.metadata.is_empty()
                        || pane.pane_tabs.as_ref().is_some_and(|group| {
                            group.tabs.iter().any(|slot| !slot.metadata.is_empty())
                        })
                })
            {
                return true;
            }
            for tiled_pane in &tab.tiled_panes {
                match tiled_pane.run.as_ref() {
                    Some(Run::Command(run_command)) => {
                        if run_command.resume_agent.is_some()
                            || !Self::is_default_shell(
                                self.default_shell.as_ref(),
                                &run_command.command.display().to_string(),
                                &run_command.args,
                            )
                        {
                            return true;
                        }
                    },
                    Some(Run::EditFile(_, _, _)) => return true,
                    _ => {},
                }
            }
            for floating_pane in &tab.floating_panes {
                match floating_pane.run.as_ref() {
                    Some(Run::Command(run_command)) => {
                        if run_command.resume_agent.is_some()
                            || !Self::is_default_shell(
                                self.default_shell.as_ref(),
                                &run_command.command.display().to_string(),
                                &run_command.args,
                            )
                        {
                            return true;
                        }
                    },
                    Some(Run::EditFile(_, _, _)) => return true,
                    _ => {},
                }
            }
        }
        false
    }
    fn pane_count(&self) -> usize {
        let mut pane_count = 0;
        for tab in &self.tabs {
            for tiled_pane in &tab.tiled_panes {
                if !self.should_exclude_from_count(tiled_pane) {
                    pane_count += 1;
                }
            }
            for floating_pane in &tab.floating_panes {
                if !self.should_exclude_from_count(floating_pane) {
                    pane_count += 1;
                }
            }
        }
        pane_count
    }
    fn should_exclude_from_count(&self, pane: &PaneLayoutMetadata) -> bool {
        if let Some(Run::Plugin(run_plugin)) = &pane.run {
            let location_string = run_plugin.location_string();
            if location_string == "yinz:session-manager" {
                return true;
            }
            if location_string == "yinz:plugin-manager" {
                return true;
            }
            if location_string == "yinz:configuration-manager" {
                return true;
            }
        }
        false
    }
    fn is_default_shell(
        default_shell: Option<&PathBuf>,
        command_name: &str,
        args: &[String],
    ) -> bool {
        default_shell
            .as_ref()
            .map(|c| c.display().to_string())
            .as_deref()
            == Some(command_name)
            && args.is_empty()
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
        let mut terminal_ids = vec![];
        for tab in &self.tabs {
            for pane_layout_metadata in &tab.tiled_panes {
                if let PaneId::Terminal(id) = pane_layout_metadata.id {
                    terminal_ids.push(id);
                }
            }
            for pane_layout_metadata in &tab.floating_panes {
                if let PaneId::Terminal(id) = pane_layout_metadata.id {
                    terminal_ids.push(id);
                }
            }
        }
        terminal_ids
    }
    pub fn all_plugin_ids(&self) -> Vec<PluginId> {
        let mut plugin_ids = vec![];
        for tab in &self.tabs {
            for pane_layout_metadata in &tab.tiled_panes {
                if let PaneId::Plugin(id) = pane_layout_metadata.id {
                    plugin_ids.push(id);
                }
            }
            for pane_layout_metadata in &tab.floating_panes {
                if let PaneId::Plugin(id) = pane_layout_metadata.id {
                    plugin_ids.push(id);
                }
            }
        }
        plugin_ids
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
        let mut update_cmd_in_pane_metadata = |pane_layout_metadata: &mut PaneLayoutMetadata| {
            // Process discovery sees the host launcher, not the command to resurrect.
            if matches!(&pane_layout_metadata.run, Some(Run::Command(command)) if command.target.is_bubblewrap() || command.resume_agent.is_some())
            {
                return;
            }
            if let PaneId::Terminal(id) = pane_layout_metadata.id
                && let Some(command) = terminal_ids_to_commands.remove(&id)
            {
                let mut command_line = command.iter();
                if let Some(command_name) = command_line.next() {
                    let args: Vec<String> = command_line.map(|c| c.to_owned()).collect();
                    if Self::is_default_shell(self.default_shell.as_ref(), command_name, &args) {
                        pane_layout_metadata.run = None;
                    } else {
                        let mut run_command = RunCommand::new(PathBuf::from(command_name));
                        run_command.args = args;
                        pane_layout_metadata.run = Some(Run::Command(run_command));
                    }
                }
            }
        };
        for tab in self.tabs.iter_mut() {
            for pane_layout_metadata in tab.tiled_panes.iter_mut() {
                update_cmd_in_pane_metadata(pane_layout_metadata);
            }
            for pane_layout_metadata in tab.floating_panes.iter_mut() {
                update_cmd_in_pane_metadata(pane_layout_metadata);
            }
        }
    }
    pub fn update_terminal_cwds(&mut self, mut terminal_ids_to_cwds: HashMap<TerminalId, PathBuf>) {
        if let Some(common_path_between_cwds) =
            common_path_all(terminal_ids_to_cwds.values().map(|p| p.as_path()))
        {
            terminal_ids_to_cwds.values_mut().for_each(|p| {
                if let Ok(stripped) = p.strip_prefix(&common_path_between_cwds) {
                    *p = PathBuf::from(stripped)
                }
            });
            self.global_cwd = Some(common_path_between_cwds);
        }
        let mut update_cwd_in_pane_metadata = |pane_layout_metadata: &mut PaneLayoutMetadata| {
            if let PaneId::Terminal(id) = pane_layout_metadata.id
                && let Some(cwd) = terminal_ids_to_cwds.remove(&id)
            {
                pane_layout_metadata.cwd = Some(cwd);
            }
        };
        for tab in self.tabs.iter_mut() {
            for pane_layout_metadata in tab.tiled_panes.iter_mut() {
                update_cwd_in_pane_metadata(pane_layout_metadata);
            }
            for pane_layout_metadata in tab.floating_panes.iter_mut() {
                update_cwd_in_pane_metadata(pane_layout_metadata);
            }
        }
    }
    pub fn update_plugin_cmds(
        &mut self,
        mut plugin_ids_to_run_plugins: HashMap<PluginId, RunPlugin>,
    ) {
        let mut update_cmd_in_pane_metadata = |pane_layout_metadata: &mut PaneLayoutMetadata| {
            if let PaneId::Plugin(id) = pane_layout_metadata.id
                && !pane_layout_metadata.projected
                && let Some(run_plugin) = plugin_ids_to_run_plugins.remove(&id)
            {
                pane_layout_metadata.run =
                    Some(Run::Plugin(RunPluginOrAlias::RunPlugin(run_plugin)));
            }
        };
        for tab in self.tabs.iter_mut() {
            for pane_layout_metadata in tab.tiled_panes.iter_mut() {
                update_cmd_in_pane_metadata(pane_layout_metadata);
            }
            for pane_layout_metadata in tab.floating_panes.iter_mut() {
                update_cmd_in_pane_metadata(pane_layout_metadata);
            }
        }
    }
    pub fn update_default_editor(&mut self, default_editor: &Option<PathBuf>) {
        let default_editor = default_editor.clone().unwrap_or_else(|| {
            PathBuf::from(
                std::env::var("EDITOR")
                    .unwrap_or_else(|_| std::env::var("VISUAL").unwrap_or_else(|_| "vi".into())),
            )
        });
        self.default_editor = Some(default_editor);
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
                if run_command.target.is_bubblewrap() {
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

                let edit_file: Option<(PathBuf, Option<usize>)> = if is_vim_family(binary) {
                    match args.len() {
                        1 => args
                            .first()
                            .filter(|f| !f.starts_with('-'))
                            .map(|f| (PathBuf::from(f), None)),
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
                        args.first()
                            .filter(|f| !f.starts_with('-'))
                            .map(|f| (PathBuf::from(f), None))
                    } else {
                        None
                    }
                };

                if let Some((file_path, line_number)) = edit_file {
                    pane.run = Some(Run::EditFile(file_path, line_number, None));
                }
            }
        };

        for tab in self.tabs.iter_mut() {
            for pane in tab.tiled_panes.iter_mut() {
                upgrade_pane(pane);
            }
            for pane in tab.floating_panes.iter_mut() {
                upgrade_pane(pane);
            }
        }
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
    fn to_tab_metadata(&self) -> TabMetadata {
        let mut panes = Vec::new();

        // Extract pane metadata from tiled panes
        for pane in &self.tiled_panes {
            panes.push(pane.to_pane_metadata());
        }

        // Extract pane metadata from floating panes
        for pane in &self.floating_panes {
            panes.push(pane.to_pane_metadata());
        }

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
