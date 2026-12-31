use yinz_types::command::PaneTarget;
use yinz_types::geometry::{PercentOrFixed, SplitDirection, SplitSize};
use yinz_types::input::layout::RunPluginOrAlias;
use yinz_types::internal_ids::TabPosition;
use {
    crate::config::{ConfigError, ConfigRead},
    yinz_types::input::command::RunCommand,
    yinz_types::input::layout::FloatingPaneLayout,
    yinz_types::input::layout::Layout,
    yinz_types::input::layout::LayoutConstraint,
    yinz_types::input::layout::PluginUserConfiguration,
    yinz_types::input::layout::Run,
    yinz_types::input::layout::SwapFloatingLayout,
    yinz_types::input::layout::SwapTiledLayout,
    yinz_types::input::layout::TiledPaneLayout,
};

use kdl::*;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::str::FromStr;

use crate::{
    kdl_child_with_name, kdl_children_nodes, kdl_first_entry_as_bool, kdl_first_entry_as_i64,
    kdl_first_entry_as_string, kdl_get_bool_property_or_child_value,
    kdl_get_bool_property_or_child_value_with_error, kdl_get_child,
    kdl_get_int_property_or_child_value, kdl_get_property_or_child,
    kdl_get_string_property_or_child_value, kdl_get_string_property_or_child_value_with_error,
    kdl_name, kdl_parsing_error, kdl_property_names, kdl_property_or_child_value_node,
    kdl_string_arguments,
};

use std::path::PathBuf;
use std::vec::Vec;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneOrFloatingPane {
    Pane(TiledPaneLayout),
    FloatingPane(FloatingPaneLayout),
    Either(TiledPaneLayout),
}

/// Where a `pane_template` consumer writes its `children` node.
struct ConsumerChildrenNode {
    /// How many of the consumer's own panes precede the node.
    index: usize,
    /// How many panes of its own the consumer has. They are wrapped in one pane, which takes the
    /// place of the template's `children` node.
    pane_count: usize,
}

impl ConsumerChildrenNode {
    /// The same place counted in the template's panes, once the consumer's panes are among
    /// them. `None` when it lies deeper in the template or among the consumer's own panes: the
    /// pane that holds it then records it.
    ///
    /// `stacked` tells whether the template's panes end up in a stack, where only the expanded
    /// member has room for panes of its own.
    fn index_in_template(
        &self,
        template: &TiledPaneLayout,
        template_slot: Option<usize>,
        stacked: bool,
    ) -> Option<usize> {
        let members = &template.children;
        let Some(slot) = template_slot else {
            if self.pane_count > 0 {
                return None;
            }
            // A template without a `children` node takes its consumer's.
            let Some(holder) = members
                .iter()
                .position(|member| member.children_block_count() > 0)
            else {
                return Some(0);
            };
            return (stacked && !is_expanded_member(members, holder)).then_some(holder + 1);
        };
        if stacked
            && let Some(own_panes) = members.get(slot).filter(|_| self.pane_count > 0)
            // The consumer's panes are a stack as well, so new panes join it. Next to it, they
            // would be members of a stack in which none can be expanded.
            && (own_panes.children_split_direction == SplitDirection::Horizontal
                // New panes after the last member would expand in its place.
                || self.index > 0 && !own_panes.is_expanded_in_stack)
        {
            return None;
        }
        match self.index {
            // With panes, a `children` node written first goes before them.
            0 => Some(slot),
            index if index == self.pane_count => Some(slot + 1),
            _ => None,
        }
    }
}

/// Whether `index` is the expanded one of a stack's `members`: the first that is marked so, or
/// else the last.
fn is_expanded_member(members: &[TiledPaneLayout], index: usize) -> bool {
    let marked = members
        .iter()
        .position(|member| member.is_expanded_in_stack);
    marked.map_or(index + 1 == members.len(), |marked| marked == index)
}

pub struct KdlLayoutParser<'a> {
    global_cwd: Option<PathBuf>,
    raw_layout: &'a str,
    tab_templates: HashMap<String, (TiledPaneLayout, Vec<FloatingPaneLayout>, KdlNode)>,
    pane_templates: HashMap<String, (PaneOrFloatingPane, KdlNode)>,
    default_tab_template: Option<(TiledPaneLayout, Vec<FloatingPaneLayout>, KdlNode)>,
    new_tab_template: Option<(TiledPaneLayout, Vec<FloatingPaneLayout>)>,
    file_name: Option<PathBuf>,
    mode: ConfigRead,
}

impl<'a> KdlLayoutParser<'a> {
    pub fn new(
        raw_layout: &'a str,
        global_cwd: Option<PathBuf>,
        file_name: Option<String>,
        mode: ConfigRead,
    ) -> Self {
        KdlLayoutParser {
            raw_layout,
            tab_templates: HashMap::new(),
            pane_templates: HashMap::new(),
            default_tab_template: None,
            new_tab_template: None,
            global_cwd,
            file_name: file_name.map(PathBuf::from),
            mode,
        }
    }
    fn read_pane_contents(
        &self,
        contents_file: Option<&str>,
    ) -> Result<Option<String>, ConfigError> {
        let Some(path) = self
            .file_name
            .as_deref()
            .and_then(|file| file.parent())
            .zip(contents_file)
            .map(|(parent, file)| parent.join(file))
        else {
            return Ok(None);
        };
        self.mode.optional_layout_text(&path)
    }

    fn is_a_reserved_word(&self, word: &str) -> bool {
        // note that it's important that none of these words happens to also be a config property,
        // otherwise they might collide
        word == "pane"
            || word == "layout"
            || word == "pane_template"
            || word == "tab_template"
            || word == "default_tab_template"
            || word == "new_tab_template"
            || word == "command"
            || word == "edit"
            || word == "line_number"
            || word == "plugin"
            || word == "children"
            || word == "tab"
            || word == "args"
            || word == "close_on_exit"
            || word == "start_suspended"
            || word == "borderless"
            || word == "focus"
            || word == "hidden"
            || word == "edge"
            || word == "name"
            || word == "size"
            || word == "cwd"
            || word == "split_direction"
            || word == "swap_tiled_layout"
            || word == "swap_floating_layout"
            || word == "hide_floating_panes"
            || word == "contents_file"
            || word == "bubblewrap"
    }
    fn is_a_valid_pane_property(&self, property_name: &str) -> bool {
        property_name == "tabbed"
            || property_name == "selected"
            || property_name == "borderless"
            || property_name == "focus"
            || property_name == "name"
            || property_name == "size"
            || property_name == "plugin"
            || property_name == "command"
            || property_name == "edit"
            || property_name == "line_number"
            || property_name == "cwd"
            || property_name == "args"
            || property_name == "close_on_exit"
            || property_name == "start_suspended"
            || property_name == "split_direction"
            || property_name == "pane"
            || property_name == "children"
            || property_name == "stacked"
            || property_name == "expanded"
            || property_name == "exclude_from_sync"
            || property_name == "contents_file"
            || property_name == "metadata"
            || property_name == "default_fg"
            || property_name == "default_bg"
            || property_name == "agent"
            || property_name == "bubblewrap"
            || property_name == "ssh"
    }
    fn is_a_valid_floating_pane_property(&self, property_name: &str) -> bool {
        if property_name == "pane" {
            return true;
        }
        property_name == "tabbed"
            || property_name == "selected"
            || property_name == "borderless"
            || property_name == "focus"
            || property_name == "name"
            || property_name == "plugin"
            || property_name == "command"
            || property_name == "edit"
            || property_name == "line_number"
            || property_name == "cwd"
            || property_name == "args"
            || property_name == "close_on_exit"
            || property_name == "start_suspended"
            || property_name == "x"
            || property_name == "y"
            || property_name == "width"
            || property_name == "height"
            || property_name == "pinned"
            || property_name == "exclude_from_sync"
            || property_name == "contents_file"
            || property_name == "metadata"
            || property_name == "default_fg"
            || property_name == "default_bg"
            || property_name == "agent"
            || property_name == "bubblewrap"
            || property_name == "ssh"
    }
    fn is_a_valid_tab_property(&self, property_name: &str) -> bool {
        property_name == "focus"
            || property_name == "name"
            || property_name == "split_direction"
            || property_name == "cwd"
            || property_name == "floating_panes"
            || property_name == "children"
            || property_name == "max_panes"
            || property_name == "min_panes"
            || property_name == "exact_panes"
            || property_name == "hide_floating_panes"
            || property_name == "user_named"
            || property_name == "group_id"
            || property_name == "group_name"
            || property_name == "group_focused"
    }
    pub fn is_a_reserved_plugin_property(property_name: &str) -> bool {
        matches!(
            property_name,
            "repo" | "entrypoint" | "branch" | "tag" | "commit"
        ) || property_name == "location"
            || property_name == "_allow_exec_host_cmd"
            || property_name == "path"
    }
    fn assert_legal_node_name(&self, name: &str, kdl_node: &KdlNode) -> Result<(), ConfigError> {
        if name.contains(char::is_whitespace) {
            Err(ConfigError::new_layout_kdl_error(
                format!("Node names ({}) cannot contain whitespace.", name),
                kdl_node.span().offset(),
                kdl_node.span().len(),
            ))
        } else if self.is_a_reserved_word(name) {
            Err(ConfigError::new_layout_kdl_error(
                format!("Node name '{}' is a reserved word.", name),
                kdl_node.span().offset(),
                kdl_node.span().len(),
            ))
        } else {
            Ok(())
        }
    }
    fn assert_legal_template_name(
        &self,
        name: &str,
        kdl_node: &KdlNode,
    ) -> Result<(), ConfigError> {
        if name.is_empty() {
            Err(ConfigError::new_layout_kdl_error(
                "Template names cannot be empty".to_string(),
                kdl_node.span().offset(),
                kdl_node.span().len(),
            ))
        } else if name.contains(')') || name.contains('(') {
            Err(ConfigError::new_layout_kdl_error(
                "Template names cannot contain parantheses".to_string(),
                kdl_node.span().offset(),
                kdl_node.span().len(),
            ))
        } else if name
            .chars()
            .next()
            .map(|first_char| first_char.is_numeric())
            .unwrap_or(false)
        {
            Err(ConfigError::new_layout_kdl_error(
                "Template names cannot start with numbers".to_string(),
                kdl_node.span().offset(),
                kdl_node.span().len(),
            ))
        } else {
            Ok(())
        }
    }
    fn assert_no_grandchildren_in_stack(
        &self,
        children: &[KdlNode],
        is_part_of_stack: bool,
    ) -> Result<(), ConfigError> {
        if is_part_of_stack {
            for child in children {
                if kdl_name!(child) == "pane" || self.pane_templates.get(kdl_name!(child)).is_some()
                {
                    return Err(ConfigError::new_layout_kdl_error(
                        "Stacked panes cannot have children".to_string(),
                        child.span().offset(),
                        child.span().len(),
                    ));
                }
            }
        }
        Ok(())
    }
    fn parse_split_size(&self, kdl_node: &KdlNode) -> Result<Option<SplitSize>, ConfigError> {
        if let Some(size) = kdl_get_string_property_or_child_value!(kdl_node, "size") {
            match SplitSize::from_str(size) {
                Ok(size) => Ok(Some(size)),
                Err(_e) => Err(kdl_parsing_error!(
                    "size should be a fixed number (eg. 1) or a quoted percent (eg. \"50%\")"
                        .to_string(),
                    kdl_node
                )),
            }
        } else if let Some(size) = kdl_get_int_property_or_child_value!(kdl_node, "size") {
            if size <= 0 {
                return Err(kdl_parsing_error!(
                    "size should be greater than 0".to_string(),
                    kdl_node
                ));
            }
            Ok(Some(SplitSize::Fixed(usize::try_from(size).map_err(
                |_| kdl_parsing_error!("size is out of range".to_owned(), kdl_node),
            )?)))
        } else if let Some(node) = kdl_property_or_child_value_node!(kdl_node, "size") {
            Err(kdl_parsing_error!(
                "size should be a fixed number (eg. 1) or a quoted percent (eg. \"50%\")"
                    .to_string(),
                node
            ))
        } else if let Some(node) = kdl_child_with_name!(kdl_node, "size") {
            Err(kdl_parsing_error!(
                "size cannot be bare, it should have a value (eg. 'size 1', or 'size \"50%\"')"
                    .to_string(),
                node
            ))
        } else {
            Ok(None)
        }
    }
    fn parse_percent_or_fixed(
        &self,
        kdl_node: &KdlNode,
        value_name: &str,
        can_be_zero: bool,
    ) -> Result<Option<PercentOrFixed>, ConfigError> {
        if let Some(size) = kdl_get_string_property_or_child_value!(kdl_node, value_name) {
            match PercentOrFixed::from_str(size) {
                Ok(size) => {
                    if !can_be_zero && size.is_zero() {
                        Err(kdl_parsing_error!(
                            format!("{} should be greater than 0", value_name),
                            kdl_node
                        ))
                    } else {
                        Ok(Some(size))
                    }
                },
                Err(_e) => Err(kdl_parsing_error!(
                    format!(
                        "{} should be a fixed number (eg. 1) or a quoted percent (eg. \"50%\")",
                        value_name
                    ),
                    kdl_node
                )),
            }
        } else if let Some(size) = kdl_get_int_property_or_child_value!(kdl_node, value_name) {
            if size < 0 || (size == 0 && !can_be_zero) {
                return Err(kdl_parsing_error!(
                    format!("{} should be greater than 0", value_name),
                    kdl_node
                ));
            }
            Ok(Some(PercentOrFixed::Fixed(usize::try_from(size).map_err(
                |_| kdl_parsing_error!(format!("{value_name} is out of range"), kdl_node),
            )?)))
        } else if let Some(node) = kdl_property_or_child_value_node!(kdl_node, value_name) {
            Err(kdl_parsing_error!(
                format!(
                    "{} should be a fixed number (eg. 1) or a quoted percent (eg. \"50%\")",
                    value_name
                ),
                node
            ))
        } else if let Some(node) = kdl_child_with_name!(kdl_node, value_name) {
            Err(kdl_parsing_error!(
                format!(
                    "{} cannot be bare, it should have a value (eg. 'size 1', or 'size \"50%\"')",
                    value_name
                ),
                node
            ))
        } else {
            Ok(None)
        }
    }
    fn parse_plugin_block(&self, plugin_block: &KdlNode) -> Result<Option<Run>, ConfigError> {
        let _allow_exec_host_cmd =
            kdl_get_bool_property_or_child_value_with_error!(plugin_block, "_allow_exec_host_cmd")
                .unwrap_or(false);
        let string_url =
            kdl_get_string_property_or_child_value_with_error!(plugin_block, "location").ok_or(
                ConfigError::new_layout_kdl_error(
                    "Plugins must have a location".into(),
                    plugin_block.span().offset(),
                    plugin_block.span().len(),
                ),
            )?;
        let url_node = kdl_get_property_or_child!(plugin_block, "location").ok_or(
            ConfigError::new_layout_kdl_error(
                "Plugins must have a location".into(),
                plugin_block.span().offset(),
                plugin_block.span().len(),
            ),
        )?;
        let configuration = KdlLayoutParser::parse_plugin_user_configuration(plugin_block)?;
        let initial_cwd =
            kdl_get_string_property_or_child_value!(&plugin_block, "cwd").map(PathBuf::from);
        let cwd = self.cwd_prefix(initial_cwd.as_ref())?;
        let run_plugin_or_alias = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
            string_url,
            &Some(configuration.inner().clone()),
            None,
            cwd,
        )
        .map_err(|e| {
            ConfigError::new_kdl_error(
                format!("Failed to parse plugin: {}", e),
                url_node.span().offset(),
                url_node.span().len(),
            )
        })?
        // The resolved directory above locates the manifest. Keep the launch
        // directory relative until the enclosing tab and layout add their cwd.
        .with_initial_cwd(initial_cwd);
        Ok(Some(Run::Plugin(run_plugin_or_alias)))
    }
    pub fn parse_plugin_user_configuration(
        plugin_block: &KdlNode,
    ) -> Result<PluginUserConfiguration, ConfigError> {
        let mut configuration = BTreeMap::new();
        for user_configuration_entry in plugin_block.entries() {
            let name = user_configuration_entry.name();
            let value = user_configuration_entry.value();
            if let Some(name) = name {
                let name = name.to_string();
                if KdlLayoutParser::is_a_reserved_plugin_property(&name) {
                    continue;
                }
                configuration.insert(name, value.to_string());
            }
            // we ignore "bare" (eg. `plugin i_am_a_bare_true_argument { arg_one 1; }`) entries
            // to prevent diverging behaviour with the keybindings config
        }
        if let Some(user_config) = kdl_children_nodes!(plugin_block) {
            for user_configuration_entry in user_config {
                let config_entry_name = kdl_name!(user_configuration_entry);
                if KdlLayoutParser::is_a_reserved_plugin_property(config_entry_name) {
                    continue;
                }
                let config_entry_str_value =
                    kdl_first_entry_as_string!(user_configuration_entry).map(|s| s.to_string());
                let config_entry_int_value =
                    kdl_first_entry_as_i64!(user_configuration_entry).map(|s| s.to_string());
                let config_entry_bool_value =
                    kdl_first_entry_as_bool!(user_configuration_entry).map(|s| s.to_string());
                let config_entry_children = user_configuration_entry
                    .children()
                    .map(|s| s.to_string().trim().to_string());
                let config_entry_value = config_entry_str_value
                    .or(config_entry_int_value)
                    .or(config_entry_bool_value)
                    .or(config_entry_children)
                    .ok_or(ConfigError::new_kdl_error(
                        format!(
                            "Failed to parse plugin block configuration: {:?}",
                            user_configuration_entry
                        ),
                        plugin_block.span().offset(),
                        plugin_block.span().len(),
                    ))?;
                configuration.insert(config_entry_name.into(), config_entry_value);
            }
        }
        Ok(PluginUserConfiguration::new(configuration))
    }
    fn parse_args(&self, pane_node: &KdlNode) -> Result<Option<Vec<String>>, ConfigError> {
        if let Some(property) = pane_node.get("args") {
            return Err(kdl_parsing_error!(
                r#"Use a child block for command arguments, e.g. { args "-h" "-v"; }"#.into(),
                property
            ));
        }
        let mut args = pane_node
            .children()
            .into_iter()
            .flat_map(|doc| doc.nodes())
            .filter(|child| kdl_name!(child) == "args");
        match args.next() {
            Some(kdl_args) => {
                if let Some(duplicate) = args.next() {
                    return Err(kdl_parsing_error!(
                        "Put all arguments in a single args node".into(),
                        duplicate
                    ));
                }
                if kdl_args.children().is_some()
                    || kdl_args
                        .entries()
                        .iter()
                        .any(|entry| entry.name().is_some())
                {
                    return Err(kdl_parsing_error!(
                        "args requires positional strings".into(),
                        kdl_args
                    ));
                }
                if kdl_args.entries().is_empty() {
                    return Err(kdl_parsing_error!("args cannot be empty and should contain one or more command arguments (eg. args \"-h\" \"-v\")".to_string(), kdl_args));
                }
                Ok(Some(
                    kdl_string_arguments!(kdl_args)
                        .iter()
                        .map(|s| String::from(*s))
                        .collect(),
                ))
            },
            None => Ok(None),
        }
    }
    fn cwd_prefix(&self, tab_cwd: Option<&PathBuf>) -> Result<Option<PathBuf>, ConfigError> {
        Ok(match (&self.global_cwd, tab_cwd) {
            (Some(global_cwd), Some(tab_cwd)) => Some(global_cwd.join(tab_cwd)),
            (None, Some(tab_cwd)) => Some(tab_cwd.clone()),
            (Some(global_cwd), None) => Some(global_cwd.clone()),
            (None, None) => None,
        })
    }
    fn parse_path(
        &self,
        kdl_node: &KdlNode,
        name: &'static str,
    ) -> Result<Option<PathBuf>, ConfigError> {
        match kdl_get_string_property_or_child_value_with_error!(kdl_node, name) {
            Some(s) => yinz_runtime::shared::expand_path(s)
                .map(Some)
                .map_err(|error| kdl_parsing_error!(error, kdl_node)),
            None => Ok(None),
        }
    }
    /// Validate the Bubblewrap checkout before the pane is spawned.
    fn parse_target(&self, pane_node: &KdlNode) -> Result<Option<PaneTarget>, ConfigError> {
        let bubblewrap = self.parse_path(pane_node, "bubblewrap")?;
        let ssh = kdl_get_string_property_or_child_value_with_error!(pane_node, "ssh");
        if let Some(host) = ssh {
            if bubblewrap.is_some() {
                return Err(kdl_parsing_error!(
                    "ssh and bubblewrap are mutually exclusive".to_owned(),
                    pane_node
                ));
            }
            return PaneTarget::ssh(host)
                .map(Some)
                .map_err(|error| kdl_parsing_error!(error, pane_node));
        }
        if let Some(root) = bubblewrap {
            return PaneTarget::bubblewrap(&root)
                .map(Some)
                .map_err(|error| kdl_parsing_error!(error, pane_node));
        }
        Ok(None)
    }
    fn parse_line_number(&self, pane_node: &KdlNode) -> Result<Option<usize>, ConfigError> {
        Ok(match kdl_get_property_or_child!(pane_node, "line_number") {
            Some(entry) => Some(
                entry
                    .value()
                    .as_i64()
                    .and_then(|line| usize::try_from(line).ok())
                    .ok_or_else(|| {
                        kdl_parsing_error!(
                            "line_number must be a non-negative integer".to_owned(),
                            entry
                        )
                    })?,
            ),
            None if kdl_child_with_name!(pane_node, "line_number").is_some() => {
                return Err(kdl_parsing_error!(
                    "line_number must have a value".to_owned(),
                    pane_node
                ));
            },
            None => None,
        })
    }
    fn apply_line_number(
        &self,
        pane_node: &KdlNode,
        run: &mut Option<Run>,
    ) -> Result<(), ConfigError> {
        if let Some(line_number) = self.parse_line_number(pane_node)? {
            match run {
                Some(Run::EditFile(_, line, _)) => *line = Some(line_number),
                _ => {
                    return Err(kdl_parsing_error!(
                        "line_number requires an edit instruction".to_owned(),
                        pane_node
                    ));
                },
            }
        }
        Ok(())
    }
    fn merge_run(
        &self,
        base: &Option<Run>,
        other: &Option<Run>,
        node: &KdlNode,
    ) -> Result<Option<Run>, ConfigError> {
        let sandboxed = [base, other].iter().any(
            |run| matches!(run, Some(Run::Command(command)) if command.target.is_bubblewrap()),
        );
        let mut merged = Run::merge(base, other);
        if matches!(base, Some(Run::Command(command)) if command.target.is_remote())
            && !matches!(merged, Some(Run::Command(_)))
        {
            return Err(kdl_parsing_error!(
                "An SSH pane template cannot launch a local editor or plugin".into(),
                node
            ));
        }
        if sandboxed && !matches!(merged, Some(Run::Command(_))) {
            return Err(kdl_parsing_error!(
                "a bubblewrap pane must run a command".to_owned(),
                node
            ));
        }
        self.apply_line_number(node, &mut merged)?;
        // A consumer can specify launch flags or arguments without repeating
        // the template's program. Validate against the final run in either pane kind.
        let args = self.parse_args(node)?;
        let close_on_exit = kdl_get_bool_property_or_child_value_with_error!(node, "close_on_exit");
        let start_suspended =
            kdl_get_bool_property_or_child_value_with_error!(node, "start_suspended");
        self.assert_no_bare_attributes_in_pane_node(
            matches!(&merged, Some(Run::Command(cmd)) if !cmd.command.as_os_str().is_empty()),
            &args,
            &close_on_exit,
            &start_suspended,
            node,
        )?;
        if let Some(run) = merged.as_mut() {
            run.add_args(args);
            run.add_close_on_exit(close_on_exit);
            run.add_start_suspended(start_suspended);
        }
        Ok(merged)
    }

    fn validate_expanded_layout(&self, layout: &Layout, node: &KdlNode) -> Result<(), ConfigError> {
        let validate_run = |run: &Option<Run>| {
            if matches!(run, Some(Run::Command(command)) if command.target.is_bubblewrap() && command.command.as_os_str().is_empty())
            {
                Err(kdl_parsing_error!(
                    "bubblewrap requires a command".to_owned(),
                    node
                ))
            } else {
                Ok(())
            }
        };
        let mut tiled = Vec::new();
        let mut floating = Vec::new();
        for (_, pane, panes) in &layout.tabs {
            tiled.push(pane);
            floating.extend(panes);
        }
        for (pane, panes) in layout.template.iter().chain(&layout.swap_layouts) {
            tiled.push(pane);
            floating.extend(panes);
        }
        for (panes, _) in &layout.swap_tiled_layouts {
            tiled.extend(panes.values());
        }
        for (panes, _) in &layout.swap_floating_layouts {
            floating.extend(panes.values().flatten());
        }
        while let Some(pane) = tiled.pop() {
            if !pane.children.is_empty() && !pane.metadata.is_empty() {
                return Err(kdl_parsing_error!(
                    "Split containers cannot retain pane metadata; put it on a leaf pane"
                        .to_owned(),
                    node
                ));
            }
            validate_run(&pane.run)?;
            tiled.extend(&pane.children);
        }
        for pane in floating {
            validate_run(&pane.run)?;
        }
        Ok(())
    }

    /// A launch field in the title line and a child of the same name are two
    /// separate KDL nodes. Never silently take just one command, host or policy.
    fn check_launch_fields(&self, pane: &KdlNode) -> Result<(), ConfigError> {
        let is_launch_field = |name: &str| {
            matches!(
                name,
                "command"
                    | "edit"
                    | "line_number"
                    | "agent"
                    | "start_suspended"
                    | "close_on_exit"
                    | "ssh"
                    | "bubblewrap"
                    | "cwd"
                    | "plugin"
            )
        };
        let mut seen = HashSet::new();
        for entry in pane.entries() {
            let Some(name) = entry.name() else {
                return Err(kdl_parsing_error!(
                    "Pane properties require a name".into(),
                    entry
                ));
            };
            if is_launch_field(name.value()) && !seen.insert(name.value()) {
                return Err(kdl_parsing_error!(
                    format!("Duplicate pane option '{name}'"),
                    entry
                ));
            }
            if name.value() == "plugin" {
                return Err(kdl_parsing_error!(
                    "Use a plugin child with a location".into(),
                    entry
                ));
            }
        }
        for node in pane
            .children()
            .into_iter()
            .flat_map(|children| children.nodes())
        {
            let name = kdl_name!(node);
            if self.pane_templates.contains_key(name) {
                continue;
            }
            if !self.is_a_valid_pane_property(name) && !self.is_a_valid_floating_pane_property(name)
            {
                return Err(kdl_parsing_error!(
                    format!("Unknown pane property: {name}"),
                    node
                ));
            }
            if !is_launch_field(name) {
                continue;
            }
            if !seen.insert(name) {
                return Err(kdl_parsing_error!(
                    format!("Duplicate pane option '{name}'"),
                    node
                ));
            }
            if name != "plugin" && (node.entries().len() > 1 || node.children().is_some()) {
                return Err(kdl_parsing_error!(
                    format!("Pane option '{name}' takes a single value"),
                    node
                ));
            }
        }
        Ok(())
    }

    fn parse_pane_command(
        &self,
        pane_node: &KdlNode,
        is_template: bool,
    ) -> Result<Option<Run>, ConfigError> {
        self.check_launch_fields(pane_node)?;
        let resume_agent = kdl_get_string_property_or_child_value_with_error!(pane_node, "agent")
            .map(|value| {
                serde_json::from_str::<yinz_types::input::command::ResumableAgent>(value).map_err(
                    |error| kdl_parsing_error!(format!("invalid agent record: {error}"), pane_node),
                )
            })
            .transpose()?;
        let command = self.parse_path(pane_node, "command")?;
        let command = command.or_else(|| {
            resume_agent
                .as_ref()
                .map(|saved| yinz_agent_runtime::launch::binary_for(&saved.agent.kind).into())
        });
        let edit = self.parse_path(pane_node, "edit")?;
        let line_number = self.parse_line_number(pane_node)?;
        // A template instance can inherit its edit instruction during Run::merge.
        if !is_template && line_number.is_some() && edit.is_none() {
            return Err(kdl_parsing_error!(
                "line_number requires an edit instruction".to_owned(),
                pane_node
            ));
        }
        let cwd = self.parse_path(pane_node, "cwd")?;
        let args = self.parse_args(pane_node)?;
        let target = self.parse_target(pane_node)?;
        let close_on_exit =
            kdl_get_bool_property_or_child_value_with_error!(pane_node, "close_on_exit");
        let start_suspended =
            kdl_get_bool_property_or_child_value_with_error!(pane_node, "start_suspended");
        if !is_template && !target.as_ref().is_some_and(PaneTarget::is_bubblewrap) {
            self.assert_no_bare_attributes_in_pane_node(
                command.is_some(),
                &args,
                &close_on_exit,
                &start_suspended,
                pane_node,
            )?;
        }
        let hold_on_close = resume_agent.is_some() || close_on_exit.map(|c| !c).unwrap_or(true);
        let hold_on_start = resume_agent.is_none() && start_suspended.unwrap_or(false);
        match (command, edit, cwd, target) {
            (None, Some(_), _, Some(_)) => Err(kdl_parsing_error!(
                "an edit pane cannot use a pane target".to_owned(),
                pane_node
            )),
            // Target-only templates inherit their command in Run::merge.
            // Bubblewrap is validated after template resolution.
            (None, None, cwd, Some(target)) => Ok(Some(Run::Command(RunCommand {
                cwd,
                args: args.unwrap_or_default(),
                hold_on_start,
                // Bubblewrap requires a command after template expansion, so it
                // has the usual command policy even before the program is known.
                hold_on_close: target.is_bubblewrap() && hold_on_close,
                remote_default_shell: target.is_remote(),
                target,
                ..Default::default()
            }))),
            (None, None, Some(cwd), None) => Ok(Some(Run::Cwd(cwd))),
            (Some(command), None, cwd, target) => Ok(Some(Run::Command(RunCommand {
                command,
                resume_agent: resume_agent.map(Box::new),
                args: args.unwrap_or_default(),
                cwd,
                hold_on_close,
                hold_on_start,
                target: target.unwrap_or_default(),
                ..Default::default()
            }))),
            (None, Some(edit), Some(cwd), None) => {
                Ok(Some(Run::EditFile(cwd.join(edit), line_number, Some(cwd))))
            },
            (None, Some(edit), None, None) => Ok(Some(Run::EditFile(edit, line_number, None))),
            (Some(_command), Some(_edit), _, _) => Err(ConfigError::new_layout_kdl_error(
                "cannot have both a command and an edit instruction for the same pane".into(),
                pane_node.span().offset(),
                pane_node.span().len(),
            )),
            _ => Ok(None),
        }
    }
    fn parse_command_plugin_or_edit_block(
        &self,
        kdl_node: &KdlNode,
    ) -> Result<Option<Run>, ConfigError> {
        self.parse_pane_run(kdl_node, false)
    }
    fn parse_command_plugin_or_edit_block_for_template(
        &self,
        kdl_node: &KdlNode,
    ) -> Result<Option<Run>, ConfigError> {
        self.parse_pane_run(kdl_node, true)
    }

    fn parse_pane_run(
        &self,
        kdl_node: &KdlNode,
        is_template: bool,
    ) -> Result<Option<Run>, ConfigError> {
        let run = self.parse_pane_command(kdl_node, is_template)?;
        let Some(plugin_block) = kdl_get_child!(kdl_node, "plugin") else {
            return Ok(run);
        };
        if !matches!(run, None | Some(Run::Cwd(_))) {
            return Err(ConfigError::new_layout_kdl_error(
                "Cannot have both a command/edit and a plugin block for a single pane".into(),
                plugin_block.span().offset(),
                plugin_block.span().len(),
            ));
        }
        // As with a cwd-only template, the plugin's own directory takes precedence.
        Ok(Run::merge(&run, &self.parse_plugin_block(plugin_block)?))
    }
    fn parse_pane_tabs(
        &self,
        node: &KdlNode,
        template: Option<&KdlNode>,
        pane: &mut TiledPaneLayout,
    ) -> Result<(), ConfigError> {
        let tabbed = match kdl_get_bool_property_or_child_value_with_error!(node, "tabbed") {
            Some(tabbed) => tabbed,
            None => match template {
                Some(template) => {
                    kdl_get_bool_property_or_child_value_with_error!(template, "tabbed")
                        .unwrap_or(false)
                },
                None => false,
            },
        };
        let selected = kdl_get_property_or_child!(node, "selected").or_else(|| {
            template.and_then(|template| kdl_get_property_or_child!(template, "selected"))
        });
        if !tabbed {
            if selected.is_some() {
                return Err(ConfigError::new_layout_kdl_error(
                    "selected requires tabbed=true".into(),
                    node.span().offset(),
                    node.span().len(),
                ));
            }
            return Ok(());
        }
        let invalid = || {
            ConfigError::new_layout_kdl_error(
            "A tabbed pane requires a nonempty, flat list of named plugin panes; commands, stacks and nested tabs are not supported".into(),
            node.span().offset(), node.span().len())
        };
        if pane.children_are_stacked
            || pane.run.is_some()
            || pane.external_children_index.is_some()
            || pane.children.is_empty()
        {
            return Err(invalid());
        }
        let active = match selected {
            Some(entry) => entry.value().as_i64().ok_or_else(invalid)?,
            None => 0,
        };
        let mut tabs = Vec::new();
        for child in &pane.children {
            let Some(Run::Plugin(plugin)) = &child.run else {
                return Err(invalid());
            };
            if !child.children.is_empty() || child.pane_tabs.is_some() || child.children_are_stacked
            {
                return Err(invalid());
            }
            let label = child
                .name
                .clone()
                .filter(|label| !label.trim().is_empty())
                .ok_or_else(invalid)?;
            let configuration = match plugin {
                RunPluginOrAlias::RunPlugin(plugin) => plugin.configuration.inner().clone(),
                RunPluginOrAlias::Alias(alias) => alias
                    .configuration
                    .as_ref()
                    .map(|config| config.inner().clone())
                    .unwrap_or_default(),
            };
            tabs.push(yinz_types::pane_tabs::PaneTabDescriptor {
                metadata: child.metadata.clone(),
                label,
                location: plugin.location_for_serialization(),
                configuration,
                initial_cwd: plugin.get_initial_cwd(),
            });
        }
        let layout = yinz_types::pane_tabs::PaneTabsLayout {
            tabs,
            active: usize::try_from(active).map_err(|_| invalid())?,
        };
        layout.validate().map_err(|_| invalid())?;
        pane.run = pane.children[layout.active].run.clone();
        pane.children.clear();
        pane.pane_tabs = Some(layout);
        Ok(())
    }
    fn parse_pane_node(
        &self,
        kdl_node: &KdlNode,
        is_part_of_stack: bool,
    ) -> Result<TiledPaneLayout, ConfigError> {
        self.assert_valid_pane_properties(kdl_node)?;
        let children_are_stacked =
            kdl_get_bool_property_or_child_value_with_error!(kdl_node, "stacked").unwrap_or(false);
        let is_expanded_in_stack =
            kdl_get_bool_property_or_child_value_with_error!(kdl_node, "expanded").unwrap_or(false);
        let borderless = kdl_get_bool_property_or_child_value_with_error!(kdl_node, "borderless");
        let focus = kdl_get_bool_property_or_child_value_with_error!(kdl_node, "focus");
        let name = kdl_get_string_property_or_child_value_with_error!(kdl_node, "name")
            .map(|name| name.to_string());
        let exclude_from_sync =
            kdl_get_bool_property_or_child_value_with_error!(kdl_node, "exclude_from_sync");
        let contents_file =
            kdl_get_string_property_or_child_value_with_error!(kdl_node, "contents_file");
        let split_size = self.parse_split_size(kdl_node)?;
        let run = self.parse_command_plugin_or_edit_block(kdl_node)?;
        let children_split_direction = self.parse_split_direction(kdl_node)?;
        let (external_children_index, children) = match kdl_children_nodes!(kdl_node) {
            Some(children) => {
                self.assert_no_grandchildren_in_stack(children, is_part_of_stack)?;
                self.parse_child_pane_nodes_for_pane(children, children_are_stacked)?
            },
            None => (None, vec![]),
        };
        if children_are_stacked && external_children_index.is_none() && children.is_empty() {
            return Err(ConfigError::new_layout_kdl_error(
                "A stacked pane must have children nodes or possibly a \"children\" node if in a swap_layout".to_string(),
                kdl_node.span().offset(),
                kdl_node.span().len(),
            ));
        } else if children_are_stacked && children_split_direction == SplitDirection::Vertical {
            return Err(ConfigError::new_layout_kdl_error(
                "Stacked panes cannot be vertical".to_string(),
                kdl_node.span().offset(),
                kdl_node.span().len(),
            ));
        } else if is_expanded_in_stack && !is_part_of_stack {
            return Err(ConfigError::new_layout_kdl_error(
                "An expanded pane must be part of a stack".to_string(),
                kdl_node.span().offset(),
                kdl_node.span().len(),
            ));
        }
        let default_fg = kdl_get_string_property_or_child_value_with_error!(kdl_node, "default_fg")
            .map(|s| s.to_string());
        let default_bg = kdl_get_string_property_or_child_value_with_error!(kdl_node, "default_bg")
            .map(|s| s.to_string());
        self.assert_no_mixed_children_and_properties(kdl_node)?;
        let pane_initial_contents = self.read_pane_contents(contents_file)?;
        let mut pane = TiledPaneLayout {
            borderless,
            focus,
            name,
            split_size,
            run,
            children_split_direction,
            external_children_index,
            exclude_from_sync,
            children,
            children_are_stacked,
            is_expanded_in_stack,
            pane_initial_contents,
            metadata: self.parse_pane_metadata(kdl_node)?,
            default_fg,
            default_bg,
            ..Default::default()
        };
        self.parse_pane_tabs(kdl_node, None, &mut pane)?;
        Ok(pane)
    }
    fn parse_pane_metadata(
        &self,
        kdl_node: &KdlNode,
    ) -> Result<yinz_types::data::PaneMetadataMap, ConfigError> {
        let mut metadata = Default::default();
        self.merge_pane_metadata(kdl_node, &mut metadata)?;
        Ok(metadata)
    }

    fn merge_pane_metadata(
        &self,
        kdl_node: &KdlNode,
        metadata: &mut yinz_types::data::PaneMetadataMap,
    ) -> Result<(), ConfigError> {
        if !self.pane_templates.contains_key("metadata") {
            Self::reject_metadata_child(kdl_node)?;
        }
        let Some(entry) = kdl_node.get("metadata") else {
            return Ok(());
        };
        let invalid = |reason: String| {
            ConfigError::new_layout_kdl_error(
                format!("Invalid pane metadata: {reason}"),
                entry.span().offset(),
                entry.span().len(),
            )
        };
        let text = entry
            .value()
            .as_string()
            .ok_or_else(|| invalid("expected a JSON object in a string".into()))?;
        metadata.extend(
            serde_json::from_str::<yinz_types::data::PaneMetadataMap>(text)
                .map_err(|err| invalid(err.to_string()))?,
        );
        yinz_types::data::pane_metadata_bytes(metadata).map_err(|err| invalid(err.into()))?;
        Ok(())
    }
    fn reject_metadata_child(node: &KdlNode) -> Result<(), ConfigError> {
        if let Some(child) = node
            .children()
            .and_then(|children| children.get("metadata"))
        {
            return Err(kdl_parsing_error!(
                r##"Pane metadata must be an inline JSON property, for example metadata=r#"{"key":"value"}"#"##.into(),
                child
            ));
        }
        Ok(())
    }
    fn parse_floating_pane_node(
        &self,
        kdl_node: &KdlNode,
    ) -> Result<FloatingPaneLayout, ConfigError> {
        self.assert_valid_floating_pane_properties(kdl_node)?;
        let height = self.parse_percent_or_fixed(kdl_node, "height", false)?;
        let width = self.parse_percent_or_fixed(kdl_node, "width", false)?;
        let x = self.parse_percent_or_fixed(kdl_node, "x", true)?;
        let y = self.parse_percent_or_fixed(kdl_node, "y", true)?;
        let pinned = kdl_get_bool_property_or_child_value_with_error!(kdl_node, "pinned");
        let borderless = kdl_get_bool_property_or_child_value_with_error!(kdl_node, "borderless");
        let mut run = self.parse_command_plugin_or_edit_block(kdl_node)?;
        let mut tabbed = TiledPaneLayout {
            run: run.clone(),
            ..Default::default()
        };
        if let Some(children) = kdl_children_nodes!(kdl_node) {
            let children: Vec<_> = children
                .iter()
                .filter(|child| {
                    matches!(kdl_name!(child), "pane" | "children")
                        || self.pane_templates.contains_key(kdl_name!(child))
                })
                .cloned()
                .collect();
            let (external, children) = self.parse_child_pane_nodes_for_pane(&children, false)?;
            tabbed.external_children_index = external;
            tabbed.children = children;
        }
        self.parse_pane_tabs(kdl_node, None, &mut tabbed)?;
        if !tabbed.children.is_empty() || tabbed.external_children_index.is_some() {
            return Err(ConfigError::new_layout_kdl_error(
                "floating pane children require tabbed=true".into(),
                kdl_node.span().offset(),
                kdl_node.span().len(),
            ));
        }
        run = tabbed.run;
        let focus = kdl_get_bool_property_or_child_value_with_error!(kdl_node, "focus");
        let name = kdl_get_string_property_or_child_value_with_error!(kdl_node, "name")
            .map(|name| name.to_string());
        let contents_file =
            kdl_get_string_property_or_child_value_with_error!(kdl_node, "contents_file");
        let default_fg = kdl_get_string_property_or_child_value_with_error!(kdl_node, "default_fg")
            .map(|s| s.to_string());
        let default_bg = kdl_get_string_property_or_child_value_with_error!(kdl_node, "default_bg")
            .map(|s| s.to_string());
        self.assert_no_mixed_children_and_properties(kdl_node)?;
        let pane_initial_contents = self.read_pane_contents(contents_file)?;
        Ok(FloatingPaneLayout {
            pane_tabs: tabbed.pane_tabs,
            exclude_from_sync: kdl_get_bool_property_or_child_value_with_error!(
                kdl_node,
                "exclude_from_sync"
            ),
            name,
            height,
            width,
            x,
            y,
            run,
            focus,
            pinned,
            borderless,
            pane_initial_contents,
            metadata: self.parse_pane_metadata(kdl_node)?,
            default_fg,
            default_bg,
            ..Default::default()
        })
    }
    fn insert_children_to_pane_template(
        &self,
        kdl_node: &KdlNode,
        pane_template: &mut TiledPaneLayout,
        pane_template_kdl_node: &KdlNode,
    ) -> Result<Option<ConsumerChildrenNode>, ConfigError> {
        let children_are_stacked =
            kdl_get_bool_property_or_child_value_with_error!(kdl_node, "stacked")
                .unwrap_or(pane_template.children_are_stacked);
        let is_expanded_in_stack =
            kdl_get_bool_property_or_child_value_with_error!(kdl_node, "expanded")
                .unwrap_or(pane_template.children_are_stacked);
        let children_split_direction = self.parse_split_direction(kdl_node)?;
        let (external_children_index, pane_parts) = match kdl_children_nodes!(kdl_node) {
            Some(children) => {
                self.parse_child_pane_nodes_for_pane(children, children_are_stacked)?
            },
            None => (None, vec![]),
        };
        let children_node = external_children_index.map(|index| ConsumerChildrenNode {
            index,
            pane_count: pane_parts.len(),
        });
        if !pane_parts.is_empty() {
            let child_panes_layout = TiledPaneLayout {
                children_split_direction,
                children: pane_parts,
                external_children_index,
                children_are_stacked,
                is_expanded_in_stack,
                ..Default::default()
            };
            self.assert_one_children_block(pane_template, pane_template_kdl_node)?;
            self.insert_layout_children_or_error(
                pane_template,
                child_panes_layout,
                pane_template_kdl_node,
            )?;
        }
        Ok(children_node)
    }
    fn parse_pane_node_with_template(
        &self,
        kdl_node: &KdlNode,
        pane_template: PaneOrFloatingPane,
        should_mark_external_children_index: bool,
        pane_template_kdl_node: &KdlNode,
    ) -> Result<TiledPaneLayout, ConfigError> {
        match pane_template {
            PaneOrFloatingPane::Pane(mut pane_template)
            | PaneOrFloatingPane::Either(mut pane_template) => {
                self.assert_valid_pane_properties(kdl_node)?;
                let borderless =
                    kdl_get_bool_property_or_child_value_with_error!(kdl_node, "borderless");
                let focus = kdl_get_bool_property_or_child_value_with_error!(kdl_node, "focus");
                let name = kdl_get_string_property_or_child_value_with_error!(kdl_node, "name")
                    .map(|name| name.to_string());
                let children_are_stacked =
                    kdl_get_bool_property_or_child_value_with_error!(kdl_node, "stacked");
                let is_expanded_in_stack =
                    kdl_get_bool_property_or_child_value_with_error!(kdl_node, "expanded");
                let split_size = self.parse_split_size(kdl_node)?;
                let run = self.parse_command_plugin_or_edit_block_for_template(kdl_node)?;
                let exclude_from_sync =
                    kdl_get_bool_property_or_child_value_with_error!(kdl_node, "exclude_from_sync");

                // Read before the consumer's panes take the place of the `children` node.
                let template_slot = pane_template.external_children_index;
                let children_node = self.insert_children_to_pane_template(
                    kdl_node,
                    &mut pane_template,
                    pane_template_kdl_node,
                )?;
                self.merge_pane_metadata(kdl_node, &mut pane_template.metadata)?;
                pane_template.run = self.merge_run(&pane_template.run, &run, kdl_node)?;
                if !pane_template.children.is_empty() && pane_template.run.is_some() {
                    return Err(kdl_parsing_error!(
                        "A pane with nested panes cannot also have a command, editor, plugin or cwd".into(),
                        kdl_node
                    ));
                }
                if let Some(borderless) = borderless {
                    pane_template.borderless = Some(borderless);
                }
                if let Some(focus) = focus {
                    pane_template.focus = Some(focus);
                }
                if let Some(name) = name {
                    pane_template.name = Some(name);
                }
                if let Some(exclude_from_sync) = exclude_from_sync {
                    pane_template.exclude_from_sync = Some(exclude_from_sync);
                }
                if let Some(split_size) = split_size {
                    pane_template.split_size = Some(split_size);
                }
                let external_children_index = children_node
                    .filter(|_| should_mark_external_children_index)
                    .and_then(|children_node| {
                        children_node.index_in_template(
                            &pane_template,
                            template_slot,
                            children_are_stacked.unwrap_or(pane_template.children_are_stacked),
                        )
                    });
                if external_children_index.is_none()
                    && let Some(index_of_children) = pane_template.external_children_index
                {
                    pane_template.children.insert(
                        index_of_children,
                        TiledPaneLayout {
                            children_are_stacked: children_are_stacked.unwrap_or_default(),
                            ..Default::default()
                        },
                    );
                }
                if let Some(children_are_stacked) = children_are_stacked {
                    pane_template.children_are_stacked = children_are_stacked;
                }
                if let Some(is_expanded_in_stack) = is_expanded_in_stack {
                    pane_template.is_expanded_in_stack = is_expanded_in_stack;
                }
                pane_template.external_children_index = external_children_index;
                self.parse_pane_tabs(kdl_node, Some(pane_template_kdl_node), &mut pane_template)?;
                Ok(pane_template)
            },
            PaneOrFloatingPane::FloatingPane(_) => {
                let pane_template_name = kdl_get_string_property_or_child_value_with_error!(
                    pane_template_kdl_node,
                    "name"
                )
                .map(|name| name.to_string());
                Err(ConfigError::new_layout_kdl_error(
                    format!("pane_template {}, is a floating pane template (derived from its properties) and cannot be applied to a tiled pane", pane_template_name.unwrap_or("".into())),
                    kdl_node.span().offset(),
                    kdl_node.span().len(),
                ))
            },
        }
    }
    fn parse_floating_pane_node_with_template(
        &self,
        kdl_node: &KdlNode,
        pane_template: PaneOrFloatingPane,
        pane_template_kdl_node: &KdlNode,
    ) -> Result<FloatingPaneLayout, ConfigError> {
        // Floating template consumers do not insert child panes.
        self.assert_valid_floating_pane_properties(kdl_node)?;
        Self::reject_metadata_child(kdl_node)?;
        let exclude_from_sync =
            kdl_get_bool_property_or_child_value_with_error!(kdl_node, "exclude_from_sync");
        let mut pane_template = match pane_template {
            PaneOrFloatingPane::Pane(_) => {
                let pane_template_name = kdl_get_string_property_or_child_value_with_error!(
                    pane_template_kdl_node,
                    "name"
                )
                .map(|name| name.to_string());
                return Err(ConfigError::new_layout_kdl_error(
                    format!("pane_template {}, is a non-floating pane template (derived from its properties) and cannot be applied to a floating pane", pane_template_name.unwrap_or("".into())),
                    kdl_node.span().offset(),
                    kdl_node.span().len(),
                ));
            },
            PaneOrFloatingPane::FloatingPane(template) => template,
            PaneOrFloatingPane::Either(template) => FloatingPaneLayout::from(&template),
        };
        let focus = kdl_get_bool_property_or_child_value_with_error!(kdl_node, "focus");
        let name = kdl_get_string_property_or_child_value_with_error!(kdl_node, "name")
            .map(|name| name.to_string());
        let run = self.parse_command_plugin_or_edit_block_for_template(kdl_node)?;
        self.merge_pane_metadata(kdl_node, &mut pane_template.metadata)?;
        pane_template.run = self.merge_run(&pane_template.run, &run, kdl_node)?;
        pane_template.focus = focus.or(pane_template.focus);
        pane_template.name = name.or(pane_template.name);
        pane_template.height = self
            .parse_percent_or_fixed(kdl_node, "height", false)?
            .or(pane_template.height);
        pane_template.width = self
            .parse_percent_or_fixed(kdl_node, "width", false)?
            .or(pane_template.width);
        pane_template.x = self
            .parse_percent_or_fixed(kdl_node, "x", true)?
            .or(pane_template.x);
        pane_template.y = self
            .parse_percent_or_fixed(kdl_node, "y", true)?
            .or(pane_template.y);
        pane_template.pinned = kdl_get_bool_property_or_child_value_with_error!(kdl_node, "pinned")
            .or(pane_template.pinned);
        pane_template.exclude_from_sync = exclude_from_sync.or(pane_template.exclude_from_sync);
        Ok(pane_template)
    }
    fn parse_split_direction(&self, kdl_node: &KdlNode) -> Result<SplitDirection, ConfigError> {
        match kdl_get_string_property_or_child_value_with_error!(kdl_node, "split_direction") {
            Some(direction) => match SplitDirection::from_str(direction) {
                Ok(split_direction) => Ok(split_direction),
                Err(_e) => Err(kdl_parsing_error!(
                    format!(
                        "split_direction should be either \"horizontal\" or \"vertical\" found: {}",
                        direction
                    ),
                    kdl_node
                )),
            },
            None => Ok(SplitDirection::default()),
        }
    }
    fn has_only_neutral_pane_template_properties(
        &self,
        kdl_node: &KdlNode,
    ) -> Result<bool, ConfigError> {
        // pane properties
        let borderless = kdl_get_bool_property_or_child_value_with_error!(kdl_node, "borderless");
        let children_are_stacked =
            kdl_get_bool_property_or_child_value_with_error!(kdl_node, "stacked");
        let is_expanded_in_stack =
            kdl_get_bool_property_or_child_value_with_error!(kdl_node, "expanded");
        let split_size = self.parse_split_size(kdl_node)?;
        let split_direction =
            kdl_get_string_property_or_child_value_with_error!(kdl_node, "split_direction");
        let has_children_nodes = self.has_child_nodes(kdl_node);

        // floating pane properties
        let height = self.parse_percent_or_fixed(kdl_node, "height", false)?;
        let width = self.parse_percent_or_fixed(kdl_node, "width", false)?;
        let x = self.parse_percent_or_fixed(kdl_node, "x", true)?;
        let y = self.parse_percent_or_fixed(kdl_node, "y", true)?;
        let pinned = kdl_get_string_property_or_child_value_with_error!(kdl_node, "pinned");

        let has_pane_properties = borderless.is_some()
            || split_size.is_some()
            || split_direction.is_some()
            || children_are_stacked.is_some()
            || is_expanded_in_stack.is_some()
            || has_children_nodes;
        let has_floating_pane_properties =
            height.is_some() || width.is_some() || x.is_some() || y.is_some() || pinned.is_some();
        if has_pane_properties || has_floating_pane_properties {
            Ok(false)
        } else {
            Ok(true)
        }
    }
    fn differentiate_pane_and_floating_pane_template(
        &self,
        kdl_node: &KdlNode,
    ) -> Result<bool, ConfigError> {
        // returns true if it's a floating_pane template, false if not

        // pane properties
        let borderless = kdl_get_bool_property_or_child_value_with_error!(kdl_node, "borderless");
        let children_are_stacked =
            kdl_get_bool_property_or_child_value_with_error!(kdl_node, "stacked");
        let is_expanded_in_stack =
            kdl_get_bool_property_or_child_value_with_error!(kdl_node, "expanded");
        let split_size = self.parse_split_size(kdl_node)?;
        let split_direction =
            kdl_get_string_property_or_child_value_with_error!(kdl_node, "split_direction");
        let has_children_nodes = self.has_child_nodes(kdl_node);

        // floating pane properties
        let height = self.parse_percent_or_fixed(kdl_node, "height", false)?;
        let width = self.parse_percent_or_fixed(kdl_node, "width", false)?;
        let x = self.parse_percent_or_fixed(kdl_node, "x", true)?;
        let y = self.parse_percent_or_fixed(kdl_node, "y", true)?;
        let pinned = kdl_get_bool_property_or_child_value_with_error!(kdl_node, "pinned");

        let has_pane_properties = borderless.is_some()
            || split_size.is_some()
            || split_direction.is_some()
            || children_are_stacked.is_some()
            || is_expanded_in_stack.is_some()
            || has_children_nodes;
        let has_floating_pane_properties =
            height.is_some() || width.is_some() || x.is_some() || y.is_some() || pinned.is_some();

        if has_pane_properties && has_floating_pane_properties {
            let mut pane_properties = vec![];
            if borderless.is_some() {
                pane_properties.push("borderless");
            }
            if children_are_stacked.is_some() {
                pane_properties.push("stacked");
            }
            if is_expanded_in_stack.is_some() {
                pane_properties.push("expanded");
            }
            if split_size.is_some() {
                pane_properties.push("split_size");
            }
            if split_direction.is_some() {
                pane_properties.push("split_direction");
            }
            if has_children_nodes {
                pane_properties.push("child nodes");
            }
            let mut floating_pane_properties = vec![];
            if height.is_some() {
                floating_pane_properties.push("height");
            }
            if width.is_some() {
                floating_pane_properties.push("width");
            }
            if x.is_some() {
                floating_pane_properties.push("x");
            }
            if y.is_some() {
                floating_pane_properties.push("y");
            }
            if pinned.is_some() {
                floating_pane_properties.push("pinned");
            }
            Err(ConfigError::new_layout_kdl_error(
                format!(
                    "A pane_template cannot have both pane ({}) and floating pane ({}) properties",
                    pane_properties.join(", "),
                    floating_pane_properties.join(", ")
                ),
                kdl_node.span().offset(),
                kdl_node.span().len(),
            ))
        } else if has_floating_pane_properties {
            Ok(true)
        } else {
            Ok(false)
        }
    }
    fn parse_pane_template_node(&mut self, kdl_node: &KdlNode) -> Result<(), ConfigError> {
        let template_name = kdl_get_string_property_or_child_value!(kdl_node, "name")
            .map(|s| s.to_string())
            .ok_or(ConfigError::new_layout_kdl_error(
                "Pane templates must have a name".into(),
                kdl_node.span().offset(),
                kdl_node.span().len(),
            ))?;
        self.assert_legal_node_name(&template_name, kdl_node)?;
        self.assert_legal_template_name(&template_name, kdl_node)?;
        let focus = kdl_get_bool_property_or_child_value_with_error!(kdl_node, "focus");
        let run = self.parse_command_plugin_or_edit_block(kdl_node)?;

        let exclude_from_sync =
            kdl_get_bool_property_or_child_value_with_error!(kdl_node, "exclude_from_sync");
        let is_floating = self.differentiate_pane_and_floating_pane_template(kdl_node)?;
        let can_be_either_floating_or_tiled =
            self.has_only_neutral_pane_template_properties(kdl_node)?;
        if can_be_either_floating_or_tiled {
            self.assert_valid_pane_or_floating_pane_properties(kdl_node)?;
            self.pane_templates.insert(
                template_name,
                (
                    PaneOrFloatingPane::Either(TiledPaneLayout {
                        metadata: self.parse_pane_metadata(kdl_node)?,
                        exclude_from_sync,
                        focus,
                        run,
                        ..Default::default()
                    }),
                    kdl_node.clone(),
                ),
            );
        } else if is_floating {
            self.assert_valid_floating_pane_properties(kdl_node)?;
            // floating pane properties
            let height = self.parse_percent_or_fixed(kdl_node, "height", false)?;
            let width = self.parse_percent_or_fixed(kdl_node, "width", false)?;
            let x = self.parse_percent_or_fixed(kdl_node, "x", true)?;
            let y = self.parse_percent_or_fixed(kdl_node, "y", true)?;
            let pinned = kdl_get_bool_property_or_child_value_with_error!(kdl_node, "pinned");
            self.pane_templates.insert(
                template_name,
                (
                    PaneOrFloatingPane::FloatingPane(FloatingPaneLayout {
                        metadata: self.parse_pane_metadata(kdl_node)?,
                        exclude_from_sync,
                        focus,
                        run,
                        height,
                        width,
                        x,
                        y,
                        pinned,
                        ..Default::default()
                    }),
                    kdl_node.clone(),
                ),
            );
        } else {
            self.assert_valid_pane_properties(kdl_node)?;
            // pane properties
            let borderless =
                kdl_get_bool_property_or_child_value_with_error!(kdl_node, "borderless");
            let children_are_stacked =
                kdl_get_bool_property_or_child_value_with_error!(kdl_node, "stacked")
                    .unwrap_or(false);
            let is_expanded_in_stack =
                kdl_get_bool_property_or_child_value_with_error!(kdl_node, "expanded")
                    .unwrap_or(false);
            let split_size = self.parse_split_size(kdl_node)?;
            let children_split_direction = self.parse_split_direction(kdl_node)?;
            let (external_children_index, pane_parts) = match kdl_children_nodes!(kdl_node) {
                Some(children) => {
                    self.parse_child_pane_nodes_for_pane(children, children_are_stacked)?
                },
                None => (None, vec![]),
            };
            self.assert_no_mixed_children_and_properties(kdl_node)?;
            self.pane_templates.insert(
                template_name,
                (
                    PaneOrFloatingPane::Pane(TiledPaneLayout {
                        borderless,
                        metadata: self.parse_pane_metadata(kdl_node)?,
                        exclude_from_sync,
                        focus,
                        split_size,
                        run,
                        children_split_direction,
                        external_children_index,
                        children: pane_parts,
                        children_are_stacked,
                        is_expanded_in_stack,
                        ..Default::default()
                    }),
                    kdl_node.clone(),
                ),
            );
        }

        Ok(())
    }
    fn parse_tab_group(
        &self,
        kdl_node: &KdlNode,
    ) -> Result<(Option<yinz_types::tab_bar::TabGroupInfo>, bool), ConfigError> {
        let group_id = kdl_get_property_or_child!(kdl_node, "group_id")
            .map(|entry| {
                entry.value().as_i64().ok_or_else(|| {
                    ConfigError::new_kdl_error(
                        "Group ID must be an integer".into(),
                        entry.span().offset(),
                        entry.span().len(),
                    )
                })
            })
            .transpose()?;
        let tab_group = match group_id {
            Some(id) => Some(yinz_types::tab_bar::TabGroupInfo {
                id: u32::try_from(id).map_err(|_| {
                    ConfigError::new_kdl_error(
                        "Group ID is out of range".into(),
                        kdl_node.span().offset(),
                        kdl_node.span().len(),
                    )
                })?,
                name: kdl_get_string_property_or_child_value!(kdl_node, "group_name")
                    .unwrap_or("Default")
                    .to_owned(),
            }),
            None => None,
        };
        let group_focused =
            kdl_get_bool_property_or_child_value!(kdl_node, "group_focused").unwrap_or(false);
        Ok((tab_group, group_focused))
    }
    fn parse_tab_node(
        &mut self,
        kdl_node: &KdlNode,
    ) -> Result<
        (
            bool,
            Option<String>,
            TiledPaneLayout,
            Vec<FloatingPaneLayout>,
        ),
        ConfigError,
    > {
        // (is_focused, Option<tab_name>, PaneLayout, Vec<FloatingPaneLayout>)
        self.assert_valid_tab_properties(kdl_node)?;
        let tab_name =
            kdl_get_string_property_or_child_value!(kdl_node, "name").map(|s| s.to_string());
        let tab_cwd = self.parse_path(kdl_node, "cwd")?;
        let is_focused = kdl_get_bool_property_or_child_value!(kdl_node, "focus").unwrap_or(false);
        let hide_floating_panes =
            kdl_get_bool_property_or_child_value!(kdl_node, "hide_floating_panes").unwrap_or(false);
        // Written by session serialization for a tab the user renamed, so the name comes back
        // holding off the project as it did before.
        let user_named =
            kdl_get_bool_property_or_child_value!(kdl_node, "user_named").unwrap_or(false);
        let children_split_direction = self.parse_split_direction(kdl_node)?;
        let mut child_floating_panes = vec![];
        let children = match kdl_children_nodes!(kdl_node) {
            Some(children) => {
                let should_mark_external_children_index = false;
                self.parse_child_pane_nodes_for_tab(
                    children,
                    should_mark_external_children_index,
                    &mut child_floating_panes,
                )?
            },
            None => vec![],
        };
        let (tab_group, group_focused) = self.parse_tab_group(kdl_node)?;
        let mut pane_layout = TiledPaneLayout {
            tab_group,
            group_focused,
            children_split_direction,
            children,
            hide_floating_panes,
            user_named,
            ..Default::default()
        };
        if let Some(cwd_prefix) = &self.cwd_prefix(tab_cwd.as_ref())? {
            pane_layout.add_cwd_to_layout(cwd_prefix);
            for floating_pane in child_floating_panes.iter_mut() {
                floating_pane.add_cwd_to_layout(cwd_prefix);
            }
        }
        Ok((is_focused, tab_name, pane_layout, child_floating_panes))
    }
    fn parse_child_pane_nodes_for_tab(
        &self,
        children: &[KdlNode],
        should_mark_external_children_index: bool,
        child_floating_panes: &mut Vec<FloatingPaneLayout>,
    ) -> Result<Vec<TiledPaneLayout>, ConfigError> {
        let mut nodes = vec![];
        let is_part_of_stack = false;
        for child in children {
            if kdl_name!(child) == "pane" {
                nodes.push(self.parse_pane_node(child, is_part_of_stack)?);
            } else if let Some((pane_template, pane_template_kdl_node)) =
                self.pane_templates.get(kdl_name!(child)).cloned()
            {
                nodes.push(self.parse_pane_node_with_template(
                    child,
                    pane_template,
                    should_mark_external_children_index,
                    &pane_template_kdl_node,
                )?);
            } else if kdl_name!(child) == "floating_panes" {
                self.populate_floating_pane_children(child, child_floating_panes)?;
            } else if self.is_a_valid_tab_property(kdl_name!(child)) {
                return Err(ConfigError::new_layout_kdl_error(
                    format!("Tab property '{}' must be placed on the tab title line and not in the child braces", kdl_name!(child)),
                    child.span().offset(),
                    child.span().len()
                ));
            } else {
                return Err(ConfigError::new_layout_kdl_error(
                    format!("Invalid tab property: {}", kdl_name!(child)),
                    child.span().offset(),
                    child.span().len(),
                ));
            }
        }
        if nodes.is_empty() {
            nodes.push(TiledPaneLayout::default());
        }
        Ok(nodes)
    }
    fn parse_child_pane_nodes_for_pane(
        &self,
        children: &[KdlNode],
        is_part_of_stack: bool,
    ) -> Result<(Option<usize>, Vec<TiledPaneLayout>), ConfigError> {
        // The usize is the external_children_index: how many of the returned nodes precede the
        // `children` node. Properties are child nodes too and must not be counted.
        let mut external_children_index = None;
        let mut nodes = vec![];
        for child in children {
            if kdl_name!(child) == "pane" {
                nodes.push(self.parse_pane_node(child, is_part_of_stack)?);
            } else if kdl_name!(child) == "children" {
                if let Some(grand_children) = kdl_children_nodes!(child) {
                    let grand_children: Vec<&str> =
                        grand_children.iter().map(|g| kdl_name!(g)).collect();
                    if !grand_children.is_empty() {
                        return Err(ConfigError::new_layout_kdl_error(
                            format!(
                                "Invalid `children` properties: {}",
                                grand_children.join(", ")
                            ),
                            child.span().offset(),
                            child.span().len(),
                        ));
                    }
                }
                self.assert_first_children_node(external_children_index, child)?;
                external_children_index = Some(nodes.len());
            } else if let Some((pane_template, pane_template_kdl_node)) =
                self.pane_templates.get(kdl_name!(child)).cloned()
            {
                let should_mark_external_children_index = false;
                nodes.push(self.parse_pane_node_with_template(
                    child,
                    pane_template,
                    should_mark_external_children_index,
                    &pane_template_kdl_node,
                )?);
            } else if !self.is_a_valid_pane_property(kdl_name!(child)) {
                return Err(ConfigError::new_layout_kdl_error(
                    format!("Unknown pane property: {}", kdl_name!(child)),
                    child.span().offset(),
                    child.span().len(),
                ));
            }
        }
        Ok((external_children_index, nodes))
    }
    fn assert_first_children_node(
        &self,
        external_children_index: Option<usize>,
        children_node: &KdlNode,
    ) -> Result<(), ConfigError> {
        if external_children_index.is_some() {
            return Err(ConfigError::new_layout_kdl_error(
                "Only one `children` node is allowed in the same block".into(),
                children_node.span().offset(),
                children_node.span().len(),
            ));
        }
        Ok(())
    }
    fn has_child_nodes(&self, kdl_node: &KdlNode) -> bool {
        if let Some(children) = kdl_children_nodes!(kdl_node) {
            for child in children {
                if kdl_name!(child) == "pane"
                    || kdl_name!(child) == "children"
                    || self.pane_templates.get(kdl_name!(child)).is_some()
                {
                    return true;
                }
            }
        }
        false
    }
    fn has_child_panes_tabs_or_templates(&self, kdl_node: &KdlNode) -> bool {
        if let Some(children) = kdl_children_nodes!(kdl_node) {
            for child in children {
                let child_node_name = kdl_name!(child);
                if child_node_name == "pane"
                    || child_node_name == "children"
                    || child_node_name == "tab"
                    || child_node_name == "children"
                {
                    return true;
                } else if let Some((_pane_template, _pane_template_kdl_node)) =
                    self.pane_templates.get(child_node_name).cloned()
                {
                    return true;
                }
            }
        }
        false
    }
    fn assert_no_bare_attributes_in_pane_node(
        &self,
        has_command: bool,
        args: &Option<Vec<String>>,
        close_on_exit: &Option<bool>,
        start_suspended: &Option<bool>,
        pane_node: &KdlNode,
    ) -> Result<(), ConfigError> {
        if !has_command {
            if close_on_exit.is_some() {
                return Err(ConfigError::new_layout_kdl_error(
                    "close_on_exit can only be set if a command was specified".into(),
                    pane_node.span().offset(),
                    pane_node.span().len(),
                ));
            }
            if start_suspended.is_some() {
                return Err(ConfigError::new_layout_kdl_error(
                    "start_suspended can only be set if a command was specified".into(),
                    pane_node.span().offset(),
                    pane_node.span().len(),
                ));
            }
            if args.is_some() {
                return Err(ConfigError::new_layout_kdl_error(
                    "args can only be set if a command was specified".into(),
                    pane_node.span().offset(),
                    pane_node.span().len(),
                ));
            }
        }
        Ok(())
    }
    fn assert_one_children_block(
        &self,
        layout: &TiledPaneLayout,
        kdl_node: &KdlNode,
    ) -> Result<(), ConfigError> {
        let children_block_count = layout.children_block_count();
        if children_block_count != 1 {
            return Err(ConfigError::new_layout_kdl_error(format!("This template has {} children blocks, only 1 is allowed when used to insert child panes", children_block_count), kdl_node.span().offset(), kdl_node.span().len()));
        }
        Ok(())
    }
    fn assert_valid_pane_properties(&self, pane_node: &KdlNode) -> Result<(), ConfigError> {
        for entry in pane_node.entries() {
            match entry
                .name()
                .map(|e| e.value())
                .or_else(|| entry.value().as_string())
            {
                Some(string_name) => {
                    if !self.is_a_valid_pane_property(string_name) {
                        return Err(ConfigError::new_layout_kdl_error(
                            format!("Unknown pane property: {}", string_name),
                            entry.span().offset(),
                            entry.span().len(),
                        ));
                    }
                },
                None => {
                    return Err(ConfigError::new_layout_kdl_error(
                        "Unknown pane property".into(),
                        entry.span().offset(),
                        entry.span().len(),
                    ));
                },
            }
        }
        Ok(())
    }
    fn assert_valid_floating_pane_properties(
        &self,
        pane_node: &KdlNode,
    ) -> Result<(), ConfigError> {
        for child in pane_node.children().into_iter().flat_map(|doc| doc.nodes()) {
            let name = kdl_name!(child);
            if name != "children"
                && !self.is_a_valid_floating_pane_property(name)
                && !self.pane_templates.contains_key(name)
            {
                return Err(kdl_parsing_error!(
                    format!("Unknown floating pane property: {name}"),
                    child
                ));
            }
        }
        for entry in pane_node.entries() {
            match entry
                .name()
                .map(|e| e.value())
                .or_else(|| entry.value().as_string())
            {
                Some(string_name) => {
                    if !self.is_a_valid_floating_pane_property(string_name) {
                        return Err(ConfigError::new_layout_kdl_error(
                            format!("Unknown floating pane property: {}", string_name),
                            entry.span().offset(),
                            entry.span().len(),
                        ));
                    }
                },
                None => {
                    return Err(ConfigError::new_layout_kdl_error(
                        "Unknown floating pane property".into(),
                        entry.span().offset(),
                        entry.span().len(),
                    ));
                },
            }
        }
        Ok(())
    }
    fn assert_valid_pane_or_floating_pane_properties(
        &self,
        pane_node: &KdlNode,
    ) -> Result<(), ConfigError> {
        for entry in pane_node.entries() {
            match entry
                .name()
                .map(|e| e.value())
                .or_else(|| entry.value().as_string())
            {
                Some(string_name) => {
                    if !self.is_a_valid_floating_pane_property(string_name)
                        || !self.is_a_valid_pane_property(string_name)
                    {
                        return Err(ConfigError::new_layout_kdl_error(
                            format!("Unknown pane property: {}", string_name),
                            entry.span().offset(),
                            entry.span().len(),
                        ));
                    }
                },
                None => {
                    return Err(ConfigError::new_layout_kdl_error(
                        "Unknown pane property".into(),
                        entry.span().offset(),
                        entry.span().len(),
                    ));
                },
            }
        }
        Ok(())
    }
    fn assert_valid_tab_properties(&self, pane_node: &KdlNode) -> Result<(), ConfigError> {
        let all_property_names = kdl_property_names!(pane_node);
        for name in all_property_names {
            if !self.is_a_valid_tab_property(name) {
                return Err(ConfigError::new_layout_kdl_error(
                    format!("Invalid tab property '{}'", name),
                    pane_node.span().offset(),
                    pane_node.span().len(),
                ));
            }
        }
        Ok(())
    }
    fn assert_no_mixed_children_and_properties(
        &self,
        kdl_node: &KdlNode,
    ) -> Result<(), ConfigError> {
        let has_borderless_prop =
            kdl_get_bool_property_or_child_value_with_error!(kdl_node, "borderless").is_some();
        let has_cwd_prop = self.parse_path(kdl_node, "cwd")?.is_some();
        let has_non_cwd_run_prop = self
            .parse_command_plugin_or_edit_block(kdl_node)?
            .map(|r| !matches!(r, Run::Cwd(_)))
            .unwrap_or(false);
        let has_nested_nodes_or_children_block = self.has_child_panes_tabs_or_templates(kdl_node);
        if has_nested_nodes_or_children_block
            && (has_borderless_prop || has_non_cwd_run_prop || has_cwd_prop)
        {
            let mut offending_nodes = vec![];
            if has_borderless_prop {
                offending_nodes.push("borderless");
            }
            if has_non_cwd_run_prop {
                offending_nodes.push("command/edit/plugin");
            }
            if has_cwd_prop {
                offending_nodes.push("cwd");
            }
            Err(ConfigError::new_layout_kdl_error(
                format!(
                    "Cannot have both properties ({}) and nested children",
                    offending_nodes.join(", ")
                ),
                kdl_node.span().offset(),
                kdl_node.span().len(),
            ))
        } else {
            Ok(())
        }
    }
    fn insert_layout_children_or_error(
        &self,
        layout: &mut TiledPaneLayout,
        mut child_panes_layout: TiledPaneLayout,
        kdl_node: &KdlNode,
    ) -> Result<(), ConfigError> {
        let successfully_inserted = layout.insert_children_layout(&mut child_panes_layout);
        if !successfully_inserted {
            Err(ConfigError::new_layout_kdl_error(
                "This template does not have children".into(),
                kdl_node.span().offset(),
                kdl_node.span().len(),
            ))
        } else {
            Ok(())
        }
    }
    fn parse_tab_node_with_template(
        &self,
        kdl_node: &KdlNode,
        mut tab_layout: TiledPaneLayout,
        mut tab_template_floating_panes: Vec<FloatingPaneLayout>,
        should_mark_external_children_index: bool,
        tab_layout_kdl_node: &KdlNode,
    ) -> Result<
        (
            bool,
            Option<String>,
            TiledPaneLayout,
            Vec<FloatingPaneLayout>,
        ),
        ConfigError,
    > {
        // (is_focused, Option<tab_name>, PaneLayout, Vec<FloatingPaneLayout>)
        let tab_name =
            kdl_get_string_property_or_child_value!(kdl_node, "name").map(|s| s.to_string());
        let tab_cwd = self
            .parse_path(kdl_node, "cwd")?
            .or(self.parse_path(tab_layout_kdl_node, "cwd")?);
        let is_focused = kdl_get_bool_property_or_child_value!(kdl_node, "focus").unwrap_or(false);
        let children_split_direction = self.parse_split_direction(kdl_node)?;
        match kdl_children_nodes!(kdl_node) {
            Some(children) => {
                let child_panes = self.parse_child_pane_nodes_for_tab(
                    children,
                    should_mark_external_children_index,
                    &mut tab_template_floating_panes,
                )?;
                let child_panes_layout = TiledPaneLayout {
                    children_split_direction,
                    children: child_panes,
                    ..Default::default()
                };
                self.assert_one_children_block(&tab_layout, tab_layout_kdl_node)?;
                self.insert_layout_children_or_error(
                    &mut tab_layout,
                    child_panes_layout,
                    tab_layout_kdl_node,
                )?;
            },
            None if should_mark_external_children_index
                || kdl_name!(tab_layout_kdl_node) == "default_tab_template" =>
            {
                Self::fill_default_tab_slot(&mut tab_layout);
            },
            None => {
                tab_layout.insert_children_layout(&mut TiledPaneLayout::default());
            },
        }
        if let Some(cwd_prefix) = self.cwd_prefix(tab_cwd.as_ref())? {
            tab_layout.add_cwd_to_layout(&cwd_prefix);
            for floating_pane in tab_template_floating_panes.iter_mut() {
                floating_pane.add_cwd_to_layout(&cwd_prefix);
            }
        }
        (tab_layout.tab_group, tab_layout.group_focused) = self.parse_tab_group(kdl_node)?;
        tab_layout.hide_floating_panes =
            kdl_get_bool_property_or_child_value_with_error!(kdl_node, "hide_floating_panes")
                .unwrap_or(tab_layout.hide_floating_panes);
        tab_layout.user_named =
            kdl_get_bool_property_or_child_value_with_error!(kdl_node, "user_named")
                .unwrap_or(tab_layout.user_named);
        tab_layout.external_children_index = None;
        Ok((
            is_focused,
            tab_name,
            tab_layout,
            tab_template_floating_panes,
        ))
    }
    fn populate_one_tab_template(&mut self, kdl_node: &KdlNode) -> Result<(), ConfigError> {
        let template_name = kdl_get_string_property_or_child_value_with_error!(kdl_node, "name")
            .map(|s| s.to_string())
            .ok_or(ConfigError::new_layout_kdl_error(
                "Tab templates must have a name".into(),
                kdl_node.span().offset(),
                kdl_node.span().len(),
            ))?;
        self.assert_legal_node_name(&template_name, kdl_node)?;
        self.assert_legal_template_name(&template_name, kdl_node)?;
        if self.tab_templates.contains_key(&template_name) {
            return Err(ConfigError::new_layout_kdl_error(
                format!(
                    "Duplicate definition of the \"{}\" tab_template",
                    template_name
                ),
                kdl_node.span().offset(),
                kdl_node.span().len(),
            ));
        }
        if self.pane_templates.contains_key(&template_name) {
            return Err(ConfigError::new_layout_kdl_error(
                format!("There is already a pane_template with the name \"{}\" - can't have a tab_template with the same name", template_name),
                kdl_node.span().offset(),
                kdl_node.span().len(),
            ));
        }
        let (tab_template, tab_template_floating_panes) = self.parse_tab_template_node(kdl_node)?;
        self.tab_templates.insert(
            template_name,
            (tab_template, tab_template_floating_panes, kdl_node.clone()),
        );
        Ok(())
    }
    fn populate_default_tab_template(&mut self, kdl_node: &KdlNode) -> Result<(), ConfigError> {
        let (tab_template, tab_template_floating_panes) = self.parse_tab_template_node(kdl_node)?;
        self.default_tab_template =
            Some((tab_template, tab_template_floating_panes, kdl_node.clone()));
        Ok(())
    }
    fn populate_new_tab_template(&mut self, kdl_node: &KdlNode) -> Result<(), ConfigError> {
        let (_is_focused, _tab_name, tab_template, tab_template_floating_panes) =
            self.parse_tab_node(kdl_node)?;
        self.new_tab_template = Some((tab_template, tab_template_floating_panes));
        Ok(())
    }
    fn parse_tab_template_node(
        &self,
        kdl_node: &KdlNode,
    ) -> Result<(TiledPaneLayout, Vec<FloatingPaneLayout>), ConfigError> {
        self.assert_valid_tab_properties(kdl_node)?;
        let children_split_direction = self.parse_split_direction(kdl_node)?;
        let mut tab_children = vec![];
        let mut tab_floating_children = vec![];
        let mut external_children_index = None;
        let is_part_of_stack = false;
        if let Some(children) = kdl_children_nodes!(kdl_node) {
            for child in children {
                if kdl_name!(child) == "pane" {
                    tab_children.push(self.parse_pane_node(child, is_part_of_stack)?);
                } else if kdl_name!(child) == "children" {
                    let node_has_child_nodes =
                        child.children().map(|c| !c.is_empty()).unwrap_or(false);
                    let node_has_entries = !child.entries().is_empty();
                    if node_has_child_nodes || node_has_entries {
                        return Err(ConfigError::new_layout_kdl_error(
                            "The `children` node must be bare. All properties should be places on the node consuming this template.".to_string(),
                            child.span().offset(),
                            child.span().len(),
                        ));
                    }
                    self.assert_first_children_node(external_children_index, child)?;
                    external_children_index = Some(tab_children.len());
                } else if let Some((pane_template, pane_template_kdl_node)) =
                    self.pane_templates.get(kdl_name!(child)).cloned()
                {
                    let should_mark_external_children_index = false;
                    tab_children.push(self.parse_pane_node_with_template(
                        child,
                        pane_template,
                        should_mark_external_children_index,
                        &pane_template_kdl_node,
                    )?);
                } else if kdl_name!(child) == "floating_panes" {
                    self.populate_floating_pane_children(child, &mut tab_floating_children)?;
                } else if self.is_a_valid_tab_property(kdl_name!(child)) {
                    return Err(ConfigError::new_layout_kdl_error(
                        format!("Tab property '{}' must be placed on the tab_template title line and not in the child braces", kdl_name!(child)),
                        child.span().offset(),
                        child.span().len()
                    ));
                } else {
                    return Err(ConfigError::new_layout_kdl_error(
                        format!("Invalid tab_template property: {}", kdl_name!(child)),
                        child.span().offset(),
                        child.span().len(),
                    ));
                }
            }
        }
        Ok((
            TiledPaneLayout {
                children_split_direction,
                children: tab_children,
                external_children_index,
                hide_floating_panes: kdl_get_bool_property_or_child_value_with_error!(
                    kdl_node,
                    "hide_floating_panes"
                )
                .unwrap_or_default(),
                user_named: kdl_get_bool_property_or_child_value_with_error!(
                    kdl_node,
                    "user_named"
                )
                .unwrap_or_default(),
                ..Default::default()
            },
            tab_floating_children,
        ))
    }
    // Without panes from the tab, only a top-level `children` gets a terminal.
    // Nested slots stay available for live panes in a swap or empty beside a sidebar plugin.
    fn fill_default_tab_slot(template: &mut TiledPaneLayout) {
        if let Some(index) = template.external_children_index.take() {
            template.children.insert(index, TiledPaneLayout::default());
        }
    }
    fn default_template(
        &self,
    ) -> Result<Option<(TiledPaneLayout, Vec<FloatingPaneLayout>)>, ConfigError> {
        let Some((template, floating, node)) = &self.default_tab_template else {
            return Ok(None);
        };
        let mut floating = floating.clone();
        let mut template = template.clone();
        Self::fill_default_tab_slot(&mut template);
        if let Some(cwd) = self.cwd_prefix(self.parse_path(node, "cwd")?.as_ref())? {
            template.add_cwd_to_layout(&cwd);
            for pane in &mut floating {
                pane.add_cwd_to_layout(&cwd);
            }
        }
        Ok(Some((template, floating)))
    }
    pub fn get_pane_template_dependency_tree(
        &self,
        kdl_children: &'a [KdlNode],
    ) -> Result<HashMap<&'a str, HashSet<&'a str>>, ConfigError> {
        let mut dependency_tree = HashMap::new();
        for child in kdl_children {
            if kdl_name!(child) == "pane_template" {
                let template_name = kdl_get_string_property_or_child_value!(child, "name").ok_or(
                    ConfigError::new_layout_kdl_error(
                        "Pane templates must have a name".into(),
                        child.span().offset(),
                        child.span().len(),
                    ),
                )?;
                let mut template_children = HashSet::new();
                self.get_pane_template_dependencies(child, &mut template_children)?;
                if dependency_tree.contains_key(template_name) {
                    return Err(ConfigError::new_layout_kdl_error(
                        format!(
                            "Duplicate definition of the \"{}\" pane_template",
                            template_name
                        ),
                        child.span().offset(),
                        child.span().len(),
                    ));
                }
                dependency_tree.insert(template_name, template_children);
            }
        }
        let all_pane_template_names: HashSet<&str> = dependency_tree.keys().cloned().collect();
        for dependencies in dependency_tree.values_mut() {
            dependencies.retain(|d| all_pane_template_names.contains(d));
        }
        Ok(dependency_tree)
    }
    fn get_pane_template_dependencies(
        &self,
        node: &'a KdlNode,
        all_dependencies: &mut HashSet<&'a str>,
    ) -> Result<(), ConfigError> {
        if let Some(children) = kdl_children_nodes!(node) {
            for child in children {
                let child_name = kdl_name!(child);
                if child_name == "pane" {
                    self.get_pane_template_dependencies(child, all_dependencies)?;
                } else if !self.is_a_reserved_word(child_name) {
                    all_dependencies.insert(child_name);
                    self.get_pane_template_dependencies(child, all_dependencies)?;
                }
            }
        }
        Ok(())
    }
    pub fn parse_pane_template_by_name(
        &mut self,
        pane_template_name: &str,
        kdl_children: &[KdlNode],
    ) -> Result<(), ConfigError> {
        for child in kdl_children.iter() {
            let child_name = kdl_name!(child);
            if child_name == "pane_template" {
                let child_name = kdl_get_string_property_or_child_value!(child, "name");
                if child_name == Some(pane_template_name) {
                    self.parse_pane_template_node(child)?;
                }
            }
        }
        Ok(())
    }
    fn populate_global_cwd(&mut self, layout_node: &KdlNode) -> Result<(), ConfigError> {
        // we only populate global cwd from the layout file if another wasn't explicitly passed to us
        if self.global_cwd.is_none() {
            self.global_cwd = self.parse_path(layout_node, "cwd")?;
        }
        Ok(())
    }
    fn populate_pane_templates(
        &mut self,
        layout_children: &[KdlNode],
        kdl_layout: &KdlDocument,
    ) -> Result<(), ConfigError> {
        let mut pane_template_dependency_tree =
            self.get_pane_template_dependency_tree(layout_children)?;
        let mut pane_template_names_to_parse: Vec<&str> = vec![];
        // toposort the dependency tree so that we parse the pane_templates before their
        // dependencies
        while !pane_template_dependency_tree.is_empty() {
            let mut candidates: Vec<&str> = vec![];
            for (pane_tempalte, dependencies) in pane_template_dependency_tree.iter() {
                if dependencies.is_empty() {
                    candidates.push(pane_tempalte);
                }
            }
            if candidates.is_empty() {
                return Err(ConfigError::new_layout_kdl_error(
                    "Circular dependency detected between pane templates.".into(),
                    kdl_layout.span().offset(),
                    kdl_layout.span().len(),
                ));
            }
            for candidate_to_remove in candidates {
                pane_template_dependency_tree.remove(candidate_to_remove);
                for dependencies in pane_template_dependency_tree.values_mut() {
                    dependencies.remove(candidate_to_remove);
                }
                pane_template_names_to_parse.push(candidate_to_remove);
            }
        }
        // once we've toposorted, parse the sorted list in order
        for pane_template_name in pane_template_names_to_parse {
            self.parse_pane_template_by_name(pane_template_name, layout_children)?;
        }
        Ok(())
    }
    fn populate_tab_templates(&mut self, layout_children: &[KdlNode]) -> Result<(), ConfigError> {
        for child in layout_children.iter() {
            let child_name = kdl_name!(child);
            if child_name == "tab_template" {
                self.populate_one_tab_template(child)?;
            } else if child_name == "default_tab_template" {
                self.populate_default_tab_template(child)?;
            } else if child_name == "new_tab_template" {
                self.populate_new_tab_template(child)?;
            }
        }
        Ok(())
    }
    fn populate_swap_tiled_layouts(
        &mut self,
        layout_children: &[KdlNode],
        swap_tiled_layouts: &mut Vec<SwapTiledLayout>,
    ) -> Result<(), ConfigError> {
        for child in layout_children.iter() {
            let child_name = kdl_name!(child);
            if child_name == "swap_tiled_layout" {
                let swap_layout_name =
                    kdl_get_string_property_or_child_value!(child, "name").map(String::from);
                if let Some(swap_tiled_layout_group) = kdl_children_nodes!(child) {
                    let mut swap_tiled_layout = BTreeMap::new();
                    for layout in swap_tiled_layout_group {
                        let layout_node_name = kdl_name!(layout);
                        if layout_node_name == "tab" {
                            let layout_constraint = self.parse_constraint(layout)?;

                            match &self.default_tab_template {
                                Some((
                                    default_tab_template,
                                    _default_tab_template_floating_panes,
                                    default_tab_template_kdl_node,
                                )) => {
                                    let default_tab_template = default_tab_template.clone();
                                    let layout = self
                                        .populate_one_swap_tiled_layout_with_template(
                                            layout,
                                            default_tab_template,
                                            default_tab_template_kdl_node.clone(),
                                        )?;
                                    swap_tiled_layout.insert(layout_constraint, layout);
                                },
                                None => {
                                    let layout = self.populate_one_swap_tiled_layout(layout)?;
                                    swap_tiled_layout.insert(layout_constraint, layout);
                                },
                            }
                        } else if let Some((
                            tab_template,
                            _tab_template_floating_panes,
                            tab_template_kdl_node,
                        )) = self.tab_templates.get(layout_node_name).cloned()
                        {
                            let layout_constraint = self.parse_constraint(layout)?;
                            let layout = self.populate_one_swap_tiled_layout_with_template(
                                layout,
                                tab_template,
                                tab_template_kdl_node,
                            )?;
                            swap_tiled_layout.insert(layout_constraint, layout);
                        } else {
                            return Err(ConfigError::new_layout_kdl_error(
                                format!("Unknown layout node: '{}'", layout_node_name),
                                layout.span().offset(),
                                layout.span().len(),
                            ));
                        }
                    }
                    swap_tiled_layouts.push((swap_tiled_layout, swap_layout_name));
                }
            }
        }
        Ok(())
    }
    fn populate_swap_floating_layouts(
        &mut self,
        layout_children: &[KdlNode],
        swap_floating_layouts: &mut Vec<SwapFloatingLayout>,
    ) -> Result<(), ConfigError> {
        for child in layout_children.iter() {
            let child_name = kdl_name!(child);
            if child_name == "swap_floating_layout" {
                let swap_layout_name =
                    kdl_get_string_property_or_child_value!(child, "name").map(String::from);
                if let Some(swap_floating_layout_group) = kdl_children_nodes!(child) {
                    let mut swap_floating_layout = BTreeMap::new();
                    for layout in swap_floating_layout_group {
                        let layout_node_name = kdl_name!(layout);
                        if layout_node_name == "floating_panes" {
                            let layout_constraint = self.parse_constraint(layout)?;
                            let layout = self.populate_one_swap_floating_layout(layout)?;
                            swap_floating_layout.insert(layout_constraint, layout);
                        } else if let Some((
                            tab_template,
                            tab_template_floating_panes,
                            tab_template_kdl_node,
                        )) = self.tab_templates.get(layout_node_name).cloned()
                        {
                            let layout_constraint = self.parse_constraint(layout)?;
                            let layout = self.populate_one_swap_floating_layout_with_template(
                                layout,
                                tab_template,
                                tab_template_floating_panes,
                                tab_template_kdl_node,
                            )?;
                            swap_floating_layout.insert(layout_constraint, layout);
                        } else {
                            return Err(ConfigError::new_layout_kdl_error(
                                format!("Unknown layout node: '{}'", layout_node_name),
                                layout.span().offset(),
                                layout.span().len(),
                            ));
                        }
                    }
                    swap_floating_layouts.push((swap_floating_layout, swap_layout_name));
                }
            }
        }
        Ok(())
    }
    fn parse_constraint(&mut self, layout_node: &KdlNode) -> Result<LayoutConstraint, ConfigError> {
        if let Some(max_panes) = kdl_get_string_property_or_child_value!(layout_node, "max_panes") {
            return Err(kdl_parsing_error!(
                format!(
                    "max_panes should be a fixed number (eg. 1) and not a quoted string (\"{}\")",
                    max_panes
                ),
                layout_node
            ));
        };
        if let Some(min_panes) = kdl_get_string_property_or_child_value!(layout_node, "min_panes") {
            return Err(kdl_parsing_error!(
                format!(
                    "min_panes should be a fixed number (eg. 1) and not a quoted string (\"{}\")",
                    min_panes
                ),
                layout_node
            ));
        };
        if let Some(exact_panes) =
            kdl_get_string_property_or_child_value!(layout_node, "exact_panes")
        {
            return Err(kdl_parsing_error!(
                format!(
                    "exact_panes should be a fixed number (eg. 1) and not a quoted string (\"{}\")",
                    exact_panes,
                ),
                layout_node
            ));
        };
        let max_panes = kdl_get_int_property_or_child_value!(layout_node, "max_panes");
        let min_panes = kdl_get_int_property_or_child_value!(layout_node, "min_panes");
        let exact_panes = kdl_get_int_property_or_child_value!(layout_node, "exact_panes");
        let count = |value: i64| {
            usize::try_from(value).map_err(|_| {
                kdl_parsing_error!(
                    "pane constraints must be non-negative numbers in range".to_owned(),
                    layout_node
                )
            })
        };
        let mut constraint_count = 0;
        let mut constraint = None;
        if let Some(max_panes) = max_panes {
            constraint_count += 1;
            constraint = Some(LayoutConstraint::MaxPanes(count(max_panes)?));
        }
        if let Some(min_panes) = min_panes {
            constraint_count += 1;
            constraint = Some(LayoutConstraint::MinPanes(count(min_panes)?));
        }
        if let Some(exact_panes) = exact_panes {
            constraint_count += 1;
            constraint = Some(LayoutConstraint::ExactPanes(count(exact_panes)?));
        }
        if constraint_count > 1 {
            return Err(kdl_parsing_error!(
                "cannot have more than one constraint (eg. max_panes + min_panes)'".to_string(),
                layout_node
            ));
        }
        Ok(constraint.unwrap_or(LayoutConstraint::NoConstraint))
    }
    fn populate_one_swap_tiled_layout(
        &self,
        layout_node: &KdlNode,
    ) -> Result<TiledPaneLayout, ConfigError> {
        self.assert_valid_tab_properties(layout_node)?;
        let children_split_direction = self.parse_split_direction(layout_node)?;
        let mut child_floating_panes = vec![];
        let children = match kdl_children_nodes!(layout_node) {
            Some(children) => {
                let should_mark_external_children_index = true;
                self.parse_child_pane_nodes_for_tab(
                    children,
                    should_mark_external_children_index,
                    &mut child_floating_panes,
                )?
            },
            None => vec![],
        };
        let mut pane_layout = TiledPaneLayout {
            children_split_direction,
            children,
            ..Default::default()
        };
        if let Some(cwd) = self.cwd_prefix(self.parse_path(layout_node, "cwd")?.as_ref())? {
            pane_layout.add_cwd_to_layout(&cwd);
        }
        Ok(pane_layout)
    }
    fn populate_one_swap_tiled_layout_with_template(
        &self,
        layout_node: &KdlNode,
        tab_template: TiledPaneLayout,
        tab_template_kdl_node: KdlNode,
    ) -> Result<TiledPaneLayout, ConfigError> {
        let should_mark_external_children_index = true;
        let layout = self.parse_tab_node_with_template(
            layout_node,
            tab_template,
            vec![], // no floating_panes in swap tiled node
            should_mark_external_children_index,
            &tab_template_kdl_node,
        )?;
        Ok(layout.2)
    }
    fn populate_one_swap_floating_layout(
        &self,
        layout_node: &KdlNode,
    ) -> Result<Vec<FloatingPaneLayout>, ConfigError> {
        let mut floating_panes = vec![];
        self.assert_valid_tab_properties(layout_node)?;
        self.populate_floating_pane_children(layout_node, &mut floating_panes)?;
        if let Some(cwd_prefix) = self.cwd_prefix(None)? {
            for floating_pane in floating_panes.iter_mut() {
                floating_pane.add_cwd_to_layout(&cwd_prefix);
            }
        }
        Ok(floating_panes)
    }
    fn populate_one_swap_floating_layout_with_template(
        &self,
        layout_node: &KdlNode,
        tab_template: TiledPaneLayout,
        tab_template_floating_panes: Vec<FloatingPaneLayout>,
        tab_template_kdl_node: KdlNode,
    ) -> Result<Vec<FloatingPaneLayout>, ConfigError> {
        let should_mark_external_children_index = false;
        let layout = self.parse_tab_node_with_template(
            layout_node,
            tab_template,
            tab_template_floating_panes,
            should_mark_external_children_index,
            &tab_template_kdl_node,
        )?;
        Ok(layout.3)
    }
    fn layout_with_tabs(
        &self,
        tabs: Vec<(Option<String>, TiledPaneLayout, Vec<FloatingPaneLayout>)>,
        focused_tab_index: Option<usize>,
        swap_tiled_layouts: Vec<SwapTiledLayout>,
        swap_floating_layouts: Vec<SwapFloatingLayout>,
    ) -> Result<Layout, ConfigError> {
        let template = if let Some(new_tab_template) = &self.new_tab_template {
            Some(new_tab_template.clone())
        } else {
            Some(self.default_template()?.unwrap_or_default())
        };

        Ok(Layout {
            tabs,
            template,
            focused_tab_index: focused_tab_index.map(TabPosition::new),
            swap_tiled_layouts,
            swap_floating_layouts,
            ..Default::default()
        })
    }
    #[allow(clippy::too_many_arguments)]
    fn layout_with_one_tab(
        &self,
        panes: Vec<TiledPaneLayout>,
        floating_panes: Vec<FloatingPaneLayout>,
        swap_tiled_layouts: Vec<SwapTiledLayout>,
        swap_floating_layouts: Vec<SwapFloatingLayout>,
        tab_name: Option<String>,
        split_direction: SplitDirection,
        hide_floating_panes: bool,
        has_layout_cwd: bool,
    ) -> Result<Layout, ConfigError> {
        let mut main_tab_layout = TiledPaneLayout {
            children: panes,
            children_split_direction: split_direction,
            hide_floating_panes,
            ..Default::default()
        };
        let mut floating_panes = floating_panes;
        // The implicit tab shares the layout's cwd. Apply it once to the
        // assembled tree, including template instances and floating panes.
        if let Some(cwd_prefix) = &self.global_cwd {
            main_tab_layout.add_cwd_to_layout(cwd_prefix);
            for floating_pane in floating_panes.iter_mut() {
                floating_pane.add_cwd_to_layout(cwd_prefix);
            }
        }
        // Check if any tab properties are specified that would require creating an explicit tab
        let has_tab_properties = tab_name.is_some()
            || split_direction != SplitDirection::default()
            || hide_floating_panes
            || has_layout_cwd;
        let tabs = if self.default_tab_template.is_none()
            && self.new_tab_template.is_none()
            && !has_tab_properties
        {
            // in this case, the layout will be created as the default template and we don't need
            // to explicitly place it in the first tab
            vec![]
        } else {
            vec![(tab_name, main_tab_layout.clone(), floating_panes.clone())]
        };
        let template = if let Some(new_tab) = &self.new_tab_template {
            new_tab.clone()
        } else if let Some(default) = self.default_template()? {
            // Top-level floating commands belong to the initial tab.
            default
        } else {
            (main_tab_layout, floating_panes)
        };
        // create a layout with one tab that has these child panes
        Ok(Layout {
            tabs,
            template: Some(template),
            swap_tiled_layouts,
            swap_floating_layouts,
            ..Default::default()
        })
    }
    #[allow(clippy::too_many_arguments)]
    fn layout_with_one_pane(
        &self,
        child_floating_panes: Vec<FloatingPaneLayout>,
        swap_tiled_layouts: Vec<SwapTiledLayout>,
        swap_floating_layouts: Vec<SwapFloatingLayout>,
        tab_name: Option<String>,
        split_direction: Option<SplitDirection>,
        hide_floating_panes: Option<bool>,
        has_layout_cwd: bool,
    ) -> Result<Layout, ConfigError> {
        // Keep the startup panes separate when the author provided a template for
        // subsequent tabs. With no startup content the template itself opens first.
        let default = self.default_template()?;
        let (initial, template) = if child_floating_panes.is_empty() {
            // Even horizontal and false can override the declared template on the first tab.
            let template = if split_direction.is_some() || hide_floating_panes.is_some() {
                self.new_tab_template.clone()
            } else {
                None
            };
            (self.new_tab_template.clone().or(default), template)
        } else {
            let template = self.new_tab_template.clone().or_else(|| default.clone());
            (default, template)
        };
        let mut child_floating_panes = child_floating_panes;
        let inherits_cwd = initial.is_none();
        let (mut tiled, mut floating) = initial.unwrap_or_default();
        if let Some(direction) = split_direction {
            tiled.children_split_direction = direction;
        }
        if let Some(hidden) = hide_floating_panes {
            tiled.hide_floating_panes = hidden;
        }
        if let Some(cwd) = &self.global_cwd {
            // Parsed templates already carry their own resolved directory.
            if inherits_cwd {
                tiled.add_cwd_to_layout(cwd);
            }
            for pane in &mut child_floating_panes {
                pane.add_cwd_to_layout(cwd);
            }
        }
        floating.extend(child_floating_panes);
        let explicit = template.is_some()
            || tab_name.is_some()
            || split_direction.unwrap_or_default() != SplitDirection::default()
            || hide_floating_panes.unwrap_or(false)
            || has_layout_cwd;
        let (tabs, template) = if explicit {
            let template = template.unwrap_or_else(|| (tiled.clone(), floating.clone()));
            (vec![(tab_name, tiled, floating)], template)
        } else {
            (vec![], (tiled, floating))
        };
        Ok(Layout {
            tabs,
            template: Some(template),
            swap_tiled_layouts,
            swap_floating_layouts,
            ..Default::default()
        })
    }
    fn populate_layout_child(
        &mut self,
        child: &KdlNode,
        child_tabs: &mut Vec<(
            bool,
            Option<String>,
            TiledPaneLayout,
            Vec<FloatingPaneLayout>,
        )>,
        child_panes: &mut Vec<TiledPaneLayout>,
        child_floating_panes: &mut Vec<FloatingPaneLayout>,
    ) -> Result<(), ConfigError> {
        let child_name = kdl_name!(child);
        if (child_name == "pane" || child_name == "floating_panes") && !child_tabs.is_empty() {
            return Err(ConfigError::new_layout_kdl_error(
                "Cannot have both tabs and panes in the same node".into(),
                child.span().offset(),
                child.span().len(),
            ));
        }
        if child_name == "pane" {
            let is_part_of_stack = false;
            child_panes.push(self.parse_pane_node(child, is_part_of_stack)?);
        } else if child_name == "floating_panes" {
            self.populate_floating_pane_children(child, child_floating_panes)?;
        } else if child_name == "tab" {
            if !child_panes.is_empty() || !child_floating_panes.is_empty() {
                return Err(ConfigError::new_layout_kdl_error(
                    "Cannot have both tabs and panes in the same node".into(),
                    child.span().offset(),
                    child.span().len(),
                ));
            }
            match &self.default_tab_template {
                Some((
                    default_tab_template,
                    default_tab_template_floating_panes,
                    default_tab_template_kdl_node,
                )) => {
                    let default_tab_template = default_tab_template.clone();
                    let should_mark_external_children_index = false;
                    child_tabs.push(self.parse_tab_node_with_template(
                        child,
                        default_tab_template,
                        default_tab_template_floating_panes.clone(),
                        should_mark_external_children_index,
                        default_tab_template_kdl_node,
                    )?);
                },
                None => {
                    child_tabs.push(self.parse_tab_node(child)?);
                },
            }
        } else if let Some((tab_template, tab_template_floating_panes, tab_template_kdl_node)) =
            self.tab_templates.get(child_name).cloned()
        {
            if !child_panes.is_empty() || !child_floating_panes.is_empty() {
                return Err(ConfigError::new_layout_kdl_error(
                    "Cannot have both tabs and panes in the same node".into(),
                    child.span().offset(),
                    child.span().len(),
                ));
            }
            let should_mark_external_children_index = false;
            child_tabs.push(self.parse_tab_node_with_template(
                child,
                tab_template,
                tab_template_floating_panes,
                should_mark_external_children_index,
                &tab_template_kdl_node,
            )?);
        } else if let Some((pane_template, pane_template_kdl_node)) =
            self.pane_templates.get(child_name).cloned()
        {
            if !child_tabs.is_empty() {
                return Err(ConfigError::new_layout_kdl_error(
                    "Cannot have both tabs and panes in the same node".into(),
                    child.span().offset(),
                    child.span().len(),
                ));
            }
            let should_mark_external_children_index = false;
            let pane_template = self.parse_pane_node_with_template(
                child,
                pane_template,
                should_mark_external_children_index,
                &pane_template_kdl_node,
            )?;
            child_panes.push(pane_template);
        } else if !self.is_a_reserved_word(child_name) {
            return Err(ConfigError::new_layout_kdl_error(
                format!("Unknown layout node: '{}'", child_name),
                child.span().offset(),
                child.span().len(),
            ));
        }
        Ok(())
    }
    fn populate_floating_pane_children(
        &self,
        child: &KdlNode,
        child_floating_panes: &mut Vec<FloatingPaneLayout>,
    ) -> Result<(), ConfigError> {
        if let Some(children) = kdl_children_nodes!(child) {
            for child in children {
                if kdl_name!(child) == "pane" {
                    let pane_node = self.parse_floating_pane_node(child)?;
                    child_floating_panes.push(pane_node);
                } else if let Some((pane_template, pane_template_kdl_node)) =
                    self.pane_templates.get(kdl_name!(child)).cloned()
                {
                    let pane_node = self.parse_floating_pane_node_with_template(
                        child,
                        pane_template,
                        &pane_template_kdl_node,
                    )?;
                    child_floating_panes.push(pane_node);
                } else {
                    return Err(ConfigError::new_layout_kdl_error(
                        format!(
                            "floating_panes can only contain pane nodes, found: {}",
                            kdl_name!(child)
                        ),
                        child.span().offset(),
                        child.span().len(),
                    ));
                }
            }
        };
        Ok(())
    }
    pub fn parse_external_swap_layouts(
        &mut self,
        raw_swap_layouts: &str,
        mut existing_layout: Layout,
    ) -> Result<Layout, ConfigError> {
        let kdl_swap_layout: KdlDocument = raw_swap_layouts.parse()?;
        let mut swap_tiled_layouts = vec![];
        let mut swap_floating_layouts = vec![];

        for node in kdl_swap_layout.nodes() {
            let node_name = kdl_name!(node);
            if node_name == "swap_floating_layout"
                || node_name == "swap_tiled_layout"
                || node_name == "tab_template"
                || node_name == "pane_template"
            {
                continue;
            } else if node_name == "layout" {
                Err(ConfigError::new_layout_kdl_error(
                    "Swap layouts should not have their own layout node".into(),
                    node.span().offset(),
                    node.span().len(),
                ))?;
            } else if self.is_a_reserved_word(node_name) {
                Err(ConfigError::new_layout_kdl_error(
                    format!(
                        "Swap layouts should not contain bare nodes of type: {}",
                        node_name
                    ),
                    node.span().offset(),
                    node.span().len(),
                ))?;
            }
        }

        self.populate_pane_templates(kdl_swap_layout.nodes(), &kdl_swap_layout)?;
        self.populate_tab_templates(kdl_swap_layout.nodes())?;
        self.populate_swap_tiled_layouts(kdl_swap_layout.nodes(), &mut swap_tiled_layouts)?;
        self.populate_swap_floating_layouts(kdl_swap_layout.nodes(), &mut swap_floating_layouts)?;

        existing_layout
            .swap_tiled_layouts
            .append(&mut swap_tiled_layouts);
        existing_layout
            .swap_floating_layouts
            .append(&mut swap_floating_layouts);
        if let Some(node) = kdl_swap_layout.nodes().first() {
            self.validate_expanded_layout(&existing_layout, node)?;
        }
        Ok(existing_layout)
    }
    pub fn parse(&mut self) -> Result<Layout, ConfigError> {
        let kdl_layout: KdlDocument = self.raw_layout.parse()?;
        let layout_node = kdl_layout
            .nodes()
            .iter()
            .find(|n| kdl_name!(n) == "layout")
            .ok_or(ConfigError::new_layout_kdl_error(
                "No layout found".into(),
                kdl_layout.span().offset(),
                kdl_layout.span().len(),
            ))?;
        let has_multiple_layout_nodes = kdl_layout
            .nodes()
            .iter()
            .filter(|n| kdl_name!(n) == "layout")
            .count()
            > 1;
        let mut non_layout_nodes_in_root = kdl_layout
            .nodes()
            .iter()
            .filter(|n| kdl_name!(n) != "layout" && self.is_a_reserved_word(kdl_name!(n)));
        if let Some(first_non_layout_node) = non_layout_nodes_in_root.next() {
            return Err(ConfigError::new_layout_kdl_error(
                "This node should be inside the main \"layout\" node".into(),
                first_non_layout_node.span().offset(),
                first_non_layout_node.span().len(),
            ));
        }
        if has_multiple_layout_nodes {
            return Err(ConfigError::new_layout_kdl_error(
                "Only one layout node per file allowed".into(),
                kdl_layout.span().offset(),
                kdl_layout.span().len(),
            ));
        }
        let mut child_tabs = vec![];
        let mut child_panes = vec![];
        let mut child_floating_panes = vec![];
        let mut swap_tiled_layouts = vec![];
        let mut swap_floating_layouts = vec![];
        self.populate_global_cwd(layout_node)?;
        if let Some(children) = kdl_children_nodes!(layout_node) {
            self.populate_pane_templates(children, &kdl_layout)?;
            self.populate_tab_templates(children)?;
            self.populate_swap_tiled_layouts(children, &mut swap_tiled_layouts)?;
            self.populate_swap_floating_layouts(children, &mut swap_floating_layouts)?;
            for child in children {
                self.populate_layout_child(
                    child,
                    &mut child_tabs,
                    &mut child_panes,
                    &mut child_floating_panes,
                )?;
            }
        }
        let layout = if !child_tabs.is_empty() {
            // Check if layout_node has tab properties when there are explicit tabs
            let layout_has_tab_name =
                kdl_get_string_property_or_child_value!(layout_node, "name").is_some();
            let layout_has_split_direction =
                kdl_get_string_property_or_child_value_with_error!(layout_node, "split_direction")
                    .is_some();
            let layout_has_hide_floating =
                kdl_get_bool_property_or_child_value!(layout_node, "hide_floating_panes").is_some();

            if layout_has_tab_name {
                return Err(ConfigError::new_layout_kdl_error(
                    "The 'name' property on the layout node is treated as a tab name and cannot be used when there are explicit tab nodes. To name individual tabs, use: tab name=\"my-tab\" { ... }".into(),
                    layout_node.span().offset(),
                    layout_node.span().len(),
                ));
            }
            if layout_has_split_direction {
                return Err(ConfigError::new_layout_kdl_error(
                    "The 'split_direction' property on the layout node is treated as a tab property and cannot be used when there are explicit tab nodes. To set split direction, place it on individual tab nodes: tab split_direction=\"vertical\" { ... }".into(),
                    layout_node.span().offset(),
                    layout_node.span().len(),
                ));
            }
            if layout_has_hide_floating {
                return Err(ConfigError::new_layout_kdl_error(
                    "The 'hide_floating_panes' property on the layout node is treated as a tab property and cannot be used when there are explicit tab nodes. To hide floating panes, place it on individual tab nodes: tab hide_floating_panes=true { ... }".into(),
                    layout_node.span().offset(),
                    layout_node.span().len(),
                ));
            }

            let has_more_than_one_focused_tab = child_tabs
                .iter()
                .filter(|(is_focused, _, _, _)| *is_focused)
                .count()
                > 1;
            if has_more_than_one_focused_tab {
                return Err(ConfigError::new_layout_kdl_error(
                    "Only one tab can be focused".into(),
                    kdl_layout.span().offset(),
                    kdl_layout.span().len(),
                ));
            }
            let focused_tab_index = child_tabs
                .iter()
                .position(|(is_focused, _, _, _)| *is_focused);
            let child_tabs: Vec<(Option<String>, TiledPaneLayout, Vec<FloatingPaneLayout>)> =
                child_tabs
                    .drain(..)
                    .map(
                        |(_is_focused, tab_name, pane_layout, floating_panes_layout)| {
                            (tab_name, pane_layout, floating_panes_layout)
                        },
                    )
                    .collect();
            self.layout_with_tabs(
                child_tabs,
                focused_tab_index,
                swap_tiled_layouts,
                swap_floating_layouts,
            )?
        } else if !child_panes.is_empty() {
            // Extract tab properties from layout_node
            let tab_name =
                kdl_get_string_property_or_child_value!(layout_node, "name").map(|s| s.to_string());
            let split_direction = self.parse_split_direction(layout_node)?;
            let hide_floating_panes =
                kdl_get_bool_property_or_child_value!(layout_node, "hide_floating_panes")
                    .unwrap_or(false);
            let tab_cwd = self.parse_path(layout_node, "cwd")?;

            self.layout_with_one_tab(
                child_panes,
                child_floating_panes,
                swap_tiled_layouts,
                swap_floating_layouts,
                tab_name,
                split_direction,
                hide_floating_panes,
                tab_cwd.is_some(),
            )?
        } else {
            // Extract tab properties for layout_with_one_pane case
            let tab_name =
                kdl_get_string_property_or_child_value!(layout_node, "name").map(|s| s.to_string());
            let split_direction =
                kdl_get_string_property_or_child_value_with_error!(layout_node, "split_direction")
                    .map(|_| self.parse_split_direction(layout_node))
                    .transpose()?;
            let hide_floating_panes = kdl_get_bool_property_or_child_value_with_error!(
                layout_node,
                "hide_floating_panes"
            );
            let tab_cwd = self.parse_path(layout_node, "cwd")?;

            self.layout_with_one_pane(
                child_floating_panes,
                swap_tiled_layouts,
                swap_floating_layouts,
                tab_name,
                split_direction,
                hide_floating_panes,
                tab_cwd.is_some(),
            )?
        };
        let mut bytes = 0;
        let explicit_tabs = layout
            .tabs
            .iter()
            .map(|(_, tiled, floating)| (tiled, floating));
        let implicit_tab = layout.template.as_ref().filter(|_| layout.tabs.is_empty());
        for (tiled, floating) in
            explicit_tabs.chain(implicit_tab.map(|(tiled, floating)| (tiled, floating)))
        {
            bytes += yinz_types::input::layout::layout_metadata_bytes(tiled, floating)
                .map_err(|reason| kdl_parsing_error!(reason.to_owned(), layout_node))?;
        }
        if bytes > yinz_types::data::MAX_SESSION_METADATA_BYTES {
            return Err(kdl_parsing_error!(
                "session pane metadata exceeds 4 MiB".to_owned(),
                layout_node
            ));
        }
        self.validate_expanded_layout(&layout, layout_node)?;
        Ok(layout)
    }
}
