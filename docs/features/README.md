# Yinz feature guide

A **session** keeps your shells, editors and coding agents running, even
when you disconnect. Each program runs in a **pane**. A **tab** groups
panes you want to see together.

## Try Yinz in five steps

[Install Yinz](../../README.md#install) and open a terminal outside Yinz.
You don't need a coding agent.

This tour uses the [default shortcuts](../../yinz-config/assets/config/default.kdl).
Press keys joined by `+` together. At a comma, release them before
pressing the next key.

1. **Start a session.** Run this in a project directory. If `work` is
   taken, use another name throughout.

   ```sh
   yinz attach --create work
   ```

   If the first-run wizard opens, press `Esc` on the first screen to
   keep the defaults.

2. **Split the pane.** Press `Ctrl+p`, `r`. Run `ls` in the new shell on
   the right. Press `Ctrl+p`, `f` to make that pane fill the tab. Repeat
   to restore the split.

3. **Open the command palette.** Press `Ctrl+Alt+p` or use `Ctrl+o`, `l`.
   Search for `change theme`, press `Enter` and browse the previews.
   Press `Esc` until you're back in the shell.

4. **Follow a notification.** In the right pane, run this command.

   ```sh
   yinz action notify -- "Review this directory"
   ```

   Press `Alt+Left` to move to the left pane. Press `Alt+a` to jump to
   the pane that sent the notification, then `Alt+u` to return to the left.

5. **Detach and reconnect.** Press `Ctrl+o`, `d`. Both shells keep
   running. Run `yinz attach work` to see them again in this terminal
   or `yinz terminal work` to open them in a native window.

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

| What you want to recover | Where to start |
| --- | --- |
| A pane you left running | [Find a pane or switch sessions](sessions.md#switch-sessions-or-find-a-pane) |
| A prompt, reply or tool result from a finished task | [Browse archived agents](agents.md#return-to-past-work) |
| A window arrangement for a new project | [Save and reuse layouts](workspace.md#save-and-reuse-layouts) |
| A workspace after a restart | [Restore a saved layout](sessions.md#restore-a-saved-layout) |
| A running program after a server crash | [Reclaim a surviving process](sessions.md#reclaim-a-surviving-process) |

For help in a terminal, run `yinz --help` to browse commands,
`yinz setup --check` to locate your configuration or `yinz plugins docs`
to list the offline plugin guides.
