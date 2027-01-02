# Command palette, shortcuts and configuration

[All features](README.md) · [Terminal windows](terminal.md) · [Plugins](plugins.md)

## Find an action

Open the palette with `Ctrl+Alt+p` or `Ctrl+o`, `l`. Type a few words,
move with the arrows and press `Enter` to choose or `Esc` to go back.
Most lists also accept `Ctrl+n` and `Ctrl+p`. Use `Alt+PageUp` and
`Alt+PageDown` to scroll long descriptions.

Try `find pane` to [jump to work](sessions.md#switch-sessions-or-find-a-pane),
`warp tab` to [move it here](sessions.md#move-running-work) or `theme` to
preview colors. Some actions depend on enabled features or
[background plugins](plugins.md#explore-the-builtins).

## Create your own palette actions

A macro is a row in the palette that runs the commands you choose. Use
**Create macro…** to write one. **Edit macro…** changes, renames or deletes it.
You can also write macros in `config.kdl`:

```kdl
macros {
    "Review branch" {
        description "Check out a branch beside its log"
        aliases "pr" "checkout"
        arg "branch" default="main" label="Branch"
        arg "side" { choices "right" "down"; }
        new-tab name="{branch}"
        WriteChars "git switch {branch}\n"
        new-pane "git" "log" "{branch}" placement="{side}"
    }
}
```

Each line is one step. A step is a command from the table below, or any
action that [a key can run](../../yinz-config/assets/config/default.kdl), such
as `WriteChars` or `GoToTab`. Steps run in order on the pane that has focus
then, so the text above goes to the new tab. A macro stops at the first step
that fails and says why.

`arg` declares a value that the palette asks for. `{branch}` stands for it in
any text. Add `default`, `label`, `type="number"` or `choices` as needed.
**Values are not escaped.** In a shell command, such as
`WriteChars` or `new-pane "sh" "-c" …`, a value can contain shell syntax.

### Run a macro with a key or from a script

```kdl
keybinds {
    normal { bind "Alt r" { RunMacro "Review branch" branch="main" side="right"; }; }
}
```

```sh
yinz action run-macro "Review branch" --arg branch=main --arg side=right
```

The palette asks for values you leave out. The shell command waits for the
last step. It fails if the macro does, or if you close the palette without
filling them in. If the last step opens the palette, as `spawn-agent`,
`duplicate-agent` and `plugin-action` do, success means only that the page
opened. The page shows what happens after that.

`RunMacro` also works in `context_menu`, but not inside another macro.

### Palette commands

Every argument is optional unless marked. `new-tab "logs"` is short for
`new-tab name="logs"`. Pane commands also take a program to run, such as
`split-right "htop"`.

| Command | Arguments |
| --- | --- |
| `new-pane` | program, `placement` (`automatic`, `tiled`, `right`, `down`, `floating`), `name`, `cwd` |
| `floating`, `split-right`, `split-down` | program, `name`, `cwd` |
| `new-tab` | `name`, `cwd` |
| `rename-pane`, `rename-tab`, `rename-tab-group` | `name` |
| `close-pane`, `close-tab`, `close-tab-group` | None. **They do not ask first.** |
| `new-tab-group` | |
| `switch-tab-group`, `switch-project` | `name` |
| `fullscreen`, `float`, `floating-visible` | |
| `move-pane-new`, `move-pane-previous`, `move-pane-next` | |
| `move-tab-left`, `move-tab-right` | |
| `change-theme` | `name`, `save` (`true` keeps it for new sessions) |
| `detach` | |
| `spawn-agent` | `kind` (required, such as `claude`), `in` (`directory`, `project`, `worktree`, `new-tab`, `new-tab-group`) |
| `duplicate-agent`, `fork-agent` | |
| `agents`, `archived-agents`, `resume-past-agent`, `resume-agent-by-worktree`, `agent-filters` | |
| `create-project`, `adopt-project` | |
| `warp-tab`, `warp-pane` | |
| `create-macro`, `edit-macro` | |
| `plugin-action` | `provider`, `action` (both required) |

A rename, switch or theme command without a name opens its palette page.
So do the agent, project, warp, macro and plugin commands. Such a step must
be the last one.

`plugin-action` runs a palette action of a plugin by its ID. The built-in
plugins have these:

| `provider` | `action` |
| --- | --- |
| `sessions` | `switch-session`, `find-tab`, `find-pane`, `new-session`, `new-remote-session`, `resurrect`, `rename` |
| `layouts` | `layouts`, `save-layout`, `import-layout` |
| `plugins` | `plugins`, `focus`, `reload`, `close`, `load` |
| `configuration` | `configuration` |

A `config.d` file replaces a macro of the same name. The palette saves to
`config.d/yinz-managed.kdl`, so it cannot change a macro that a later file
defines, and says so. The **Configuration** pages do not list macros or offer
`RunMacro` for a key or menu item. Write those bindings in `config.kdl`.

## Keyboard modes and shortcuts

The status bar shows the current mode's shortcuts. Press the prefix,
release it and press the next key. For example, `Ctrl+p`, `r` splits right.
In most modes `Esc` returns to Normal.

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

Open **Configuration…** and search for a setting. Each row shows the
source of its value. **Default** means the shipped value, **Saved** a file
and **Session** a temporary override, including startup options.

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

Inside Yinz, try full pane borders for this session.

```sh
yinz action reconfigure --kdl 'pane_frame_style "full"'
```

Any saved settings change clears this temporary override. The palette's
**Apply to this session** survives those edits. Add `--write` to save
permanently. Some [native window settings](terminal.md#adjust-the-native-window)
require it or the whole request fails. You can also pass KDL via `--file`
or standard input.

## Set up configuration files

| Command | What it shows |
| --- | --- |
| `yinz setup --check` | Active directories and problems with the main configuration, themes or referenced layouts |
| `yinz setup --dump-config` | Shipped defaults |
| `yinz setup --dump-layout compact` | The compact layout as KDL |

`yinz setup --check` lists unknown top-level settings in the main file and
suggests close matches, such as `mouse_mode` for `mouse_mod`. Yinz ignores
these settings and the check still succeeds. The log also lists unknown
settings by file, including those in `config.d`. On Unix, read the log at
`${TMPDIR:-/tmp}/yinz-$(id -u)/yinz-log/yinz.log`.

Yinz loads shipped defaults, then `config.kdl`, then `config.d/*.kdl` in
filename order. Keep only overrides in your files. If an edit has no
effect, check `config.d/yinz-managed.kdl`. A saved wizard preset, for
instance, replaces earlier key bindings.

`--config-dir` changes the directory. `--config` changes only the main
file, so the same `config.d` overrides still apply.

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

The native window and terminal client start the screensaver after 60 seconds
without input. Set `screensaver_idle_timeout 120` to wait two minutes or
`screensaver false` to turn it off. Both settings go at the top level of
`config.kdl`. The native window picks up saved changes while open.

Mouse activity postpones the screensaver. Once it starts, the first key
or paste wakes the session without sending that input to it.
`disable_splash_screen` controls only the startup animation.

See the [annotated defaults](../../yinz-config/assets/config/default.kdl)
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

Click a notification or press `Alt+a` to activate the latest pending one.
If focus moves, press `Alt+u` to return, even across tabs.
[Try it in the tour](README.md#try-yinz-in-five-steps).

Press `Ctrl+o`, then `n` for notification history. Move with arrows or
`j` and `k`. Press `Space` for details, `Enter` to activate or `Esc` to leave.
The palette's **Notifications…** also shows past entries, including
suppressed ones.

Programs can send desktop notifications through OSC 9, 99 and 777.
Set `host_notification_protocol` to choose automatic forwarding, a host
protocol, a bell or `"off"`. Native windows use in-app notifications and
desktop attention requests. See [phone alerts](web.md#enable-push-notifications)
and [notification policies](../NOTIFICATIONS.md) for more delivery options.
