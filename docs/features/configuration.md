# Command palette, shortcuts and configuration

[All features](README.md) · [Terminal windows](terminal.md) · [Plugins](plugins.md)

## Find an action

Press `Ctrl+Alt+p` or press `Ctrl+o`, then `l`. Type a few words, choose
a result with the arrows and press `Enter`. Press `Esc` to go back.

| Search for | What you can do |
| --- | --- |
| `split right`, `new pane` | Split immediately or open **New pane…** to choose options. |
| `find pane`, `find tab`, `switch session` | [Jump to work by name](sessions.md#switch-sessions-or-find-a-pane). |
| `warp tab`, `warp pane` | [Bring running work into this session](sessions.md#move-running-work). |
| `project`, `spawn`, `archived agents` | Create a project, launch an agent or revisit a run. |
| `layouts`, `plugins` | Browse layouts and manage plugins. |
| `theme`, `configuration` | Preview colors, change a setting or edit a shortcut. |
| `notifications`, `update` | Read past notifications or check an update. |

In most lists, `Ctrl+n` and `Ctrl+p` also move down and up.
`Alt+PageUp` and `Alt+PageDown` scroll long descriptions.

Actions depend on what's available. For example, tab group actions
appear when groups are enabled. The configuration, layout, plugin and
session pages come from [background plugins](plugins.md#explore-the-builtins).

## Keyboard modes and shortcuts

A **mode** changes what the next keys do. For example, `Ctrl+p` enters
Pane mode and `r` splits right. The status bar shows the current mode's
shortcuts. Press `Esc` to return to Normal mode in most cases.

| Prefix | Mode | Common uses |
| --- | --- | --- |
| `Ctrl+p` | Pane | Split, focus, float, rename or select text |
| `Ctrl+t` | Tab | Create, rename, group or synchronize |
| `Ctrl+n` | Resize | Grow or shrink a pane |
| `Ctrl+h` | Move | Reposition a pane |
| `Ctrl+s` | Scroll | Search, copy or open output in an editor |
| `Ctrl+e` | Agent | Launch, duplicate, fork or browse agents |
| `Ctrl+o` | Session | Open tools, switch nested input or detach |
| `Ctrl+b` | Tmux | Use `%` to split right, `"` to split down or `c` to open a tab |

### Pass shortcuts to a program

Press `Ctrl+g` to enter Locked mode. Most keys now go to the program.
`Ctrl+Alt+p` still opens the palette with the default bindings.

- Press `Ctrl+g` again to unlock.
- To send a literal `Ctrl+g` and stay locked, press `Ctrl+g`, then `g`
  within 250 ms. Set `locked_escape_timeout_ms 0` to unlock immediately
  and disable this sequence.

### Change a shortcut

Press `Ctrl+o`, then `c` to change the leader keys. Press `Tab` there to
see presets. **Unlock First** starts locked. Press `Ctrl+g` to unlock,
then a single letter such as `p` for Pane mode.

For individual keys, open **Configuration → Key bindings** or override
the [default bindings](../../yinz-config/assets/config/default.kdl) in
`config.kdl`. Run `yinz plugins keys "Alt u"` in the session to check
what `Alt+u` does in each mode.

This example frees `Alt+u` for Readline and binds `Alt+z` to return from
a notification in Normal mode.

```kdl
keybinds {
    unbind "Alt u"
    normal {
        bind "Alt z" { ReturnFromNotification; }
    }
}
```

A binding can run several actions in order. To share shortcuts across
modes, use `shared`, `shared_among` or `shared_except`. With
`keybinds clear-defaults=true`, supply a complete replacement, including
a way to unlock and detach.

## Change settings while you work

Open **Configuration…** and search for a setting like **Agent width
(columns)**, **Context menu** or **Environment variables**. Each row
shows where its value comes from. **Default** means the shipped value,
**Saved** means a file and **Session** means a temporary override,
including one passed at startup.

| Choice | Effect |
| --- | --- |
| **Apply to this session** | Change the setting for every client until the session ends. |
| **Save permanently** | Write the change to `config.d/yinz-managed.kdl`, leaving your own files alone. |
| **Undo session change** | Return to the saved value. |
| **Forget saved change** | Remove the saved override so your own settings can take effect. |

Each setting says when it takes effect. For example, [web access](web.md)
requires a new session. In a remote session the palette edits the server's
configuration.

Use **Advanced editor…** to review several changes together or restore
removed entries. Drafts survive closing the palette. Reloading the
configuration plugin or ending the session discards them.

### Try a setting from the shell

To try full pane borders, run this inside Yinz.

```sh
yinz action reconfigure --kdl 'pane_frame_style "full"'
```

The change lasts until the session ends or any saved setting changes,
even an unrelated one. **Apply to this session** in the palette survives
those edits. To keep the change, repeat the command with `--write`.

```sh
yinz action reconfigure --write --kdl 'pane_frame_style "full"'
```

You can also supply KDL via `--file` or standard input. Some
[native window settings](terminal.md#adjust-the-native-window) require
`--write`. Omitting it for one of those changes rejects the whole request.

## Set up configuration files

| Command | What it shows |
| --- | --- |
| `yinz setup --check` | Active directories and problems with the main configuration, themes or referenced layouts |
| `yinz setup --dump-config` | Shipped defaults |
| `yinz setup --dump-layout compact` | The compact layout as KDL |

Keep just your changes in `config.kdl`. Yinz loads the defaults, then
`config.kdl`, then `config.d/*.kdl` in filename order. Later settings
can override earlier ones.

If an edit has no effect, check `config.d/yinz-managed.kdl`. For example,
saving a preset in the first-run wizard replaces the keymap from
`config.kdl`. Use `--config-dir` to select a different configuration
directory. `--config` changes the main file alone, so the same `config.d`
overrides still apply.

For a compact layout with shorter agent lines and longer scrollback, try
this in `config.kdl`.

```kdl
default_layout "compact"
pane_frame_style "titles"
max_agent_width 100
scroll_buffer_size 20000
notification_position "bottom-right"
notification_timeout 8
screensaver false
```

`screensaver` controls the idle animation. Use `disable_splash_screen` for
the startup animation. See the [annotated defaults](../../yinz-config/assets/config/default.kdl)
and [layout examples](workspace.md#save-and-reuse-layouts) for more.

For shell integration, `yinz setup --generate-completion zsh` prints
completions and `yinz setup --generate-auto-start zsh` prints a startup
script to review before adding to your shell. Bash and Fish support
both. Elvish supports completions.

## Choose colors

In **Change theme…**, browse the previews and choose **Apply to this
session** or **Save permanently**. You can also edit colors in
**Configuration…**, choose a [shipped theme](../../yinz-config/assets/themes/)
or load your own from a theme directory.

To switch between a dark and a light theme, add both names to `config.kdl`.

```kdl
theme_dark "nightfox"
theme_light "dayfox"
```

Run `yinz action toggle-theme` to switch, or choose one with
`yinz action set-dark-theme` or `yinz action set-light-theme`.
Your terminal's appearance can change the interface you see. Applications
in shared panes still receive the [session's colors](../TERMINAL_COLORS.md).
Set `agent_theme_mapping "off"` to keep [agents' own colors](../agent-theme-mapping.md).

## Act on notifications and return to work

In a Yinz shell, send a notification from the current pane.

```sh
yinz action notify -- "Review the build output"
```

Switch panes, then click the notification or press `Alt+a` to activate
the latest pending one. If that moves focus, `Alt+u` returns you to the
previous pane, even across tabs.

Press `Ctrl+o`, then `n` for notification history. Move with arrows or
`j` and `k`. Press `Space` for details, `Enter` to activate or `Esc` to leave.
The palette's **Notifications…** also shows past entries, including
suppressed ones.

Programs can send desktop notifications through OSC 9, 99 and 777.
Set `host_notification_protocol` to choose automatic forwarding, a host
protocol, a bell or `"off"`. Native windows use in-app notifications and
desktop attention requests. See [phone alerts](web.md#enable-push-notifications)
and [notification policies](../NOTIFICATIONS.md) for more delivery options.
