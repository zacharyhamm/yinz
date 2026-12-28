# Yinz feature guide

A **session** keeps programs running while you're disconnected. Each program
runs in a **pane**. A **tab** groups panes you want to see together.

## Try Yinz in five steps

[Install Yinz](../../README.md#install) and open a terminal outside Yinz.
With the [default shortcuts](../../yinz-config/assets/config/default.kdl),
press keys joined by `+` together and release them at each comma.

1. **Start a session.** Run `yinz attach --create work` in a project
   directory. Choose an unused name. If the first-run wizard opens,
   press `Esc` on the first screen to keep the defaults.
2. **Split right.** Press `Ctrl+p`, `r`. Run `ls` in the new shell.
   Press `Ctrl+p`, `f` to fill the tab. Repeat to restore the split.
3. **Open the palette.** Press `Ctrl+Alt+p` or `Ctrl+o`, `l`. Search
   for `change theme`, press `Enter` and browse the previews. Press
   `Esc` until you're back in the shell.
4. **Follow a notification.** Run `yinz action notify -- "Review this directory"`
   in the right pane. Move left with `Alt+Left`. Press `Alt+a` to jump
   to the sender, then `Alt+u` to return.
5. **Detach and reconnect.** Press `Ctrl+o`, `d`. Both shells keep running.
   Reconnect with `yinz attach work` or open a window with `yinz terminal work`.

To try a coding agent, [set up your provider](agents.md#start-a-conversation)
and press `Ctrl+e`, `n` in the session.

## Explore by task

| Guide | What you can do |
| --- | --- |
| [Panes, tabs and layouts](workspace.md) | Arrange panes, open files, search output and save layouts. |
| [Coding agents and projects](agents.md) | Launch agents in worktrees, answer questions and inspect tool calls. |
| [Sessions, sharing and recovery](sessions.md) | Share a session, move running programs or update Yinz. |
| [Terminal windows and display](terminal.md) | Open a native window, resize text and use the clipboard. |
| [Remote sessions and panes](remote.md) | Run a session or a single pane over SSH. |
| [Browser and phone access](web.md) | Reply to agents, approve requests and set up notifications or Siri. |
| [Palette, shortcuts and configuration](configuration.md) | Find commands, change keys, preview themes and save settings. |
| [Shell automation](automation.md) | Run jobs, wait for results and follow events. |
| [Plugins, hooks and shared data](plugins.md) | Customize builtins, install plugins or build your own. |

## Pick up where you left off

- [Find a running pane](sessions.md#switch-sessions-or-find-a-pane) or [browse archived conversations](agents.md#return-to-past-work).
- [Reuse a layout](workspace.md#save-and-reuse-layouts) or [restore a saved session](sessions.md#restore-a-saved-layout).
- After a crash, [check for surviving processes](sessions.md#reclaim-a-surviving-process) before restarting work.
