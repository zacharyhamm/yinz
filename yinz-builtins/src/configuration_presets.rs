//! Pure KDL generators for the Configuration plugin's keybinding presets.

use std::collections::BTreeSet;
use yinz_plugin_sdk::types::data::{InputMode, InputMode::*, KeyModifier};

pub(crate) const LOCKED_ONLY: &[InputMode] = &[Locked];
pub(crate) const DEFAULT_SECONDARY_EXCEPT: &[InputMode] = &[Locked, Select];
pub(crate) const UNLOCK_SECONDARY_AMONG: &[InputMode] = &[Normal, Locked];
pub(crate) const UNLOCK_ENTRY_EXCEPT: &[InputMode] = &[Locked, RenameTab, RenamePane];
pub(crate) const UNLOCK_SELECT_CANCEL: (KeyModifier, char) = (KeyModifier::Ctrl, 'c');
pub(crate) const NOTIFICATION_ACTIVATE_EXCEPT: &[InputMode] = &[Locked, Select];
pub(crate) const NOTIFICATION_RETURN_EXCEPT: &[InputMode] =
    &[Locked, Select, Notifications, RenameTab, RenamePane];
pub(crate) const NOTIFICATION_GUARD_AMONG: &[InputMode] = &[RenameTab, RenamePane];
pub(crate) const NOTIFICATION_ACTIVATE_KEY: char = 'a';
pub(crate) const NOTIFICATION_RETURN_KEY: char = 'u';

pub(crate) fn default_lock_except(has_secondary: bool) -> &'static [InputMode] {
    if has_secondary {
        DEFAULT_SECONDARY_EXCEPT
    } else {
        LOCKED_ONLY
    }
}

fn kdl_modes(modes: &[InputMode]) -> String {
    modes
        .iter()
        .map(|mode| format!("\"{mode:?}\"").to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Preset {
    Default,
    UnlockFirst,
}

/// Render a complete preset fragment with the established binding order.
pub fn generate(
    preset: Preset,
    primary: &BTreeSet<KeyModifier>,
    secondary: &BTreeSet<KeyModifier>,
) -> String {
    let secondary_has_shift = secondary.contains(&KeyModifier::Shift);
    // KeyModifier's order is Ctrl, Alt, Shift, Super.
    let spelling = |keys: &BTreeSet<KeyModifier>| {
        keys.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" ")
    };
    let primary = spelling(primary);
    let secondary = spelling(secondary);
    let tab_groups = if secondary.is_empty() {
        BARE_TAB_GROUPS
    } else {
        ""
    };
    let secondary_navigation = if secondary.is_empty() && preset == Preset::Default {
        String::new()
    } else {
        secondary_navigation(&secondary, secondary_has_shift)
    };
    match preset {
        Preset::Default => {
            default_keybinds(&primary, &secondary, tab_groups, &secondary_navigation)
        },
        Preset::UnlockFirst => {
            unlock_first(&primary, &secondary, tab_groups, &secondary_navigation)
        },
    }
}

const BARE_TAB_GROUPS: &str = r#"        bind "H" { GoToPreviousTabGroup; }
        bind "L" { GoToNextTabGroup; }
"#;

fn agent_bindings(entry_key: &str, exit_mode: &str, excluded_modes: &str) -> String {
    format!(
        r#"
    shared_except {excluded_modes} {{
        bind "{entry_key}" {{ SwitchToMode "Agent"; }}
    }}
    agent {{
        bind "{entry_key}" {{ SwitchToMode "Normal"; }}
        bind "Enter" "Esc" {{ SwitchToMode "{exit_mode}"; }}
        bind "n" {{
            LaunchOrFocusPlugin "new-agent" {{
                floating true
                overlay true
                modal true
                move_to_focused_tab true
            }};
            SwitchToMode "{exit_mode}"
        }}
        bind "d" {{
            LaunchPlugin "duplicate-agent" {{
                floating true
                overlay true
                modal true
            }};
            SwitchToMode "{exit_mode}"
        }}
        bind "f" {{
            LaunchOrFocusPlugin "fork-agent" {{
                floating true
                overlay true
                modal true
                move_to_focused_tab true
            }};
            SwitchToMode "{exit_mode}"
        }}
        bind "a" {{
            SwitchToMode "{exit_mode}";
            OpenAgents
        }}
    }}
"#
    )
}

fn notification_bindings(exit_mode: &str, secondary: &str) -> String {
    let shortcuts = if secondary.is_empty() {
        String::new()
    } else {
        let activate_except = kdl_modes(NOTIFICATION_ACTIVATE_EXCEPT);
        let return_except = kdl_modes(NOTIFICATION_RETURN_EXCEPT);
        let guard_among = kdl_modes(NOTIFICATION_GUARD_AMONG);
        format!(
            r#"
    shared_except {activate_except} {{
        bind "{secondary} {NOTIFICATION_ACTIVATE_KEY}" {{ ActivateLastNotification; }}
    }}
    shared_except {return_except} {{
        bind "{secondary} {NOTIFICATION_RETURN_KEY}" {{ ReturnFromNotification; }}
    }}
    shared_among {guard_among} {{
        bind "{secondary} {NOTIFICATION_RETURN_KEY}" {{ NoOp; }}
    }}
"#
        )
    };
    format!(
        r#"{shortcuts}
    notifications {{
        bind "Esc" {{ SwitchToMode "{exit_mode}"; }}
        bind "Down" "j" {{ MoveNotificationSelection "Down"; }}
        bind "Up" "k" {{ MoveNotificationSelection "Up"; }}
        bind "Space" {{ ToggleNotificationDetail; }}
        bind "Enter" {{ ActivateNotification; }}
    }}
"#
    )
}

fn secondary_navigation(secondary: &str, has_shift: bool) -> String {
    let group_navigation = if secondary.is_empty() || has_shift {
        String::new()
    } else {
        format!(
            r#"        bind "{secondary} Shift h" {{ GoToPreviousTabGroup; }}
        bind "{secondary} Shift l" {{ GoToNextTabGroup; }}
"#
        )
    };
    format!(
        r#"        bind "{secondary} i" {{ MoveTab "Left"; }}
        bind "{secondary} o" {{ MoveTab "Right"; }}
        bind "{secondary} h" "{secondary} Left" {{ MoveFocusOrTab "Left"; }}
        bind "{secondary} l" "{secondary} Right" {{ MoveFocusOrTab "Right"; }}
{group_navigation}        bind "{secondary} j" "{secondary} Down" {{ MoveFocus "Down"; }}
        bind "{secondary} k" "{secondary} Up" {{ MoveFocus "Up"; }}
        bind "{secondary} =" "{secondary} +" {{ Resize "Increase"; }}
        bind "{secondary} -" {{ Resize "Decrease"; }}
        bind "{secondary} [" {{ PreviousSwapLayout; }}
        bind "{secondary} ]" {{ NextSwapLayout; }}
        bind "{secondary} p" {{ TogglePaneInGroup; }}
        bind "{secondary} Shift p" {{ ToggleGroupMarking; }}
"#
    )
}

fn unlock_first(
    primary: &str,
    secondary: &str,
    tab_groups: &str,
    secondary_navigation: &str,
) -> String {
    let agents = agent_bindings(
        "e",
        "Locked",
        r#""agent" "locked" "renametab" "renamepane" "entersearch""#,
    );
    let notifications = notification_bindings("Locked", secondary);
    let lock_except = kdl_modes(UNLOCK_ENTRY_EXCEPT);
    let secondary_among = kdl_modes(UNLOCK_SECONDARY_AMONG);
    let (cancel_modifier, cancel_key) = UNLOCK_SELECT_CANCEL;
    // Empty leaders retain the bare chords emitted by the Steel preset.
    format!(
        r#"
default_mode "locked"
keybinds clear-defaults=true {{
{agents}
{notifications}
    normal {{
    }}
    locked {{
        bind "{primary} g" {{ SwitchToMode "Normal"; }}
    }}
    resize {{
        bind "r" {{ SwitchToMode "Normal"; }}
        bind "h" "Left" {{ Resize "Increase Left"; }}
        bind "j" "Down" {{ Resize "Increase Down"; }}
        bind "k" "Up" {{ Resize "Increase Up"; }}
        bind "l" "Right" {{ Resize "Increase Right"; }}
        bind "H" {{ Resize "Decrease Left"; }}
        bind "J" {{ Resize "Decrease Down"; }}
        bind "K" {{ Resize "Decrease Up"; }}
        bind "L" {{ Resize "Decrease Right"; }}
        bind "=" "+" {{ Resize "Increase"; }}
        bind "-" {{ Resize "Decrease"; }}
    }}
    pane {{
        bind "p" {{ SwitchToMode "Normal"; }}
        bind "h" "Left" {{ MoveFocus "Left"; }}
        bind "l" "Right" {{ MoveFocus "Right"; }}
        bind "j" "Down" {{ MoveFocus "Down"; }}
        bind "k" "Up" {{ MoveFocus "Up"; }}
        bind "Tab" {{ SwitchFocus; }}
        bind ";" {{ FocusLastPane; }}
        bind "n" {{ NewPane; SwitchToMode "Locked"; }}
        bind "d" {{ NewPane "Down"; SwitchToMode "Locked"; }}
        bind "r" {{ NewPane "Right"; SwitchToMode "Locked"; }}
        bind "s" {{ NewPane "stacked"; SwitchToMode "Locked"; }}
        bind "x" {{ CloseFocus; SwitchToMode "Locked"; }}
        bind "f" {{ ToggleFocusFullscreen; SwitchToMode "Locked"; }}
        bind "Shift f" {{ ToggleFocusNoUiFullscreen; SwitchToMode "Locked"; }}
        bind "z" {{ TogglePaneFrames; SwitchToMode "Locked"; }}
        bind "w" {{ ToggleFloatingPanes; SwitchToMode "Locked"; }}
        bind "e" {{ TogglePaneEmbedOrFloating; SwitchToMode "Locked"; }}
        bind "c" {{ SwitchToMode "RenamePane"; PaneNameInput 0;}}
        bind "i" {{ TogglePanePinned; SwitchToMode "Locked"; }}
        bind "v" {{ SwitchToMode "Select"; }}
    }}
    select {{
        bind "h" "Left" {{ MoveTextSelection "Left"; }}
        bind "j" "Down" {{ MoveTextSelection "Down"; }}
        bind "k" "Up" {{ MoveTextSelection "Up"; }}
        bind "l" "Right" {{ MoveTextSelection "Right"; }}
        bind "o" {{ SwapTextSelectionEnds; }}
        bind "Enter" {{ Copy; SwitchToMode "Locked"; }}
        bind "{cancel_modifier} {cancel_key}" {{ SwitchToMode "Locked"; }}
    }}
    move {{
        bind "m" {{ SwitchToMode "Normal"; }}
        bind "n" "Tab" {{ MovePane; }}
        bind "p" {{ MovePaneBackwards; }}
        bind "h" "Left" {{ MovePane "Left"; }}
        bind "j" "Down" {{ MovePane "Down"; }}
        bind "k" "Up" {{ MovePane "Up"; }}
        bind "l" "Right" {{ MovePane "Right"; }}
    }}
    tab {{
        bind "t" {{ SwitchToMode "Normal"; }}
        bind "r" {{ SwitchToMode "RenameTab"; TabNameInput 0; }}
        bind "h" "Left" "Up" "k" {{ GoToPreviousTab; }}
        bind "l" "Right" "Down" "j" {{ GoToNextTab; }}
        bind "n" {{ NewTab; SwitchToMode "Locked"; }}
        bind "g" {{ NewTabGroup; SwitchToMode "Locked"; }}
{tab_groups}        bind "x" {{ CloseTab; SwitchToMode "Locked"; }}
        bind "s" {{ ToggleActiveSyncTab; SwitchToMode "Locked"; }}
        bind "b" {{ BreakPane; SwitchToMode "Locked"; }}
        bind "]" {{ BreakPaneRight; SwitchToMode "Locked"; }}
        bind "[" {{ BreakPaneLeft; SwitchToMode "Locked"; }}
        bind "{{" {{ MovePaneToPreviousTabGroup; SwitchToMode "Normal"; }}
        bind "}}" {{ MovePaneToNextTabGroup; SwitchToMode "Normal"; }}
        bind "1" {{ GoToTabInGroup 1; SwitchToMode "Locked"; }}
        bind "2" {{ GoToTabInGroup 2; SwitchToMode "Locked"; }}
        bind "3" {{ GoToTabInGroup 3; SwitchToMode "Locked"; }}
        bind "4" {{ GoToTabInGroup 4; SwitchToMode "Locked"; }}
        bind "5" {{ GoToTabInGroup 5; SwitchToMode "Locked"; }}
        bind "6" {{ GoToTabInGroup 6; SwitchToMode "Locked"; }}
        bind "7" {{ GoToTabInGroup 7; SwitchToMode "Locked"; }}
        bind "8" {{ GoToTabInGroup 8; SwitchToMode "Locked"; }}
        bind "9" {{ GoToTabInGroup 9; SwitchToMode "Locked"; }}
        bind "Tab" {{ ToggleTab; }}
    }}
    scroll {{
        bind "s" {{ SwitchToMode "Normal"; }}
        bind "e" {{ EditScrollback; SwitchToMode "Locked"; }}
        bind "f" {{ SwitchToMode "EnterSearch"; SearchInput 0; }}
        bind "Ctrl c" {{ ScrollToBottom; SwitchToMode "Locked"; }}
        bind "j" "Down" {{ ScrollDown; }}
        bind "k" "Up" {{ ScrollUp; }}
        bind "Ctrl f" "PageDown" "Right" "l" {{ PageScrollDown; }}
        bind "Ctrl b" "PageUp" "Left" "h" {{ PageScrollUp; }}
        bind "d" {{ HalfPageScrollDown; }}
        bind "u" {{ HalfPageScrollUp; }}
        bind "Alt left" {{ MoveFocusOrTab "left"; SwitchToMode "locked"; }}
        bind "Alt down" {{ MoveFocus "down"; SwitchToMode "locked"; }}
        bind "Alt up" {{ MoveFocus "up"; SwitchToMode "locked"; }}
        bind "Alt right" {{ MoveFocusOrTab "right"; SwitchToMode "locked"; }}
        bind "Alt h" {{ MoveFocusOrTab "left"; SwitchToMode "locked"; }}
        bind "Alt j" {{ MoveFocus "down"; SwitchToMode "locked"; }}
        bind "Alt k" {{ MoveFocus "up"; SwitchToMode "locked"; }}
        bind "Alt l" {{ MoveFocusOrTab "right"; SwitchToMode "locked"; }}
        bind "[" {{ ScrollToPreviousPrompt; }}
        bind "]" {{ ScrollToNextPrompt; }}
        bind "m" {{ SelectCommandAtScrollPosition; }}
        bind "," {{ PanPane "Left"; }}
        bind "." {{ PanPane "Right"; }}
        bind ";" {{ PanPane "Up"; }}
        bind "'" {{ PanPane "Down"; }}
        bind "v" {{ FollowPaneCursor; }}
        bind "c" {{ CopyLastCommandOutput; SwitchToMode "Locked"; }}
    }}
    search {{
        bind "Ctrl c" {{ ScrollToBottom; SwitchToMode "Locked"; }}
        bind "j" "Down" {{ ScrollDown; }}
        bind "k" "Up" {{ ScrollUp; }}
        bind "Ctrl f" "PageDown" "Right" "l" {{ PageScrollDown; }}
        bind "Ctrl b" "PageUp" "Left" "h" {{ PageScrollUp; }}
        bind "d" {{ HalfPageScrollDown; }}
        bind "u" {{ HalfPageScrollUp; }}
        bind "n" {{ Search "down"; }}
        bind "p" {{ Search "up"; }}
        bind "c" {{ SearchToggleOption "CaseSensitivity"; }}
        bind "w" {{ SearchToggleOption "Wrap"; }}
        bind "o" {{ SearchToggleOption "WholeWord"; }}
        bind "[" {{ ScrollToPreviousPrompt; }}
        bind "]" {{ ScrollToNextPrompt; }}
        bind "m" {{ SelectCommandAtScrollPosition; }}
        bind "," {{ PanPane "Left"; }}
        bind "." {{ PanPane "Right"; }}
        bind ";" {{ PanPane "Up"; }}
        bind "'" {{ PanPane "Down"; }}
        bind "v" {{ FollowPaneCursor; }}
    }}
    entersearch {{
        bind "Ctrl c" "Esc" {{ SwitchToMode "Scroll"; }}
        bind "Enter" {{ SwitchToMode "Search"; }}
    }}
    renametab {{
        bind "Ctrl c" "Enter" {{ SwitchToMode "Locked"; }}
        bind "Esc" {{ UndoRenameTab; SwitchToMode "Tab"; }}
    }}
    renamepane {{
        bind "Ctrl c" "Enter" {{ SwitchToMode "Locked"; }}
        bind "Esc" {{ UndoRenamePane; SwitchToMode "Pane"; }}
    }}
    session {{
        bind "n" {{ SwitchToMode "Notifications"; }}
        bind "o" {{ SwitchToMode "Normal"; }}
        bind "d" {{ Detach; }}
        bind "]" {{ FocusHostSession; SwitchToMode "Locked"; }}
        bind "[" {{ FocusGuestSession; SwitchToMode "Locked"; }}
        bind "f" {{ ToggleHostFullscreen; SwitchToMode "Locked"; }}
        bind "w" {{
            SwitchToMode "Locked";
            ToggleCommandPalette
        }}
        bind "c" {{
            LaunchOrFocusPlugin "configuration" {{
                floating true
                move_to_focused_tab true
            }};
            SwitchToMode "Locked"
        }}
        bind "p" {{
            SwitchToMode "Locked";
            ToggleCommandPalette
        }}
        bind "l" {{
            SwitchToMode "Locked";
            ToggleCommandPalette
        }}
    }}
    shared_except {lock_except} {{
        bind "{primary} g" {{ SwitchToMode "Locked"; }}
        bind "{primary} q" {{ Quit; }}
    }}
    shared_except "renamepane" "renametab" "entersearch" "locked" "notifications" {{
        bind "esc" {{ SwitchToMode "locked"; }}
    }}
    shared_among {secondary_among} {{
        bind "{secondary} n" {{ NewPane; }}
        bind "{secondary} f" {{ ToggleFloatingPanes; }}
{secondary_navigation}    }}
    shared_except "locked" "renametab" "renamepane" "notifications" {{
        bind "Enter" {{ SwitchToMode "Locked"; }}
    }}
    shared_except "pane" "locked" "renametab" "renamepane" "entersearch" {{
        bind "p" {{ SwitchToMode "Pane"; }}
    }}
    shared_except "resize" "locked" "renametab" "renamepane" "entersearch" {{
        bind "r" {{ SwitchToMode "Resize"; }}
    }}
    shared_except "scroll" "locked" "renametab" "renamepane" "entersearch" {{
        bind "s" {{ SwitchToMode "Scroll"; }}
    }}
    shared_except "session" "locked" "renametab" "renamepane" "entersearch" {{
        bind "o" {{ SwitchToMode "Session"; }}
    }}
    shared_except "tab" "locked" "renametab" "renamepane" "entersearch" {{
        bind "t" {{ SwitchToMode "Tab"; }}
    }}
    shared_except "move" "locked" "renametab" "renamepane" "entersearch" {{
        bind "m" {{ SwitchToMode "Move"; }}
    }}
}}"#
    )
}

fn default_keybinds(
    primary: &str,
    secondary: &str,
    tab_groups: &str,
    secondary_navigation: &str,
) -> String {
    // Equal nonempty leaders need different mode-entry chords.
    let (resize_key, move_key, session_exclusions) = if !primary.is_empty() && primary == secondary
    {
        ("r", "m", r#" "tab""#)
    } else {
        ("n", "h", "")
    };
    let (agent_entry, excluded_modes) = if primary.is_empty() {
        (
            "e".to_owned(),
            r#""agent" "locked" "normal" "renametab" "renamepane" "entersearch""#,
        )
    } else {
        (format!("{primary} e"), r#""agent" "locked""#)
    };
    let agents = agent_bindings(&agent_entry, "Normal", excluded_modes);
    let notifications = notification_bindings("Normal", secondary);
    let fragment_spacing = if primary.is_empty() && secondary.is_empty() {
        ""
    } else {
        "\n"
    };
    let normal_exit = |key| {
        if primary.is_empty() {
            String::new()
        } else {
            format!(
                r#"        bind "{primary} {key}" {{ SwitchToMode "Normal"; }}
"#
            )
        }
    };
    let resize_exit = normal_exit(resize_key);
    let pane_exit = normal_exit("p");
    let move_exit = normal_exit(move_key);
    let tab_exit = normal_exit("t");
    let scroll_exit = normal_exit("s");
    let session_exit = normal_exit("o");

    let page_bindings = r#"        bind "Ctrl f" "PageDown" "Right" "l" { PageScrollDown; }
        bind "Ctrl b" "PageUp" "Left" "h" { PageScrollUp; }
"#;
    let (scroll_cancel, scroll_pages) = if primary.is_empty() && !secondary.is_empty() {
        ("", "")
    } else {
        (
            r#"        bind "Ctrl c" { ScrollToBottom; SwitchToMode "Normal"; }
"#,
            page_bindings,
        )
    };
    let scroll_navigation = if secondary.is_empty() {
        String::new()
    } else {
        format!(
            r#"        bind "{secondary} left" {{ MoveFocusOrTab "left"; SwitchToMode "normal"; }}
        bind "{secondary} down" {{ MoveFocus "down"; SwitchToMode "normal"; }}
        bind "{secondary} up" {{ MoveFocus "up"; SwitchToMode "normal"; }}
        bind "{secondary} right" {{ MoveFocusOrTab "right"; SwitchToMode "normal"; }}
        bind "{secondary} h" {{ MoveFocusOrTab "left"; SwitchToMode "normal"; }}
        bind "{secondary} j" {{ MoveFocus "down"; SwitchToMode "normal"; }}
        bind "{secondary} k" {{ MoveFocus "up"; SwitchToMode "normal"; }}
        bind "{secondary} l" {{ MoveFocusOrTab "right"; SwitchToMode "normal"; }}
"#
        )
    };

    let (locked, session_scroll, tmux_passthrough, primary_modes) = if primary.is_empty() {
        (
            "    locked {}\n".to_owned(),
            String::new(),
            String::new(),
            String::new(),
        )
    } else {
        (
            format!(
                r#"    locked {{
        bind "{primary} g" {{ SwitchToMode "Normal"; }}
    }}
"#
            ),
            format!(
                r#"        bind "{primary} s" {{ SwitchToMode "Scroll"; }}
"#
            ),
            format!(
                r#"        bind "{primary} b" {{ Write 2; SwitchToMode "Normal"; }}
"#
            ),
            format!(
                r#"    shared_except "pane" "locked" {{
        bind "{primary} p" {{ SwitchToMode "Pane"; }}
    }}
    shared_except "resize" "locked" {{
        bind "{primary} {resize_key}" {{ SwitchToMode "Resize"; }}
    }}
    shared_except "scroll" "locked" {{
        bind "{primary} s" {{ SwitchToMode "Scroll"; }}
    }}
    shared_except "session" "locked"{session_exclusions} {{
        bind "{primary} o" {{ SwitchToMode "Session"; }}
    }}
    shared_except "tab" "locked" {{
        bind "{primary} t" {{ SwitchToMode "Tab"; }}
    }}
    shared_except "move" "locked" {{
        bind "{primary} {move_key}" {{ SwitchToMode "Move"; }}
    }}
    shared_except "tmux" "locked" {{
        bind "{primary} b" {{ SwitchToMode "Tmux"; }}
    }}
"#
            ),
        )
    };

    let toggle_floating = format!(
        r#"        bind "{secondary} f" {{ ToggleFloatingPanes; }}
"#
    );
    let new_pane = format!(
        r#"        bind "{secondary} n" {{ NewPane; }}
"#
    );
    let shared_primary = format!(
        r#"        bind "{primary} g" {{ SwitchToMode "Locked"; }}
        bind "{primary} q" {{ Quit; }}
"#
    );
    let secondary_except = kdl_modes(DEFAULT_SECONDARY_EXCEPT);
    let lock_except = kdl_modes(default_lock_except(!secondary.is_empty()));
    let shared_shortcuts = match (primary, secondary) {
        ("", "") => String::new(),
        ("", _) => format!(
            r#"    shared_except {secondary_except} {{
{new_pane}{toggle_floating}{secondary_navigation}    }}
"#
        ),
        (_, "") => format!(
            r#"    shared_except {lock_except} {{
{shared_primary}    }}
"#
        ),
        _ => format!(
            r#"    shared_except {lock_except} {{
{shared_primary}{toggle_floating}{new_pane}{secondary_navigation}    }}
"#
        ),
    };

    format!(
        r#"
default_mode "normal"
keybinds clear-defaults=true {{
{agents}{fragment_spacing}{notifications}{fragment_spacing}    normal {{}}
{locked}    resize {{
{resize_exit}        bind "h" "Left" {{ Resize "Increase Left"; }}
        bind "j" "Down" {{ Resize "Increase Down"; }}
        bind "k" "Up" {{ Resize "Increase Up"; }}
        bind "l" "Right" {{ Resize "Increase Right"; }}
        bind "H" {{ Resize "Decrease Left"; }}
        bind "J" {{ Resize "Decrease Down"; }}
        bind "K" {{ Resize "Decrease Up"; }}
        bind "L" {{ Resize "Decrease Right"; }}
        bind "=" "+" {{ Resize "Increase"; }}
        bind "-" {{ Resize "Decrease"; }}
    }}
    pane {{
{pane_exit}        bind "h" "Left" {{ MoveFocus "Left"; }}
        bind "l" "Right" {{ MoveFocus "Right"; }}
        bind "j" "Down" {{ MoveFocus "Down"; }}
        bind "k" "Up" {{ MoveFocus "Up"; }}
        bind "p" {{ SwitchFocus; }}
        bind ";" {{ FocusLastPane; }}
        bind "n" {{ NewPane; SwitchToMode "Normal"; }}
        bind "d" {{ NewPane "Down"; SwitchToMode "Normal"; }}
        bind "r" {{ NewPane "Right"; SwitchToMode "Normal"; }}
        bind "s" {{ NewPane "stacked"; SwitchToMode "Normal"; }}
        bind "x" {{ CloseFocus; SwitchToMode "Normal"; }}
        bind "f" {{ ToggleFocusFullscreen; SwitchToMode "Normal"; }}
        bind "Shift f" {{ ToggleFocusNoUiFullscreen; SwitchToMode "Normal"; }}
        bind "z" {{ TogglePaneFrames; SwitchToMode "Normal"; }}
        bind "w" {{ ToggleFloatingPanes; SwitchToMode "Normal"; }}
        bind "e" {{ TogglePaneEmbedOrFloating; SwitchToMode "Normal"; }}
        bind "c" {{ SwitchToMode "RenamePane"; PaneNameInput 0;}}
        bind "i" {{ TogglePanePinned; SwitchToMode "Normal"; }}
        bind "v" {{ SwitchToMode "Select"; }}
    }}
    select {{
        bind "h" "Left" {{ MoveTextSelection "Left"; }}
        bind "j" "Down" {{ MoveTextSelection "Down"; }}
        bind "k" "Up" {{ MoveTextSelection "Up"; }}
        bind "l" "Right" {{ MoveTextSelection "Right"; }}
        bind "o" {{ SwapTextSelectionEnds; }}
        bind "Enter" {{ Copy; SwitchToMode "Normal"; }}
        bind "Ctrl c" {{ SwitchToMode "Normal"; }}
    }}
    move {{
{move_exit}        bind "n" "Tab" {{ MovePane; }}
        bind "p" {{ MovePaneBackwards; }}
        bind "h" "Left" {{ MovePane "Left"; }}
        bind "j" "Down" {{ MovePane "Down"; }}
        bind "k" "Up" {{ MovePane "Up"; }}
        bind "l" "Right" {{ MovePane "Right"; }}
    }}
    tab {{
{tab_exit}        bind "r" {{ SwitchToMode "RenameTab"; TabNameInput 0; }}
        bind "h" "Left" "Up" "k" {{ GoToPreviousTab; }}
        bind "l" "Right" "Down" "j" {{ GoToNextTab; }}
        bind "n" {{ NewTab; SwitchToMode "Normal"; }}
        bind "g" {{ NewTabGroup; SwitchToMode "Normal"; }}
{tab_groups}        bind "x" {{ CloseTab; SwitchToMode "Normal"; }}
        bind "s" {{ ToggleActiveSyncTab; SwitchToMode "Normal"; }}
        bind "b" {{ BreakPane; SwitchToMode "Normal"; }}
        bind "]" {{ BreakPaneRight; SwitchToMode "Normal"; }}
        bind "[" {{ BreakPaneLeft; SwitchToMode "Normal"; }}
        bind "{{" {{ MovePaneToPreviousTabGroup; SwitchToMode "Normal"; }}
        bind "}}" {{ MovePaneToNextTabGroup; SwitchToMode "Normal"; }}
        bind "1" {{ GoToTabInGroup 1; SwitchToMode "Normal"; }}
        bind "2" {{ GoToTabInGroup 2; SwitchToMode "Normal"; }}
        bind "3" {{ GoToTabInGroup 3; SwitchToMode "Normal"; }}
        bind "4" {{ GoToTabInGroup 4; SwitchToMode "Normal"; }}
        bind "5" {{ GoToTabInGroup 5; SwitchToMode "Normal"; }}
        bind "6" {{ GoToTabInGroup 6; SwitchToMode "Normal"; }}
        bind "7" {{ GoToTabInGroup 7; SwitchToMode "Normal"; }}
        bind "8" {{ GoToTabInGroup 8; SwitchToMode "Normal"; }}
        bind "9" {{ GoToTabInGroup 9; SwitchToMode "Normal"; }}
        bind "Tab" {{ ToggleTab; }}
    }}
    scroll {{
{scroll_exit}        bind "e" {{ EditScrollback; SwitchToMode "Normal"; }}
        bind "s" {{ SwitchToMode "EnterSearch"; SearchInput 0; }}
{scroll_cancel}        bind "j" "Down" {{ ScrollDown; }}
        bind "k" "Up" {{ ScrollUp; }}
{scroll_pages}        bind "d" {{ HalfPageScrollDown; }}
        bind "u" {{ HalfPageScrollUp; }}
{scroll_navigation}        bind "[" {{ ScrollToPreviousPrompt; }}
        bind "]" {{ ScrollToNextPrompt; }}
        bind "m" {{ SelectCommandAtScrollPosition; }}
        bind "," {{ PanPane "Left"; }}
        bind "." {{ PanPane "Right"; }}
        bind ";" {{ PanPane "Up"; }}
        bind "'" {{ PanPane "Down"; }}
        bind "v" {{ FollowPaneCursor; }}
        bind "c" {{ CopyLastCommandOutput; SwitchToMode "Normal"; }}
    }}
    search {{
{scroll_exit}        bind "Ctrl c" {{ ScrollToBottom; SwitchToMode "Normal"; }}
        bind "j" "Down" {{ ScrollDown; }}
        bind "k" "Up" {{ ScrollUp; }}
{page_bindings}        bind "d" {{ HalfPageScrollDown; }}
        bind "u" {{ HalfPageScrollUp; }}
        bind "n" {{ Search "down"; }}
        bind "p" {{ Search "up"; }}
        bind "c" {{ SearchToggleOption "CaseSensitivity"; }}
        bind "w" {{ SearchToggleOption "Wrap"; }}
        bind "o" {{ SearchToggleOption "WholeWord"; }}
        bind "[" {{ ScrollToPreviousPrompt; }}
        bind "]" {{ ScrollToNextPrompt; }}
        bind "m" {{ SelectCommandAtScrollPosition; }}
        bind "," {{ PanPane "Left"; }}
        bind "." {{ PanPane "Right"; }}
        bind ";" {{ PanPane "Up"; }}
        bind "'" {{ PanPane "Down"; }}
        bind "v" {{ FollowPaneCursor; }}
    }}
    entersearch {{
        bind "Ctrl c" "Esc" {{ SwitchToMode "Scroll"; }}
        bind "Enter" {{ SwitchToMode "Search"; }}
    }}
    renametab {{
        bind "Ctrl c" {{ SwitchToMode "Normal"; }}
        bind "Esc" {{ UndoRenameTab; SwitchToMode "Tab"; }}
    }}
    renamepane {{
        bind "Ctrl c" {{ SwitchToMode "Normal"; }}
        bind "Esc" {{ UndoRenamePane; SwitchToMode "Pane"; }}
    }}
    session {{
        bind "n" {{ SwitchToMode "Notifications"; }}
{session_exit}{session_scroll}        bind "d" {{ Detach; }}
        bind "]" {{ FocusHostSession; SwitchToMode "Normal"; }}
        bind "[" {{ FocusGuestSession; SwitchToMode "Normal"; }}
        bind "f" {{ ToggleHostFullscreen; SwitchToMode "Normal"; }}
        bind "w" {{
            SwitchToMode "Normal";
            ToggleCommandPalette
        }}
        bind "c" {{
            LaunchOrFocusPlugin "configuration" {{
                floating true
                move_to_focused_tab true
            }};
            SwitchToMode "Normal"
        }}
        bind "p" {{
            SwitchToMode "Normal";
            ToggleCommandPalette
        }}
        bind "l" {{
            SwitchToMode "Normal";
            ToggleCommandPalette
        }}
    }}
    tmux {{
        bind "[" {{ SwitchToMode "Scroll"; }}
{tmux_passthrough}        bind "\"" {{ NewPane "Down"; SwitchToMode "Normal"; }}
        bind "%" {{ NewPane "Right"; SwitchToMode "Normal"; }}
        bind "z" {{ ToggleFocusFullscreen; SwitchToMode "Normal"; }}
        bind "c" {{ NewTab; SwitchToMode "Normal"; }}
        bind "," {{ SwitchToMode "RenameTab"; }}
        bind "p" {{ GoToPreviousTab; SwitchToMode "Normal"; }}
        bind "n" {{ GoToNextTab; SwitchToMode "Normal"; }}
        bind "Left" {{ MoveFocus "Left"; SwitchToMode "Normal"; }}
        bind "Right" {{ MoveFocus "Right"; SwitchToMode "Normal"; }}
        bind "Down" {{ MoveFocus "Down"; SwitchToMode "Normal"; }}
        bind "Up" {{ MoveFocus "Up"; SwitchToMode "Normal"; }}
        bind "h" {{ MoveFocus "Left"; SwitchToMode "Normal"; }}
        bind "l" {{ MoveFocus "Right"; SwitchToMode "Normal"; }}
        bind "j" {{ MoveFocus "Down"; SwitchToMode "Normal"; }}
        bind "k" {{ MoveFocus "Up"; SwitchToMode "Normal"; }}
        bind "o" {{ FocusNextPane; }}
        bind "d" {{ Detach; }}
        bind "Space" {{ NextSwapLayout; }}
        bind "x" {{ CloseFocus; SwitchToMode "Normal"; }}
    }}
{shared_shortcuts}    shared_except "normal" "locked" "notifications" {{
        bind "Enter" "Esc" {{ SwitchToMode "Normal"; }}
    }}
{primary_modes}}}
"#
    )
}
