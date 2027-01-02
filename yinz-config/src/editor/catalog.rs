//! Every setting the configuration palette offers, with the text it shows.
use serde::Serialize;
use yinz_types::configuration::{
    timing, ConfigurationSetting, AGENTS, APPEARANCE, CLIPBOARD, KEYBOARD, MOUSE, NOTIFICATIONS,
    OTHER, PANES, PLUGINS, SESSIONS, SHELL, WEB, WINDOW_BEHAVIOR, WINDOW_LOOK, WINDOW_TEXT,
};

/// See [`ConfigurationSetting`], which this becomes.
#[derive(Debug, Clone, Serialize)]
pub struct Setting {
    pub name: String,
    pub label: String,
    pub kind: &'static str,
    pub choices: Vec<&'static str>,
    pub minimum: Option<u64>,
    pub maximum: Option<u64>,
    pub help: &'static str,
    pub timing: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<String>,
    pub default: &'static str,
    pub category: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<[f64; 2]>,
}

impl Setting {
    pub fn full_path(&self) -> Vec<String> {
        if self.path.is_empty() {
            vec![self.name.clone()]
        } else {
            self.path.clone()
        }
    }
}

impl From<Setting> for ConfigurationSetting {
    fn from(setting: Setting) -> Self {
        Self {
            name: setting.name,
            label: setting.label,
            kind: setting.kind.into(),
            choices: setting.choices.into_iter().map(String::from).collect(),
            minimum: setting.minimum,
            maximum: setting.maximum,
            help: setting.help.into(),
            timing: setting.timing.into(),
            path: setting.path,
            default: setting.default.into(),
            category: setting.category.into(),
            range: setting.range,
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Boolean,
    Choice(&'static [&'static str]),
    Theme,
    /// A whole number from 0 up, with its limits.
    Number(Option<u64>, Option<u64>),
    /// A whole number that can be negative.
    Integer(f64, f64),
    Decimal(f64, f64),
    /// On, off or a whole number.
    Depth(f64, f64),
    /// All arguments of one node.
    List,
    /// Child nodes with one text value each, keyed by name.
    Mapping,
    Text,
    Multiline,
    File,
    Directory,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Boolean => "boolean",
            Self::Choice(_) => "choice",
            Self::Theme => "theme",
            Self::Number(..) => "number",
            Self::Integer(..) => "integer",
            Self::Decimal(..) => "decimal",
            Self::Depth(..) => "depth",
            Self::List => "list",
            Self::Mapping => "mapping",
            Self::Text => "text",
            Self::Multiline => "multiline",
            Self::File => "file",
            Self::Directory => "directory",
        }
    }
}

struct Entry {
    name: &'static str,
    label: &'static str,
    kind: Kind,
    default: &'static str,
    help: &'static str,
    /// `None` follows the block that holds the setting.
    timing: Option<&'static str>,
}

const fn entry(
    name: &'static str,
    label: &'static str,
    kind: Kind,
    default: &'static str,
    help: &'static str,
) -> Entry {
    Entry {
        name,
        label,
        kind,
        default,
        help,
        timing: None,
    }
}

const fn on(name: &'static str, label: &'static str, help: &'static str) -> Entry {
    entry(name, label, Kind::Boolean, "Enabled", help)
}

const fn off(name: &'static str, label: &'static str, help: &'static str) -> Entry {
    entry(name, label, Kind::Boolean, "Disabled", help)
}

impl Entry {
    const fn when(self, timing: &'static str) -> Self {
        Self {
            timing: Some(timing),
            ..self
        }
    }

    fn setting(&self, category: &'static str) -> Setting {
        let (path, timing) = match self.name.split_once('.') {
            Some(("terminal", field)) => (vec!["terminal", field], timing::OPEN_WINDOWS),
            Some(("web", field)) => (vec!["web", field], timing::NEXT_SESSION),
            Some(("ui", field)) => (vec!["ui", "pane_frames", field], timing::SESSION),
            Some(("plugins", option)) => {
                let (alias, key) = option.split_once('.').unwrap_or((option, ""));
                (vec!["plugins", alias, key], timing::NEW_PLUGINS)
            },
            _ => (vec![], timing::SESSION),
        };
        let (minimum, maximum) = match self.kind {
            Kind::Number(minimum, maximum) => (minimum, maximum),
            _ => (None, None),
        };
        Setting {
            name: self.name.into(),
            label: self.label.into(),
            kind: self.kind.name(),
            choices: match self.kind {
                Kind::Boolean => vec!["Enabled", "Disabled"],
                Kind::Choice(choices) => choices.to_vec(),
                _ => vec![],
            },
            minimum,
            maximum,
            help: self.help,
            timing: self.timing.unwrap_or(timing),
            path: path.into_iter().map(String::from).collect(),
            default: self.default,
            category,
            range: match self.kind {
                Kind::Integer(low, high) | Kind::Decimal(low, high) | Kind::Depth(low, high) => {
                    Some([low, high])
                },
                _ => None,
            },
        }
    }
}

/// The settings in display order: by category, and the ones people change most first.
pub fn catalog() -> Vec<Setting> {
    CATALOG
        .iter()
        .flat_map(|(category, entries)| entries.iter().map(|entry| entry.setting(category)))
        .collect()
}

pub(super) fn option_names() -> impl Iterator<Item = &'static str> {
    CATALOG
        .iter()
        .flat_map(|(_, entries)| entries.iter().map(|entry| entry.name))
        .filter(|name| !name.contains('.'))
}

use Kind::*;

/// The configuration message carries these line counts as 32-bit numbers.
const LINES: Kind = Number(Some(0), Some(u32::MAX as u64));
const PIXELS: Kind = Decimal(0.0, 256.0);
const NOTCH: Kind = Decimal(0.0, 1024.0);
const OFFSET: Kind = Integer(-64.0, 64.0);
const SCALE: Kind = Decimal(0.5, 3.0);
const POINTS: Kind = Decimal(3.0, 384.0);
const WEIGHT: Kind = Number(Some(100), Some(900));
const CELLS: Kind = Number(Some(2), Some(1000));
const BUTTON: Kind = Depth(-16.0, 16.0);
const PORT: Kind = Number(Some(0), Some(u16::MAX as u64));

// One entry per block keeps this readable as a table.
#[rustfmt::skip]
const CATALOG: &[(&str, &[Entry])] = &[
    (
        APPEARANCE,
        &[
            entry("theme", "Theme", Theme, "Built-in theme",
                "Colors of the interface. A dark and light pair takes priority when both are set."),
            entry("theme_dark", "Dark theme", Theme, "Not set",
                "Used while your terminal is dark. Works only together with a light theme."),
            entry("theme_light", "Light theme", Theme, "Not set",
                "Used while your terminal is light. Works only together with a dark theme."),
            entry("explicit_theme_hue", "Light or dark mode", Choice(&["dark", "light"]),
                "Follows your terminal",
                "Pick one side of the dark and light theme pair instead of following your terminal."),
            on("pane_frames", "Pane frames",
                "Show borders or titles around panes. When off, the frame style is ignored."),
            entry("pane_frame_style", "Frame style", Choice(&["titles", "full", "none"]), "titles",
                "Titles draws one line above each pane. Full draws a border around it."),
            off("ui.rounded_corners", "Rounded corners", "Round the corners of pane borders."),
            off("ui.hide_session_name", "Hide session name",
                "Leave the session name out of the tab bar and the compact bar."),
            entry("background_opacity", "Overlay opacity (%)", Number(Some(0), Some(100)), "85",
                "How solid overlays such as this palette look. 0 is clear, 100 is solid."),
            on("pane_animations", "Pane animations", "Play an effect when panes and overlays open."),
            off("simplified_ui", "Simple symbols", "Avoid arrow symbols that need a special font."),
            on("styled_underlines", "Styled underlines",
                "Show curly and colored underlines from programs. Turn off if they look wrong."),
            entry("support_kitty_graphics_protocol", "Images in panes", Boolean, "Automatic",
                "Show Kitty images from programs, if your terminal can. After turning it on, save and attach again."),
            on("screensaver", "Screensaver",
                "Show an animation when idle. In other terminals, reattach after saving.")
                .when(timing::OPEN_WINDOWS),
            entry("screensaver_idle_timeout", "Screensaver delay (seconds)",
                Number(Some(1), Some(u32::MAX as u64)), "60",
                "Time without input before the animation starts. In other terminals, reattach after saving.")
                .when(timing::OPEN_WINDOWS),
            off("disable_splash_screen", "Skip startup animation",
                "Open the session at once, without the Yinz logo.")
                .when(timing::NEXT_CLIENT),
            entry("theme_dir", "Themes folder", Directory, "themes in your config folder",
                "Folder that holds your own theme files.")
                .when(timing::NEXT_SESSION),
        ],
    ),
    (
        KEYBOARD,
        &[
            entry("default_mode", "Starting mode",
                Choice(&[
                    "normal", "locked", "resize", "pane", "tab", "scroll", "search", "entersearch",
                    "renametab", "renamepane", "session", "move", "prompt", "tmux", "agent",
                    "select", "notifications",
                ]),
                "normal",
                "Input mode when you attach. Normal enables shortcuts; locked passes keys to programs."),
            entry("locked_escape_timeout_ms", "Unlock delay (milliseconds)", Number(Some(0), None),
                "250",
                "In locked mode, Ctrl+g then g within this time sends Ctrl+g. 0 unlocks at once."),
            on("support_kitty_keyboard_protocol", "Extended key reporting",
                "Let programs receive more key combinations. After turning it on, save and attach again."),
            off("report_modifier_keys", "Report modifier keys",
                "Detect modifiers held alone. Can break AltGr, dead keys and input methods.")
                .when(timing::NEXT_CLIENT),
        ],
    ),
    (
        MOUSE,
        &[
            on("mouse_mode", "Mouse support",
                "Click, drag and scroll in Yinz. Hold Shift to use your terminal's own selection."),
            off("focus_follows_mouse", "Focus follows mouse",
                "Focus a pane when the pointer moves over it."),
            on("context_menu_on_right_click", "Right-click menu",
                "Open the pane menu, unless the program in the pane uses the mouse."),
            on("context_menu_override_agent_mouse", "Right-click menu over agents",
                "Open the pane menu even when an agent uses the mouse."),
            on("mouse_scroll_resize", "Ctrl+wheel resizes panes",
                "Resize the pane under the pointer. Native windows use Ctrl+wheel for the focused pane's text."),
            on("advanced_mouse_actions", "Alt mouse actions",
                "Alt+click groups panes and Alt+wheel jumps between prompts. Pane hover needs this."),
            off("mouse_click_through", "Click through",
                "Also send the click that focuses a pane to the program in it."),
            on("mouse_hover_effects", "Hover effects",
                "Used for each of the other hover settings that you have not set."),
            entry("mouse_hover_pane_highlight", "Pane hover highlight", Boolean,
                "Follows hover effects", "Highlight the frame or stack entry under the pointer."),
            entry("mouse_hover_tips", "Mouse tips", Boolean, "Follows hover effects",
                "Show hints for resizing and grouping as the pointer moves over panes."),
            entry("mouse_hover_bars", "Bar hover", Boolean, "Follows hover effects",
                "Let the tab bar and status bar react to the pointer."),
            entry("mouse_hover_plugins", "Plugin hover", Boolean, "Follows hover effects",
                "Let plugin panes react to the pointer while another pane has focus."),
        ],
    ),
    (
        PANES,
        &[
            on("tab_groups", "Tab groups",
                "Show a second bar that groups tabs. When off, all tabs share one row."),
            on("auto_layout", "Automatic layout",
                "Rearrange panes to fit a predefined layout as you open and close them."),
            on("stacked_resize", "Automatic stacking",
                "Stack panes when there is no room to split or enlarge them."),
            on("stacked_pane_list", "Stacks as lists",
                "List stacked panes by title, with the open pane at the bottom."),
            entry("scroll_buffer_size", "Scrollback lines", LINES, "10000",
                "History kept for each pane. More lines use more memory.")
                .when(timing::NEXT_SESSION),
            entry("scrollback_editor", "Editor", Text, "$EDITOR, $VISUAL or vi",
                "Program that opens scrollback and files. You can add arguments."),
        ],
    ),
    (
        CLIPBOARD,
        &[
            on("copy_on_select", "Copy on select",
                "Copy text when you release the mouse. When off, bind a key to the Copy action."),
            entry("copy_command", "Copy command", Text, "Copies through your terminal",
                "Program that receives copied text, such as wl-copy. Runs without a shell."),
            entry("copy_clipboard", "Copy destination", Choice(&["system", "primary"]), "system",
                "Primary is the Linux middle-click selection. Not used with a copy command."),
            on("osc133_command_selection", "Triple-click selects command",
                "Select a command with its output. Your shell must mark commands (OSC 133)."),
            entry("word_separators", "Word separators", Text, "[]{}<>()",
                "Characters that end a word when you double-click. Spaces always do."),
            on("osc8_hyperlinks", "Clickable links",
                "Pass links from programs on to your terminal, if it supports them."),
            off("dangerously_enable_paste_buffer_read", "Programs can read clipboard",
                "Unsafe: any program, even over SSH, can read your clipboard without asking."),
        ],
    ),
    (
        NOTIFICATIONS,
        &[
            entry("notification_position", "Notification corner",
                Choice(&["top-right", "top-left", "bottom-right", "bottom-left"]), "top-right",
                "Corner of the screen where notifications appear."),
            entry("notification_timeout", "Notification time (seconds)", Number(Some(0), None), "10",
                "How long each notification stays on screen. 0 removes it at once."),
            entry("host_notification_protocol", "Desktop notifications",
                Choice(&["auto", "osc9", "osc99", "bell", "off"]), "auto",
                "How programs notify your desktop. osc9 is iTerm2's format, osc99 is Kitty's, bell rings instead."),
            on("visual_bell", "Visual bell", "Mark the pane and tab when a program rings the bell."),
        ],
    ),
    (
        SHELL,
        &[
            entry("default_shell", "Shell", File, "Your login shell",
                "Program that runs in new panes, such as fish or /bin/zsh. It cannot have arguments.")
                .when(timing::NEW_PANES),
            entry("default_cwd", "Starting folder", Directory, "Where you start Yinz",
                "Folder where new sessions open. With a custom shell, new panes open there too.")
                .when(timing::NEXT_SESSION),
            entry("default_layout", "Default layout", File, "default",
                "Layout name or file that new sessions open with.")
                .when(timing::NEXT_SESSION),
            entry("layout_dir", "Layouts folder", Directory, "layouts in your config folder",
                "Folder where layouts are looked up by name."),
        ],
    ),
    (
        SESSIONS,
        &[
            entry("on_force_close", "When the terminal closes", Choice(&["detach", "quit"]),
                "detach", "Detach keeps the session running. Quit ends it.")
                .when(timing::NEXT_CLIENT),
            off("mirror_session", "Mirror clients",
                "Everyone attached sees and controls the same tab and pane."),
            on("session_serialization", "Save sessions",
                "Save tabs, panes and commands so you can restore the session later."),
            off("serialize_pane_viewport", "Save pane contents",
                "Include the text visible in each pane when saving sessions."),
            entry("scrollback_lines_to_serialize", "Saved scrollback lines", LINES, "None",
                "History saved with pane contents. 0 saves all of it."),
            entry("serialization_interval", "Save interval (seconds)", Number(Some(1), None), "60",
                "Time between automatic saves. Ending the session also saves it.")
                .when(timing::NEXT_SESSION),
            entry("post_command_discovery_hook", "Saved command filter", Multiline,
                "Saves commands unchanged",
                "Shell command that reads $RESURRECT_COMMAND and prints the command to save instead."),
            on("detachable_panes", "Keep programs running",
                "Programs in panes survive when the session's server stops unexpectedly.")
                .when(timing::NEXT_SESSION),
            entry("session_name", "Session name", Text, "A random name",
                "Used when you start Yinz without a name. Turn on Reuse running session, or a second start fails.")
                .when(timing::NEXT_SESSION),
            off("attach_to_session", "Reuse running session",
                "Attach when a session with that name already runs. Needs a session name.")
                .when(timing::NEXT_SESSION),
            entry("nested_session_handling", "Nested sessions",
                Choice(&["ask", "fullscreen", "descend", "never"]), "ask",
                "When Yinz runs in a pane: ask, show it fullscreen, send it your keys on focus (descend), or never."),
            off("disable_session_metadata", "Do not save session",
                "Layout and details are not saved, so you cannot restore it. Logs and agent history are kept.")
                .when(timing::NEXT_SESSION),
        ],
    ),
    (
        AGENTS,
        &[
            entry("max_agent_width", "Agent width (columns)", Number(Some(0), None), "0",
                "Width follows text size down to 70% of normal width. Values below 80 mean no limit."),
            entry("agent_theme_mapping", "Agent colors", Choice(&["semantic", "off"]), "semantic",
                "Semantic recolors Claude and Codex to match the theme. Off keeps their own colors."),
            off("agent_double_escape", "Double Escape",
                "Send Escape to an agent only on a second press within one second."),
            on("plugins.agent-service.summaries", "Agent summaries",
                "Describe what each agent is doing. With an API key, the AI model writes them.")
                .when(timing::SESSION),
            entry("plugins.agent-service.model", "AI model", Text, "$OPENAI_MODEL or gpt-4o-mini",
                "Used for plugin requests, and for summaries unless they have their own model.")
                .when(timing::SESSION),
            entry("plugins.agent-service.summary_model", "Summary model", Text,
                "Same as the AI model", "Used only for agent summaries.")
                .when(timing::SESSION),
            entry("plugins.agent-service.base_url", "AI service address", Text,
                "$OPENAI_BASE_URL or OpenAI",
                "OpenAI-compatible service for summaries and plugin requests.")
                .when(timing::SESSION),
            entry("plugins.agent-service.api_key_env", "API key variable", Text, "OPENAI_API_KEY",
                "Name of the environment variable that holds the key. Do not enter the key itself.")
                .when(timing::SESSION),
            on("plugins.agent-service.plugin_completions", "AI for plugins",
                "Let other plugins send requests that use your API key.")
                .when(timing::SESSION),
            entry("plugins.agent-service.plugin_completion_model", "Plugin AI model", Text,
                "Chosen by each plugin", "Use this model for all plugin requests.")
                .when(timing::SESSION),
            entry("plugins.new-agent.initial_prompt", "Starting prompt", Multiline, "Empty",
                "Text already filled in when you open the New agent dialog."),
        ],
    ),
    (
        PLUGINS,
        &[
            off("plugins.strider.show_hidden_files", "Hidden files in browser",
                "Also list names that start with a dot in the file browser."),
            off("plugins.strider.close_on_selection", "Close browser after opening",
                "Close the file browser when you open a file from it."),
            off("plugins.filepicker.show_hidden_files", "Hidden files from links",
                "Also list names that start with a dot when you open a folder link."),
            entry("plugins.file-finder.file_command", "Finder file command", Text,
                "Git files, or all files outside Git", "Shell command that lists the files to search."),
            entry("plugins.file-finder.fzf_args", "Finder fzf options", Text, "None",
                "Extra options for fzf, the program that searches the files."),
            entry("plugins.file-finder.open_default", "Finder opener", Text, "Your editor",
                "Program that opens the file you pick, such as zathura {}. Empty uses your editor."),
            entry("plugins.file-finder.openers_json", "Finder openers by type", Multiline, "None",
                r#"JSON with a program for each file type, such as {"pdf": {"argv": ["zathura"]}}."#),
            entry("plugins.file-finder.listing_json", "Finder file filter", Multiline, "None",
                r#"Replaces the file command with JSON, such as {"kind": "file", "extensions": ["pdf"]}."#),
            entry("plugins.file-finder.width", "Finder width", Text, "120",
                "Columns, or a part of the screen such as 80%."),
            entry("plugins.file-finder.height", "Finder height", Text, "70%",
                "Rows, or a part of the screen such as 80%."),
            entry("plugins.file-finder.x", "Finder left edge", Text, "Centered",
                "Distance from the left of the screen, in columns or percent."),
            entry("plugins.file-finder.y", "Finder top edge", Text, "15%",
                "Distance from the top of the screen, in rows or percent."),
            off("plugins.status-bar.classic", "Classic status bar",
                "Use the older mode buttons and key hints."),
            off("plugins.tab-bar.hide_swap_layout_indication", "Hide layout name",
                "Leave the name of the current layout out of the tab bar."),
            entry("plugins.compact-bar.tooltip", "Compact bar help key", Text, "None",
                "Key that shows or hides the list of shortcuts, such as F1."),
            entry("user_plugin_dir", "Plugins folder", Directory, "plugins in your config folder",
                "Folder that holds your own plugins.")
                .when(timing::NEW_PLUGINS),
            entry("host_id", "Installation ID", Text, "Created automatically",
                "Identifies this computer in plugin data. A new ID no longer finds existing data.")
                .when(timing::NEXT_SESSION),
        ],
    ),
    (
        WINDOW_TEXT,
        &[
            entry("terminal.font_size", "Font size", POINTS, "12 points",
                "Text size in points. Zooming a window scales it further."),
            entry("terminal.font", "Font", Text, "Built-in Iosevka Term",
                "Name of the font family for all text."),
            entry("terminal.line_height", "Line height", SCALE, "1",
                "Height of a row. 1 is the font's own height and 1.2 adds 20%."),
            entry("terminal.cell_width", "Character width", SCALE, "1",
                "Width of a column. 1 is the font's own width and 1.1 adds 10%."),
            entry("terminal.font_weight", "Font weight", WEIGHT, "400",
                "Thickness of normal text. 400 is regular and 700 is bold."),
            on("terminal.ligatures", "Ligatures",
                "Join characters such as -> into one symbol when the font can."),
            entry("terminal.font_features", "Font features", List, "None",
                "OpenType features to turn on or off, such as ss01 or -calt."),
            entry("terminal.font_bold", "Bold font", Text, "Follows the font",
                "Name of a separate font family for bold text."),
            entry("terminal.font_italic", "Italic font", Text, "Follows the font",
                "Name of a separate font family for italic text."),
            entry("terminal.font_bold_italic", "Bold italic font", Text, "Follows the font",
                "Name of a separate font family for bold italic text."),
            on("terminal.system_fonts", "Installed fonts",
                "Find fonts installed on this computer. When off, only built-in fonts are used."),
            entry("terminal.baseline_offset", "Text position", OFFSET, "0",
                "Move text down in pixels. Negative numbers move it up."),
            entry("terminal.underline_offset", "Underline position", OFFSET, "0",
                "Move underlines down in pixels. Negative numbers move them up."),
            entry("terminal.underline_thickness", "Underline thickness", OFFSET, "0",
                "Pixels added to the font's own thickness. Negative numbers make lines thinner."),
        ],
    ),
    (
        WINDOW_LOOK,
        &[
            entry("terminal.opacity", "Window opacity", Decimal(0.0, 1.0), "1",
                "0 is clear and 1 is solid. Your desktop must support transparent windows."),
            entry("terminal.opacity_mode", "Opacity applies to",
                Choice(&["background", "everything"]), "background",
                "Fade only the background, or everything including text."),
            off("terminal.blur", "Background blur",
                "Blur what shows through a clear window. Works on KDE Plasma and macOS."),
            entry("terminal.background_image", "Background image", File, "None",
                "PNG or JPEG shown behind a fullscreen window's text while the window opacity is below 1."),
            entry("terminal.remote_background_images", "Remote background images", Mapping, "Same as local sessions",
                "For fullscreen with opacity below 1, set a local file per SSH host, like mimir=~/sky.png."),
            entry("terminal.padding", "Padding", PIXELS, "0",
                "Space around the text, in pixels. The settings for single sides override it."),
            entry("terminal.padding_top", "Top padding", PIXELS, "Follows padding",
                "Space above the text, in pixels."),
            entry("terminal.padding_right", "Right padding", PIXELS, "Follows padding",
                "Space to the right of the text, in pixels."),
            entry("terminal.padding_bottom", "Bottom padding", PIXELS, "Follows padding",
                "Space below the text, in pixels."),
            entry("terminal.padding_left", "Left padding", PIXELS, "Follows padding",
                "Space to the left of the text, in pixels."),
            off("terminal.padding_balance", "Balance vertical padding",
                "Split extra height between the top and bottom. Columns always stay centered."),
            entry("terminal.padding_color", "Padding color", Choice(&["background", "extend"]),
                "background", "Use the window background, or extend the color of the nearest cell."),
            entry("terminal.cursor_style", "Cursor shape", Choice(&["block", "bar", "underline"]),
                "block", "Shape to use while the program does not choose one."),
            entry("terminal.cursor_blink", "Blinking cursor", Boolean, "Chosen by the program",
                "Always or never blink, whatever the program asks for."),
            on("terminal.cursor_trail", "Cursor trail", "Draw a short trail when the cursor jumps."),
            on("terminal.cursor_unfocused_hollow", "Hollow unfocused cursor",
                "Show only an outline that does not blink while the window is not in use."),
            entry("terminal.minimum_contrast", "Minimum contrast", Decimal(1.0, 21.0), "1",
                "Adjust text colors that are hard to read. 1 is off and 4.5 suits most people."),
            entry("terminal.button_depth", "Button depth", BUTTON, "Enabled",
                "How far tabs and buttons stand out: on, off or pixels. Negative numbers sink in."),
            entry("terminal.button_pressed_depth", "Selected button depth", BUTTON,
                "Opposite of button depth",
                "On sinks the selected tab or button in, off is flat. Positive pixels stand out, negative sink in."),
            entry("terminal.button_edge", "Button edges", Choice(&["solid", "soft"]), "solid",
                "Solid draws clear edges. Soft fades them into the button."),
            entry("terminal.button_font", "Button font", Text, "Follows the font",
                "Font family for tabs, key hints and buttons. It need not be monospace."),
            entry("terminal.button_font_size", "Button text size", POINTS, "Follows the font size",
                "Size of button text in points."),
            entry("terminal.button_font_weight", "Button text weight", WEIGHT,
                "Each button's own weight", "400 is regular and 700 is bold."),
            entry("terminal.button_font_italic", "Italic button text", Boolean,
                "Each button's own style", "Always or never slant the text on buttons."),
            entry("terminal.title_font", "Title font", Text, "Follows the button font",
                "Font family for pane titles. It need not be monospace."),
            entry("terminal.title_font_size", "Title text size", POINTS,
                "Follows the button text size", "Size of pane titles in points."),
            entry("terminal.title_font_weight", "Title text weight", WEIGHT,
                "Follows the button text weight",
                "Thickness of pane titles. 400 is regular and 700 is bold."),
            entry("terminal.title_font_italic", "Italic titles", Boolean,
                "Follows the button text", "Always or never slant pane titles."),
        ],
    ),
    (
        WINDOW_BEHAVIOR,
        &[
            entry("terminal.startup_mode", "New window size",
                Choice(&["windowed", "maximized", "fullscreen", "remember"]), "windowed",
                "How new windows open. Remember restores the last size.")
                .when(timing::NEW_WINDOWS),
            entry("terminal.initial_columns", "Starting columns", CELLS, "120",
                "Width of a new window, in characters.")
                .when(timing::NEW_WINDOWS),
            entry("terminal.initial_rows", "Starting rows", CELLS, "40",
                "Height of a new window, in lines.")
                .when(timing::NEW_WINDOWS),
            on("terminal.smooth_scrolling", "Smooth scrolling",
                "Slide text into place when you scroll back."),
            entry("terminal.scroll_animation_duration", "Scroll time (milliseconds)",
                Number(Some(1), Some(1000)), "100", "How long one smooth scroll takes."),
            on("terminal.scroll_momentum", "Trackpad momentum",
                "Keep scrolling after a trackpad flick on Wayland. macOS does this itself."),
            entry("terminal.scroll_momentum_friction", "Trackpad momentum friction",
                Decimal(0.5, 10.0), "2", "How quickly the scrolling after a flick slows down."),
            on("terminal.bookmark_swipe", "Slide between bookmarks",
                "Slide a bookmarked session into place when it is still connected."),
            entry("terminal.bookmark_swipe_duration", "Slide time (milliseconds)",
                Number(Some(1), Some(1000)), "200", "How long the slide between bookmarks takes."),
            on("terminal.open_links", "Ctrl+click opens links",
                "Open the link under the pointer in your browser or other default program."),
            on("terminal.middle_click_paste", "Middle-click paste",
                "Paste when you press the middle mouse button."),
            entry("terminal.macos_option_as_alt", "Option as Alt",
                Choice(&["none", "both", "left", "right"]), "none",
                "On macOS, which Option keys act as Alt instead of typing symbols."),
            off("terminal.notch_mode", "Use notch area",
                "In fullscreen, put the first rows beside the camera notch."),
            entry("terminal.notch_width", "Notch width", NOTCH, "Detected on known laptops",
                "Width of the camera notch, in pixels."),
            entry("terminal.notch_height", "Notch height", NOTCH, "Detected when possible",
                "Height of the camera notch, in pixels."),
            off("terminal.tall_tabs", "Tall fullscreen tabs",
                "Make the tab bar as tall as a camera notch in every fullscreen window."),
            entry("terminal.remote_transport", "Remote connection", Choice(&["ssh", "quic"]), "ssh",
                "QUIC recovers faster after a network break. Set this on the computer that shows the window.")
                .when(timing::NEW_WINDOWS),
            entry("terminal.quic_keep_alive_ms", "QUIC keep-alive (milliseconds)",
                Number(Some(500), Some(30000)), "5000",
                "Longer intervals save idle data but can delay recovery. Set this on the window’s computer.")
                .when(timing::NEW_WINDOWS),
            off("terminal.predictive_echo", "Instant remote typing",
                "Show typed text in remote windows at once. Set this on the computer that shows the window.")
                .when(timing::NEW_WINDOWS),
        ],
    ),
    (
        WEB,
        &[
            off("web.enabled", "Web app",
                "Show and control the agents of all your sessions in a browser. First run yinz set-password."),
            entry("web.port", "Port", PORT, "7419",
                "Number in the address of the web app. 0 picks a free port."),
            entry("web.address", "Listen address", Text, "127.0.0.1",
                "IP address of this computer to use. Others can reach it only with network access."),
            off("web.allow_non_loopback", "Network access",
                "Allow a listen address that other computers can reach."),
            entry("web.session_days", "Sign-in lifetime (days)", Number(Some(1), Some(90)), "30",
                "You must enter the password again after this time."),
            entry("web.tailscale_users", "Tailscale users", List, "Anyone with the password",
                "Accept only these Tailscale logins. They still need the password."),
            entry("web.allowed_hosts", "Extra host names", List, "None",
                "Other names that lead to the web app. Tailscale names always work."),
            entry("web.allowed_origins", "Extra origins", List, "None",
                "Full addresses that may sign in, such as https://my-host:7443."),
            entry("web.https_port_hint", "Tailscale port", PORT, "7443",
                "Port that yinz web status prints in its Tailscale steps. It does not change the web app.")
                .when(timing::COMMANDS),
            entry("plugins.web.title", "Web app title", Text, "yinz",
                "Name shown in the browser, up to 64 characters.")
                .when(timing::NEXT_SESSION),
            entry("web.plugin", "Web app plugin", Text, "web",
                "Alias or location of the plugin that provides the web app."),
        ],
    ),
    (
        OTHER,
        &[
            entry("agent_pane_min_columns", "Agent minimum columns", LINES, "80",
                "No longer has any effect. You can remove it."),
            entry("agent_pane_min_rows", "Agent minimum rows", LINES, "24",
                "No longer has any effect. You can remove it."),
        ],
    ),
];

#[cfg(test)]
#[path = "../unit/editor_catalog.rs"]
mod tests;
