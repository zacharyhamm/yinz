# Manage agents from a browser or phone

[All features](README.md) · [Agents and projects](agents.md) · [Sessions](sessions.md)

Use the web app to read replies, answer questions or type in an agent's
terminal. One Yinz session serves the app. You can also work with agents
in other sessions on the same machine, called **peer sessions**.

## Sign in for the first time

Web access is off by default. On the machine running Yinz,
[install the web files](../../README.md#install) with the binary.

1. Run `yinz set-password`. Enter and confirm at least 12 characters.
2. Enable **Web app** under **Configuration → Web access**, or add
   `web { enabled true; }` to `config.kdl`.
3. Start a new session from a shell outside Yinz, such as
   `yinz --session desk` with an unused name.
4. In another shell, run `yinz web status`. Check which session owns
   the port and whether **Application** is ready. For errors, see
   [listener recovery](../WEB.md#listener-ownership-and-recovery).
5. Open `http://127.0.0.1:7419/` on that machine and sign in. From a
   phone use the [private HTTPS address](#connect-a-phone).

Opening the app without a specific link returns you to your last agent
and tab, tab group or registered section. The app opens Agents if the
local agent has no recorded run, the agent and run no longer match, or
the group is gone. Choose **Remember this device** to keep your place
after closing the browser. Otherwise the app remembers it only in the
current browser tab.

## Find work that needs you

**Agents** groups conversations by session and tab group. Badges mark
peer sessions, SSH hosts, Bubblewrap checkouts and desktop focus.
Within a group, agents that **Finished** come first, followed by agents
waiting for an answer to a question, then everyone else. Each set is
ordered by the newest recorded prompt from any source, including automation.
Select the waiting count to find the next question or **Needs you in
other groups** to look outside the current group.

- On a phone, use **Switch group** and **Next**.
- On wide screens, use **Waiting** to filter the current group.
  **Finished** means an agent became idle while you were looking
  elsewhere. Check its latest reply for the result. Opening the card clears
  the badge without moving the card. New agent activity can reorder the list.

## Read a run and respond

Open an agent's card and choose a view. The title shows the worktree,
branch, model and effort when available. The worktree label uses the last
part of the working directory. If the branch has the same name, it appears
only once.

| View | What you can do |
| --- | --- |
| **Timeline** | Read prompts, replies and tool activity. Open long messages in the reader or preview local files. |
| **Term** | Type in the live pane, send keys, paste or copy text. Press `F6` to move keyboard focus out of the terminal. |
| **Split** | Show the timeline and terminal together in windows at least 1100 CSS pixels wide. The Inspector stays open or closed as you left it. Below 800 pixels of center space, the timeline stacks above the terminal. |
| **Details** or **Inspector → Info** | Check usage or follow **Previous run**, **Original run** and **Latest**. Earlier runs are read-only. |

At the top of **Reader**, use **A−** and **A+** to resize the text.
Choose **Serif** or **Sans-serif** for prose. Code stays monospaced.
Your browser remembers both settings.

Each card previews the latest reply in the main conversation. For Codex,
Yinz records completed messages from the active turn and fills gaps from
the local transcript as hooks arrive. Earlier replies recovered this way
appear at their original times when timestamps are available.

When you switch agents and come back, Yinz remembers your choice of
**Timeline**, **Term** or **Split** for each live agent until you reload
the page.

### Answer a question or approval request

Use **Timeline** for question forms, tool permissions and
Claude plan approval. Review the tool and its arguments before choosing
**Allow once**. The decision applies to that request only.

Claude Code and Codex questions have forms in supervised panes on the web
server's machine, including peer sessions and Bubblewrap panes. Any other
agent, including one from a plugin, has them where its hooks run
[`yinz agent question`](../AGENT_CLI.md#ask-a-question-from-a-hook).

All of these forms, also for Claude Code and Codex, need the agent to run under
the pane's own process. An agent inside a terminal multiplexer server, such as
tmux, has none. Use **Term** for it.

Claude Code tool permissions appear in the same panes. For any other agent they
appear where its hooks run
[`yinz agent permission`](../AGENT_CLI.md#request-permission-from-a-hook).
The request names the agent that asks. If it closes without a decision, the
tool is not allowed.

What hooks ask with these commands also works in SSH panes. While the connection
is down it cannot be answered. An open request comes back when the pane
reconnects or another session takes it over. Both machines need a Yinz version
with the command.

For Claude Code and Codex in SSH panes, or dialogs without a form,
use **Term**. **Send keys** previews up to eight keys. **Interrupt** asks
before sending Esc.
**Focus on desktop** selects the pane even in another local session.

If desktop scrollback pauses input, return that pane to the bottom.
After a disconnect, check the input line for partial text.

## Send prompts and recover drafts

By default, `Enter` sends and `Shift+Enter` adds a line. On a wide screen,
select the caption beside **Send** to require `Ctrl+Enter` or `Cmd+Enter`.
**Sending can replace a draft in the agent's terminal.**

**Past prompts** lists the 100 newest distinct prompts across agents and
sessions. The filter searches every stored prompt for all of its words, in
any order, and shows the 100 newest matches. Add an agent kind, such as
`codex`, to narrow them. Choosing one replaces your draft. **Undo** brings
the draft back until you edit or send the prompt. Claude, Codex, Pi and
plugin agents that declare it also accept
[slash commands](../WEB.md#slash-commands). Check Term for results or a
new dialog.

Answer open dialogs before sending a follow-up. Some agents accept
messages while working. **Queued** means the agent may pick it up later.

| Card label | What to do |
| --- | --- |
| **Draft** | Finish or delete the unsent text. |
| **Not sent** | Put the failed message back in the prompt box to edit or resend it. |
| **Check message** | The message may have arrived. Inspect Timeline and Term before choosing **Retry same submission**. |

Drafts and pending messages survive reloads in the same tab, and so does
a draft that **Undo** can bring back.
**Closing the tab loses them**, even on remembered devices.
See [retry behavior](../WEB.md#prompt-safety) and
[conversation changes](../WEB.md#target-changes).

## Start and organize agents

1. Choose **+ Start agent** or **+** on a phone. Select a provider and a
   [registered project](agents.md#set-up-a-project).
2. Find a worktree by branch or path, or choose **Create new worktree**
   and enter a branch name.
3. Submit the form. The new tab opens in the displayed group if it belongs
   to the session serving the app. Otherwise it opens in that session's
   active group.

If the launch times out, reopen the form in the same browser tab and
choose **Check launch** before starting another. The original agent
may already be running. Forgetting a launch does not cancel it.

For agents in the serving session, use **More actions** or the toolbar.
**Dupe** and **Fork** start new conversations in the same directory,
host and tab group. Fork lets you choose a different provider. **Move**
keeps the pane and conversation together. **Close** asks first and
preserves [recorded history](agents.md#return-to-past-work).

Manage peer panes in their own session. You can still use Term, send
prompts and keys, and request desktop focus here.

## Connect a phone

A signed-in browser can run commands and approve tool requests.
**Keep the listener on loopback. Never enable Funnel.**

Run `yinz web status --https-port 7443` on the host. Review the proposed
Tailscale Serve command and follow the [deployment checks](../WEB.md#http-policy-and-optional-tailnet-access).
Open the private HTTPS address on your phone and sign in.

### Enable push notifications

On iPhone or iPad with iOS or iPadOS 16.4 or later, open the HTTPS address
in Safari. Choose **Share → Add to Home Screen**, launch Yinz from that
icon and sign in. Choose **Menu → Enable notifications** and allow delivery.

Tap a notification to open Agents. For missing alerts, see
[push requirements](../WEB.md#push-notifications-on-iphone-and-ipad).

## Manage sign-ins

Use **Remember this device** to keep a sign-in across browser restarts.
[Idle and absolute expiry](../WEB.md#bearer-sessions-and-native-endpoints)
still apply. Choose **Log out** to end this sign-in or **Log out all**
(**Menu → Log out everywhere** on narrow screens) to revoke every
sign-in, including push delivery.

Password commands and `yinz web status` always run locally. Run them on
the server machine. If you use a custom `--data-dir`, pass the same one.

| Command | Effect |
| --- | --- |
| `yinz set-password --revoke-sessions` | Sign out all devices and keep the password. |
| `yinz set-password` | Set a new password and sign out all devices. |
| `yinz set-password --clear` | Remove the password and release the listeners. |

## Customize the app

Plugins can [add sections](../PLUGIN_SDK.md#adding-a-section) beside Agents.
A plugin can also [link a badge on an agent card](../PLUGIN_SDK.md#linking-an-agent-card-to-a-section)
to its section. For example, **#3618 · triaged** opens the issue. The main
card opens the agent. Use Tab to reach the link and Back to return to Agents.

Open **Inspector → Info** or, on a phone, **Details** to see the same
fields below the run details. Each section has its own card. For example,
the [external fixture](../../yinz-plugin-sdk/src/unit/sections.rs) shows
**#3618 · triaged**, **Fix login** and **Assignees: Jo, Sam** under **Lab**.
Follow the issue link to Lab, or select the Lab heading to collapse the card.
These fields follow the live agent and disappear in earlier runs.

At 720 px and wider, a plugin can also [add an Inspector tab](../PLUGIN_SDK.md#adding-an-inspector-tab).
For example, choose **Lab** to read a linked discussion alongside the
Timeline or terminal. Use Left and Right to switch tabs, or Home and End
to jump to the first and last. Switching to another matching agent keeps
the tab open and loads that agent's view. If the match disappears, the
Inspector returns to **Info**. Hiding a view stops its requests and runs
the plugin's cleanup. On phones, use the card in **Details**.

On **Timeline**, a plugin can repeat the link in the toolbar and add a short
note beside a specific message. The section name identifies the note.
Use Back to return to your place. Links and notes require a matching live
run and disappear when the plugin unloads. They stay out of stored history.

For plugin actions, open **⋯** on the agent card, **Inspector → Info** or
phone **Details**. On **Timeline**, look beside the selected event for a
button with the plugin's name. Tap it or use Tab and Enter. **Working…**
means the request is pending. If the agent or plugin changed, refresh and
select the action again.

For example, **Draft comment** in the external fixture opens the selected
assistant reply even if a newer reply has arrived. Edit it and choose
**Post comment** to send it, or **Cancel** to discard it. If posting fails,
the error appears beside the draft and you can edit it again.

Agents refreshes plugin registrations automatically. Reload an open section page after its plugin changes. You can also
[customize the title or replace the app](../WEB.md#builtin-mobile-app)
while Yinz handles sign-in and access checks.
