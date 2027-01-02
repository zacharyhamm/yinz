//! The words for sections, modes, hooks and actions. The host's catalog holds those for settings.

use yinz_plugin_sdk::types::configuration::{
    timing, Node, APPEARANCE, CLIPBOARD, KEYBOARD, MOUSE, PLUGINS, SHELL,
};

/// A configured name with its label and explanation.
pub(super) struct Named {
    pub name: &'static str,
    pub label: &'static str,
    pub help: &'static str,
}

pub(super) const fn named(name: &'static str, label: &'static str, help: &'static str) -> Named {
    Named { name, label, help }
}

fn find(table: &'static [Named], name: &str) -> Option<&'static Named> {
    table.iter().find(|entry| entry.name == name)
}

pub(super) struct Section {
    pub name: &'static str,
    pub label: &'static str,
    pub category: &'static str,
    pub help: &'static str,
    /// What one entry is called.
    pub entry: &'static str,
    /// Whether its category lists it above the settings.
    pub first: bool,
}

/// Every section that an inspection can name, in display order.
// One entry per block keeps this readable as a table.
#[rustfmt::skip]
pub(super) const SECTIONS: [Section; 10] = [
    Section {
        name: "keybinds", label: "Key bindings", category: KEYBOARD, entry: "Input mode", first: true,
        help: "Choose what each key does in every input mode.",
    },
    Section {
        name: "context_menu", label: "Context menu", category: MOUSE, entry: "Menu item", first: false,
        help: "Items of the right-click menu in a pane, in order.",
    },
    Section {
        name: "env", label: "Environment variables", category: SHELL, entry: "Environment variable",
        first: false,
        help: "Variables for Yinz and the programs it starts.",
    },
    Section {
        name: "plugins", label: "Plugin list", category: PLUGINS, entry: "Plugin", first: true,
        help: "Plugins by name, with their location and options.",
    },
    Section {
        name: "load_plugins", label: "Background plugins", category: PLUGINS,
        entry: "Background plugin", first: true,
        help: "Plugins that run for the whole session, even without a pane.",
    },
    Section {
        name: "hooks", label: "Hooks", category: PLUGINS, entry: "Hook", first: true,
        help: "Plugins that react to events, such as an agent that needs an answer.",
    },
    Section {
        name: "overlay_tab_plugins", label: "Overlay tabs", category: PLUGINS, entry: "Overlay tab",
        first: true,
        help: "Plugins that share one overlay, each on its own tab, in order.",
    },
    Section {
        name: "plugin_text_sizes", label: "Plugin text sizes", category: PLUGINS,
        entry: "Plugin text size", first: true,
        help: "Text size of tiled and floating plugin panes in Yinz's own window. Overlays do not use it.",
    },
    Section {
        name: "plugin_runners", label: "Plugin runners", category: PLUGINS, entry: "Plugin runner",
        first: true,
        help: "Programs that run the plugins which ask for them by name.",
    },
    Section {
        name: "themes", label: "Theme colors", category: APPEARANCE, entry: "Theme", first: false,
        help: "Create a theme or change the colors of one.",
    },
];

pub(super) fn section(name: &str) -> Option<&'static Section> {
    SECTIONS.iter().find(|section| section.name == name)
}

/// Other words that find a category, a section or a setting. They are what users call it where its
/// name and explanation do not say so.
#[rustfmt::skip]
pub(super) const SYNONYMS: &[(&str, &[&str])] = &[
    (APPEARANCE, &["colors", "look"]),
    (CLIPBOARD, &["clipboard", "paste", "selection"]),
    (KEYBOARD, &["shortcuts"]),
    (PLUGINS, &["extensions"]),

    ("keybinds", &[
        "keybindings", "keybinding", "shortcuts", "hotkeys", "keys", "keymap", "remap", "rebind",
        "leader", "prefix",
    ]),
    ("env", &["environment", "env vars"]),
    ("plugins", &["plugin aliases"]),
    ("load_plugins", &["autostart"]),
    ("context_menu", &["right-click menu"]),
    ("themes", &["custom themes", "colour", "palette"]),

    ("theme", &["color scheme", "colour scheme"]),
    ("theme_dark", &["dark mode"]),
    ("theme_light", &["light mode"]),
    ("explicit_theme_hue", &["appearance"]),
    ("pane_frames", &["borders", "outline"]),
    ("pane_frame_style", &["borders", "outline"]),
    ("ui.rounded_corners", &["borders"]),
    ("background_opacity", &["transparency", "translucent"]),
    ("simplified_ui", &["powerline", "nerd font", "icons", "glyphs"]),
    ("support_kitty_graphics_protocol", &["graphics", "pictures"]),
    ("screensaver", &["screen saver"]),
    ("screensaver_idle_timeout", &["screen saver"]),
    ("disable_splash_screen", &["splash screen", "startup", "welcome"]),

    ("mouse_mode", &["click", "wheel"]),
    ("scroll_buffer_size", &["buffer"]),
    ("scrollback_editor", &["vim", "nano"]),
    ("auto_layout", &["arrange", "tiling"]),

    ("copy_command", &["clipboard", "pbcopy"]),
    ("copy_clipboard", &["clipboard", "osc 52"]),
    ("copy_on_select", &["clipboard"]),
    ("osc8_hyperlinks", &["urls"]),
    ("notification_position", &["toast", "popup", "alerts"]),
    ("notification_timeout", &["toast", "popup", "alerts", "duration"]),
    ("host_notification_protocol", &["alerts", "sound", "beep"]),
    ("visual_bell", &["sound", "beep", "flash"]),

    ("default_shell", &["bash"]),
    ("default_cwd", &["working directory", "cwd", "home directory", "startup"]),
    ("default_layout", &["startup"]),
    ("default_mode", &["startup"]),

    ("on_force_close", &["exit", "sighup"]),
    ("mirror_session", &["share", "multiplayer", "collaborate"]),
    ("session_serialization", &["autosave", "resurrect", "persist"]),
    ("serialization_interval", &["autosave"]),
    ("detachable_panes", &["crash", "survive"]),

    ("plugins.agent-service.model", &["llm"]),
    ("plugins.agent-service.api_key_env", &["openai", "token"]),

    ("terminal.font", &["typeface"]),
    ("terminal.font_size", &["text size", "zoom"]),
    ("terminal.line_height", &["line spacing"]),
    ("terminal.cell_width", &["letter spacing"]),

    ("terminal.opacity", &["transparency", "translucent"]),
    ("terminal.opacity_mode", &["transparency"]),
    ("terminal.blur", &["transparency", "frosted glass"]),
    ("terminal.background_image", &["wallpaper", "picture"]),
    ("terminal.remote_background_images", &["wallpaper", "picture", "server"]),
    ("terminal.padding", &["margin"]),
    ("terminal.cursor_style", &["caret"]),
    ("terminal.minimum_contrast", &["accessibility", "readable"]),

    ("terminal.startup_mode", &["startup"]),
    ("terminal.scroll_animation_duration", &["scroll speed"]),
    ("terminal.scroll_momentum", &["inertia", "kinetic"]),
    ("terminal.bookmark_swipe", &["animation"]),
    ("terminal.macos_option_as_alt", &["mac", "meta key"]),
    ("terminal.predictive_echo", &["latency", "lag", "mosh"]),
    ("terminal.remote_transport", &["latency", "mosh", "ssh", "udp"]),

    ("web.enabled", &["mobile"]),
];

pub(super) fn synonyms(name: &str) -> &'static [&'static str] {
    let found = SYNONYMS.iter().find(|(known, _)| *known == name);
    found.map_or(&[], |(_, words)| words)
}

/// Input modes. The explanation says when the mode's keys work.
pub(super) const MODES: [Named; 17] = [
    named(
        "normal",
        "Normal",
        "The usual mode. All other keys go to the program.",
    ),
    named(
        "locked",
        "Locked",
        "Keys go to the program, except the few that are bound here.",
    ),
    named("pane", "Pane", "Open, close and move between panes."),
    named("tab", "Tab", "Open, close and move between tabs."),
    named("resize", "Resize", "Make panes larger or smaller."),
    named("move", "Move", "Move panes to another place in the tab."),
    named("scroll", "Scroll", "Read the history of a pane."),
    named(
        "entersearch",
        "Enter search",
        "While you type what to search for.",
    ),
    named(
        "search",
        "Search",
        "Go through the search results in a pane.",
    ),
    named(
        "select",
        "Select",
        "Select text in a pane with the keyboard.",
    ),
    named("session", "Session", "Detach and manage the session."),
    named(
        "notifications",
        "Notifications",
        "Browse notifications where they appear.",
    ),
    named("agent", "Agent", "Start and find coding agents."),
    named("renametab", "Rename tab", "While you type a tab name."),
    named("renamepane", "Rename pane", "While you type a pane name."),
    named("tmux", "Tmux", "Shortcuts that work like those of tmux."),
    named(
        "prompt",
        "Prompt",
        "Not used by Yinz. You can bind a key that switches to it.",
    ),
];

pub(super) fn mode(name: &str) -> Option<&'static Named> {
    find(&MODES, &name.to_ascii_lowercase())
}

/// Hooks run plugins, never commands.
pub(super) const HOOKS: [Named; 8] = [
    named(
        "agent_exit",
        "Agent exited",
        "Plugin that opens in place of an agent's pane when the agent exits.",
    ),
    named(
        "agent_start",
        "Agent started",
        "Plugin to tell when an agent starts in a pane.",
    ),
    named(
        "agent_waiting",
        "Agent waiting",
        "Plugin to tell when an agent needs permission or an answer.",
    ),
    named(
        "agent_idle",
        "Agent finished",
        "Plugin to tell when an agent ends its turn.",
    ),
    named(
        "pane_exit",
        "Command exited",
        "Plugin to tell when a command that has its own pane exits.",
    ),
    named(
        "session_start",
        "Session started",
        "Plugin to tell when the first client connects to a new session.",
    ),
    named(
        "context_menu",
        "Right-click menu",
        "Plugin that builds the menu from your menu items.",
    ),
    named(
        "notification",
        "Notification",
        "Plugin that decides which notifications you get.",
    ),
];

pub(super) fn hook(name: &str) -> Option<&'static Named> {
    find(&HOOKS, name)
}

/// Every action that a key or a menu item can run, by topic.
#[rustfmt::skip]
pub(super) const ACTIONS: [Named; 109] = [
    named("NewPane", "New pane", "Split this pane to the side or below, stack a new one, or open it where there is most room."),
    named("CloseFocus", "Close pane", "Close the focused pane and the program in it."),
    named("MoveFocus", "Move focus", "Focus the next pane in a direction."),
    named("MoveFocusOrTab", "Move focus or tab", "Focus the next pane in a direction, or the next tab at the edge."),
    named("FocusNextPane", "Next pane", "Focus the next pane of the tab."),
    named("FocusPreviousPane", "Previous pane", "Focus the previous pane of the tab."),
    named("FocusLastPane", "Last pane", "Focus the pane you used before this one."),
    named("SwitchFocus", "Cycle panes", "Focus each pane of the tab in turn."),
    named("ToggleFocusFullscreen", "Fullscreen pane", "Let the focused pane fill the tab, or restore it."),
    named("ToggleFocusNoUiFullscreen", "Fullscreen without bars", "Let the focused pane cover the tab bar and status bar too, or restore it."),
    named("Resize", "Resize pane", "Make the focused pane larger or smaller, on all sides or on one."),
    named("MovePane", "Move pane", "Swap the focused pane with the next one in a direction."),
    named("MovePaneBackwards", "Move pane back", "Swap the focused pane with the one before it."),
    named("TogglePaneEmbedOrFloating", "Float or embed pane", "Lift the focused pane out of the layout, or put it back."),
    named("ToggleFloatingPanes", "Toggle floating panes", "Show or hide the floating panes of the tab. Opens one if there is none."),
    named("ShowFloatingPanes", "Show floating panes", "Show the floating panes of the tab."),
    named("HideFloatingPanes", "Hide floating panes", "Hide the floating panes of the tab."),
    named("TogglePanePinned", "Pin pane", "Keep the focused floating pane on top, or stop doing so."),
    named("TogglePaneFrames", "Toggle pane frames", "Show or hide the borders and titles of panes."),
    named("SetPaneFrameStyle", "Set frame style", "Draw full borders, only titles or nothing around panes."),
    named("TogglePaneInGroup", "Select pane", "Add the focused pane to the panes that you act on together, or take it out."),
    named("ToggleGroupMarking", "Select panes by focus", "Add every pane you focus to the panes that you act on together."),
    named("PaneNameInput", "Type pane name", "Pass what you type to the pane's name. Used in the Rename pane mode."),
    named("UndoRenamePane", "Undo pane name", "Drop a name that you are typing for the pane."),
    named("BreakPane", "Pane to new tab", "Move the focused pane to a tab of its own."),
    named("BreakPaneRight", "Pane to right tab", "Move the focused pane to the tab on the right."),
    named("BreakPaneLeft", "Pane to left tab", "Move the focused pane to the tab on the left."),
    named("FocusPaneTabs", "Focus pane tabs", "Focus the tabs at the top of a pane that holds several plugins."),
    named("PreviousPaneTab", "Previous pane tab", "Show the previous plugin in a pane that holds several."),
    named("NextPaneTab", "Next pane tab", "Show the next plugin in a pane that holds several."),
    named("PreviousSwapLayout", "Previous layout", "Arrange the panes as in the previous layout."),
    named("NextSwapLayout", "Next layout", "Arrange the panes as in the next layout."),
    named("OverrideLayout", "Apply layout", "Replace the panes of the session's tabs with a layout from a file."),
    named("Clear", "Clear pane", "Erase the screen and history of the focused pane."),
    named("EditScrollback", "Edit scrollback", "Open the history of the focused pane in your editor."),
    named("DumpScreen", "Save screen to file", "Write the visible text of the focused pane to a file."),
    named("DumpLayout", "Print layout", "Write the current layout to the client's log. Mainly for the command line."),
    named("Write", "Send bytes", "Send bytes to the focused pane, as numbers from 0 to 255."),
    named("WriteChars", "Send text", "Type text into the focused pane."),
    named("Run", "Run command", "Run a command in a new pane."),
    named("NewTab", "New tab", "Open a tab, if you like with a name, folder and layout."),
    named("CloseTab", "Close tab", "Close the tab and every pane in it."),
    named("GoToNextTab", "Next tab", "Go to the tab on the right."),
    named("GoToPreviousTab", "Previous tab", "Go to the tab on the left."),
    named("GoToTab", "Go to tab", "Go to a tab by its number, counted over all groups."),
    named("ToggleTab", "Last tab", "Go back to the tab you used before this one."),
    named("MoveTab", "Move tab", "Move the tab to the left or right."),
    named("TabNameInput", "Type tab name", "Pass what you type to the tab's name. Used in the Rename tab mode."),
    named("UndoRenameTab", "Undo tab name", "Drop a name that you are typing for the tab."),
    named("ToggleActiveSyncTab", "Type in all panes", "Send what you type to every pane of the tab, or stop doing so."),
    named("NewTabGroup", "New tab group", "Create a group of tabs with a new tab in it."),
    named("GoToNextTabGroup", "Next tab group", "Go to the group on the right."),
    named("GoToPreviousTabGroup", "Previous tab group", "Go to the group on the left."),
    named("GoToTabInGroup", "Go to group tab", "Go to a tab of this group by its number."),
    named("MovePaneToNextTabGroup", "Pane to next group", "Move the focused pane to the group on the right and follow it."),
    named("MovePaneToPreviousTabGroup", "Pane to previous group", "Move the focused pane to the group on the left and follow it."),
    named("SwitchTabGroup", "Go to tab group", "Go to a group by its ID. yinz action list-tab-groups shows the IDs."),
    named("RenameTabGroup", "Rename tab group", "Give the group with this ID another name."),
    named("CloseTabGroup", "Close tab group", "Close every tab of the group with this ID."),
    named("ScrollUp", "Scroll up", "Go up in the history of the focused pane."),
    named("ScrollDown", "Scroll down", "Go down in the history of the focused pane."),
    named("PageScrollUp", "Page up", "Go up one page in the history."),
    named("PageScrollDown", "Page down", "Go down one page in the history."),
    named("HalfPageScrollUp", "Half page up", "Go up half a page in the history."),
    named("HalfPageScrollDown", "Half page down", "Go down half a page in the history."),
    named("ScrollToTop", "Scroll to top", "Go to the start of the history."),
    named("ScrollToBottom", "Scroll to bottom", "Go to the newest output."),
    named("ScrollToPreviousPrompt", "Previous command", "Scroll to the command before. Your shell must mark its commands."),
    named("ScrollToNextPrompt", "Next command", "Scroll to the command after. Your shell must mark its commands."),
    named("PanPane", "Pan pane", "Show another part of a pane that is larger than your window."),
    named("FollowPaneCursor", "Follow cursor", "Stop panning and keep the cursor in view."),
    named("Search", "Next search result", "Go to the next search result down or up."),
    named("SearchInput", "Type search text", "Pass what you type to the search. Used in the Enter search mode."),
    named("SearchToggleOption", "Toggle search option", "Switch case sensitivity, whole words or wrapping on or off."),
    named("Copy", "Copy", "Copy the selected text."),
    named("CopyLastCommandOutput", "Copy command output", "Copy what the last command printed. Your shell must mark its commands."),
    named("SelectCommandAtScrollPosition", "Select command", "Select the command at the top of the pane, with its output."),
    named("MoveTextSelection", "Extend selection", "Make the text selection larger or smaller in a direction."),
    named("SwapTextSelectionEnds", "Swap selection ends", "Continue at the other end of the text selection."),
    named("SwitchToMode", "Switch mode", "Go to another input mode, where other keys work."),
    named("ToggleCommandPalette", "Command palette", "Open or close the command palette."),
    named("OpenAgents", "Find agent", "Open the command palette with the list of agents."),
    named("OpenSessions", "Find session", "Open the command palette with the list of sessions."),
    named("RunMacro", "Run macro", "Run a macro of your configuration by its name."),
    named("SwitchSession", "Switch session", "Go to another session by name. Creates it if it does not exist."),
    named("RenameSession", "Rename session", "Give this session another name."),
    named("Detach", "Detach", "Leave the session. Its programs keep running."),
    named("Quit", "Quit", "Leave the session, and end it if you are the last one in it."),
    named("FocusHostSession", "Outer session", "Send keys to the session around this one, if Yinz runs inside Yinz."),
    named("FocusGuestSession", "Inner session", "Send keys to the Yinz session that runs in the focused pane."),
    named("ToggleHostFullscreen", "Fullscreen inner session", "Let this session fill the session around it, or restore its pane."),
    named("LaunchOrFocusPlugin", "Open plugin", "Open a plugin, or focus it if it is already open."),
    named("LaunchPlugin", "Open new plugin copy", "Open a plugin, even if it is already open."),
    named("MessagePlugin", "Message plugin", "Send a message to a plugin, and start the plugin if needed."),
    named("MessagePluginId", "Message running plugin", "Send a message to one running copy of a plugin by its ID."),
    named("Notify", "Show notification", "Show a text as a notification."),
    named("ActivateLastNotification", "Open last notification", "Go to the pane that sent the newest notification."),
    named("ReturnFromNotification", "Back from notification", "Go back to the pane you used before you opened a notification."),
    named("ActivateNotification", "Open notification", "Go to the pane that sent the selected notification."),
    named("MoveNotificationSelection", "Select notification", "Select the notification above or below."),
    named("ToggleNotificationDetail", "Full notification", "Show the whole text of the selected notification, or shorten it."),
    named("ToggleTheme", "Toggle dark mode", "Switch between your dark and your light theme."),
    named("SetDarkTheme", "Use dark theme", "Switch to your dark theme."),
    named("SetLightTheme", "Use light theme", "Switch to your light theme."),
    named("ToggleMouseMode", "Toggle mouse support", "Let Yinz use the mouse, or leave it to your terminal."),
    named("NoOp", "Do nothing", "Turn a key off, so that neither Yinz nor the program gets it."),
    named("Confirm", "Confirm (unused)", "Has no effect. Older configurations can still name it."),
    named("Deny", "Deny (unused)", "Has no effect either. Older configurations can still name it."),
    named("ToggleMother", "Toggle Mother (unused)", "Has no effect now. It belonged to an older version of Yinz."),
];

/// Actions that the parser accepts for old configurations and that do nothing. Do not offer them.
pub(super) const RETIRED: [&str; 3] = ["Confirm", "Deny", "ToggleMother"];

pub(super) fn action(name: &str) -> Option<&'static Named> {
    find(&ACTIONS, name)
}

/// Plugins that ship with Yinz, by the name after `yinz:`.
#[rustfmt::skip]
pub(super) const PLUGINS_BUILT_IN: [Named; 22] = [
    named("tab-bar", "Tab bar", "Shows the tabs and tab groups of the session."),
    named("status-bar", "Status bar", "Shows the input mode, its keys and the state of your agents."),
    named("compact-bar", "Compact bar", "Shows the tabs and the input mode on a single line."),
    named("strider", "File browser", "Browses files and folders, and opens them."),
    named("file-finder", "File finder", "Finds a file by name and opens it."),
    named("configuration", "Setup", "Pane with key binding presets and the first-run setup."),
    named("configuration-palette", "Configuration pages", "Adds these configuration pages to the command palette."),
    named("session-palette", "Session pages", "Adds sessions to the command palette."),
    named("layout-palette", "Layout pages", "Adds layouts to the command palette."),
    named("plugin-palette", "Plugin pages", "Adds running plugins to the command palette."),
    named("new-agent", "Agent launcher", "Starts, forks and duplicates coding agents."),
    named("agent-service", "Agent service", "Keeps track of agents and records their runs."),
    named("agent-policy", "Agent notices", "Notifies you when an agent waits for you."),
    named("agent-exit", "Agent exit", "Offers to restart or close the pane of an agent that has exited."),
    named("project-store", "Project store", "Keeps your projects and the archive of agent runs."),
    named("context-menu", "Menu builder", "Builds the right-click menu of a pane."),
    named("multiple-select", "Pane selection", "Acts on all the panes that you selected."),
    named("quit-confirmation", "Quit question", "Asks before Yinz quits."),
    named("link", "Links", "Highlights file paths in panes and opens the ones you click."),
    named("web", "Web app", "Serves the web app that shows your agents on a phone."),
    named("host-command", "Host commands", "Runs commands that the yinz command line sends."),
    named("shared-test", "Shared plugin test", "Tests plugins that all clients share. For Yinz developers."),
];

pub(super) fn built_in(tag: &str) -> Option<&'static Named> {
    find(&PLUGINS_BUILT_IN, tag)
}

/// `New pane` or, where a value says more, `Move focus: left`.
pub(super) fn action_label(node: &Node) -> String {
    let label = match action(&node.name) {
        Some(action) => action.label.to_owned(),
        None => words(&node.name),
    };
    // These take the byte that starts the input.
    if node.name.ends_with("NameInput") || node.name == "SearchInput" {
        return label;
    }
    let value = match node.arguments.first() {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(serde_json::Value::Number(number)) => number.to_string(),
        _ => return label,
    };
    let value = first_value(&node.name, &value).unwrap_or(value);
    if value.trim().is_empty() {
        return label;
    }
    format!("{label}: {value}")
}

/// What messages call the first value of an action if its form does not show the value itself, such
/// as `below` for `down`.
pub(super) fn first_value(action: &str, value: &str) -> Option<String> {
    match mode(value) {
        Some(mode) if action == "SwitchToMode" => Some(mode.label.into()),
        _ => super::actions::choice_label(action, value),
    }
}

/// `ToggleTab` as `Toggle tab` and `start_suspended` as `Start suspended`, for names without a
/// label.
pub(super) fn words(name: &str) -> String {
    let mut words = String::new();
    for (index, c) in name.char_indices() {
        if index == 0 {
            words.extend(c.to_uppercase());
        } else if c == '_' {
            words.push(' ');
        } else if c.is_ascii_uppercase() {
            words.push(' ');
            words.push(c.to_ascii_lowercase());
        } else {
            words.push(c);
        }
    }
    words
}

/// When a change takes effect, if that is not at once.
pub(super) fn applies(text: &str) -> Option<String> {
    let applies = match text {
        timing::SESSION | "" => return None,
        timing::NEW_PANES => "Applies to new panes",
        timing::NEW_PLUGINS => "Applies the next time the plugin starts",
        timing::NEXT_SESSION => "Applies when the next session starts",
        timing::NEXT_CLIENT => "Applies the next time you attach",
        // A window shows a session of another computer with the settings of its own computer.
        timing::OPEN_WINDOWS => "Open windows on the session's computer change when you save",
        timing::NEW_WINDOWS => "Applies to new windows on the session's computer",
        timing::COMMANDS => "Applies the next time you run a command that uses it",
        timing::RUNNERS => "Applies to plugins that start later",
        other => other,
    };
    Some(applies.into())
}
