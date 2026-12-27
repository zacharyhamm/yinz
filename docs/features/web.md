# Manage agents from a browser or phone

[All features](README.md) · [Agents and projects](agents.md) · [Sessions](sessions.md)

Use the web app to read replies, answer questions or type in an agent's
terminal. One Yinz session serves the app. You can also work with agents
in other sessions on the same machine, called **peer sessions**.

## Sign in for the first time

Web access is off by default. On the machine running Yinz, check that
your [installation](../../README.md#install) includes the web files.

1. Run `yinz set-password`. Enter and confirm a password of at least
   12 characters. Input is hidden.
2. Open **Configuration → Web access** in the command palette and enable
   **Web app** for future sessions. Or add this to `config.kdl`.

   ```kdl
   web {
       enabled true
   }
   ```

3. Start a new session from a shell outside Yinz. For example, run
   `yinz --session desk` with an unused name.
4. In another shell, run `yinz web status`. Check which session serves
   the app and whether it's ready.
5. On that machine, open `http://127.0.0.1:7419/` and sign in.
   On a phone, `127.0.0.1` points to the phone itself. Use the
   [private HTTPS address](#connect-a-phone) instead.

Web settings take effect when a session starts. If several sessions use
the same port, another can take over when the first releases it. If the
page won't load, check the **Application** line in `yinz web status`
and follow the [recovery instructions](../WEB.md#listener-ownership-and-recovery).

## Find work that needs you

**Agents** groups conversations by session and tab group. Each card
shows the agent's state and a preview of the latest reply when available.
Badges identify peer sessions, SSH hosts, Bubblewrap checkouts and the
pane focused on your desktop. Peer changes can take a moment to appear.

Select the waiting count to find the next agent that needs an answer.
**Needs you in other groups** lists questions outside your current group.

- On a phone, use **Switch group** to browse groups and **Next** after
  answering a question.
- On a wide screen, **Tab Groups** shows waiting counts. Choose **Waiting**
  to filter the current group. **Finished** means an agent became idle
  while you were viewing another agent. Check its reply for the result.

## Read a run and respond

Open an agent's card and choose a view.

| View | What you can do |
| --- | --- |
| **Timeline** | Read prompts, replies and tool activity. Open long messages in the reader or preview local files. |
| **Term** | Type in the live pane, send keys, paste or copy text. Press `F6` to move keyboard focus out of the terminal. |
| **Split** | Read the timeline beside the terminal. Requires a window at least 1100 CSS pixels wide and 800 pixels for the center panel. Opening the Inspector returns to Term. |
| **Details** or **Inspector → Info** | Check usage or follow **Previous run**, **Original run** and **Latest**. Earlier runs are read-only. |

### Answer a question or approval request

When a form appears in **Timeline**, you can answer there or in **Term**.

| Request | What to do in Timeline |
| --- | --- |
| Claude Code or Codex question | Select your answers and choose **Submit answers**. |
| Claude tool permission | Review the tool and its arguments, then choose **Allow once** or **Deny**. |
| Claude plan | Review the plan, then choose **Approve plan in Manual mode** or **Keep planning**. |

Forms require a provider that reports the request and a supervised pane
on the web server's machine. Peer sessions and Bubblewrap panes qualify.
For SSH panes or dialogs without a form, use **Term**.

- **Send keys** previews up to eight keys, useful for menus that need an
  arrow key followed by `Enter`. Wider screens also offer **Instant** to
  send one key at a time.
- **Interrupt** asks for confirmation and sends `Esc`.
- **Focus on desktop** (**Focus** on larger screens) selects the pane on
  your desktop, even in another local session.

If Term warns about missing keystrokes after reconnecting, check the
input line for partial text before continuing. If input pauses while
someone scrolls up on the desktop, return that pane to the bottom.

## Send prompts and recover drafts

By default, `Enter` sends and `Shift+Enter` adds a line. On a wide screen,
select the caption beside **Send** to require `Ctrl+Enter` or `Cmd+Enter`.
**Sending can replace a draft in the agent's terminal.**

**Past prompts** searches the 500 newest distinct prompts across agents
and sessions. Choosing one appends it to your draft. Claude, Codex and Pi
also accept [slash commands](../WEB.md#slash-commands). Check Term for
results or a new dialog.

Answer open dialogs before sending a follow-up. Some agents accept
messages while working. **Queued** means the agent may pick it up later.

| Card label | What to do |
| --- | --- |
| **Draft** | Finish or delete the unsent text. |
| **Not sent** | Put the failed message back in the prompt box to edit or resend it. |
| **Check message** | The message may have arrived. Inspect Timeline and Term before choosing **Retry same submission**. |

A retry uses the original message ID and text. Yinz never retries
automatically. If the pane starts another conversation, you can use the
old message as a new draft. Drafts and pending messages survive a reload
in the same tab. **Closing the tab loses them**, even with **Remember this
device**. See [prompt delivery](../WEB.md#prompt-safety) and
[conversation changes](../WEB.md#target-changes).

## Start and organize agents

1. Choose **+ Start agent** or **+** on a phone. Select a provider and a
   [registered project](agents.md#set-up-a-project).
2. Find a worktree by branch or path, or choose **Create new worktree**
   and enter a branch name.
3. Submit the form. The new tab opens in the displayed group if it belongs
   to the session serving the app. Otherwise it opens in that session's
   active group.

If the connection drops or the wait expires, reopen the form in the
same browser tab and choose **Check launch**. Check the agent list before
starting again. The original agent may already be running.

For agents in the session serving the app, open **More actions** on a
phone or use the toolbar on larger screens.

- **Dupe** starts a fresh conversation with the same provider. **Fork**
  lets you choose another provider. Both reuse the directory and host in
  a new tab in the same group.
- **Move** keeps the pane and conversation together across tabs and groups.
- **Close** asks for confirmation, keeps recorded history and refuses to
  close other panes along with the agent.

For peer sessions, you can still send prompts and keys, use Term and
request desktop focus. Manage the pane in its own session. Use the
[agent archive](agents.md#return-to-past-work) to search older runs.

## Connect a phone

A signed-in browser can control programs and approve tool requests.
**Keep the listener on loopback.** Use Tailscale Serve for private HTTPS
access on your tailnet. Never expose the app with Funnel.

1. On the host, run `yinz web status --https-port 7443` to see the
   detected Serve configuration and a suggested command.
2. Review the suggestion and configure Serve to forward HTTPS to your
   listener (by default `http://127.0.0.1:7419`).
3. Follow the [deployment checks](../WEB.md#http-policy-and-optional-tailnet-access).
   Open the private HTTPS address on your phone and sign in.

### Enable push notifications

On iPhone or iPad with iOS or iPadOS 16.4 or later, open the HTTPS address
in Safari. Choose **Share → Add to Home Screen**, launch Yinz from that
icon and sign in. Choose **Menu → Enable notifications** and allow delivery.

Notifications can arrive while the app is closed, including from detached
sessions sharing the data directory. Session notification policies still
apply. Delivery is best effort. Tap a notification to open Agents.
See [push setup and verification limits](../WEB.md#push-notifications-on-iphone-and-ipad).

### Use Siri

Choose **Menu → Add to Siri** and install **Talk to Yinz**. Return to Yinz,
choose **Create pairing link** and press **Pair this phone** within five
minutes. Pair again if the listener restarts.

Say “Siri, Talk to Yinz,” then try “Find the waiting agents” or “Read
its latest reply.” You can also search replies, dictate a prompt, check
for an answer or start a conversation in a project worktree.
See [Siri commands and pairing](../WEB.md#talk-to-yinz-with-siri).

## Manage sign-ins

By default, closing the tab ends your browser's sign-in. **Remember this
device** keeps it across restarts. After 12 hours of inactivity, or 14 days
on a remembered device, you must sign in again. The default maximum
lifetime is 30 days.

Choose **Log out** to end this sign-in. To revoke all sign-ins, confirm
**Log out all** in the command bar or **Menu → Log out everywhere** on a
narrow screen. Revocation also stops push delivery and Siri access.

Password commands and `yinz web status` always run locally. Run them on
the server machine. If you use a custom `--data-dir`, pass the same one.

| Command | Effect |
| --- | --- |
| `yinz set-password --revoke-sessions` | Sign out all devices and keep the password. |
| `yinz set-password` | Set a new password and sign out all devices. |
| `yinz set-password --clear` | Remove the password and release the listeners. |

## Customize the app

Plugins can [add sections](../PLUGIN_SDK.md#adding-a-section) beside Agents.
Reload the page after a section changes. You can also
[customize the title or replace the app](../WEB.md#builtin-mobile-app)
while Yinz handles sign-in and access checks.
