# Plugins, hooks and shared data

[All features](README.md) · [Configuration](configuration.md) · [Automation](automation.md)

Plugins provide the tab bar, file browser, agent launcher and other parts
of Yinz. They can draw in a pane, add actions to the palette or run in
the background.

## Explore the builtins

Open the file browser in a floating pane from a shell inside Yinz.

```sh
yinz plugin --floating -- yinz:strider
```

In the command palette, choose **Plugins…** to inspect, focus, reload or
close a running plugin. **Load plugin…** accepts an alias, URL or file.
You can edit the configuration before loading it.

| Feature | Builtins |
| --- | --- |
| Tabs, groups, shortcuts and status | `tab-bar`, `status-bar`, `compact-bar` |
| File browsing, fuzzy search and links | `strider`, `file-finder`, `link` |
| Keyboard setup, right-click menus, pane selection and quit confirmation | `configuration`, `context-menu`, `multiple-select`, `quit-confirmation` |
| Management pages in the palette | `session-palette`, `layout-palette`, `plugin-palette`, `configuration-palette` |
| Launching agents, handling exits and sending notifications | `new-agent`, `agent-exit`, `agent-policy` |
| [Projects, live agents and archives](agents.md) | `agent-service`, `project-store` |
| [Browser and phone access](web.md) | `web` |
| [Host commands](../PLUGINS.md#run-a-host-command-from-the-cli) and development tests | `host-command`, `shared-test` |

Prefix a name with `yinz:` to use a builtin directly. An **alias** gives
a plugin a name and optional settings. For example, `duplicate-agent`
and `fork-agent` both use `yinz:new-agent` with different settings.
The [default configuration](../../yinz-config/assets/config/default.kdl)
lists aliases and services that start automatically.

### Customize a file picker

With `fzf` and the Markdown viewer `glow` installed on the session host,
add this alias to `config.kdl`.

```kdl
plugins {
    file-finder location="yinz:file-finder" {
        open_md "glow -p"
    }
}
```

Press `Alt+e` and choose a Markdown file. It opens in `glow`. Other
extensions still use your editor.

Yinz splits the command on whitespace and appends the path unless you
include a `{}` placeholder. Quotes have no special meaning. For arguments
containing spaces, plugin readers or custom search roots, see
`openers_json` and `listing_json` in the default configuration.

### Set plugin text sizes

In a native window, this makes Strider larger and restores the tab bar,
other bars and pane titles to normal size.

```kdl
plugin_text_sizes {
    strider "125%"
    tab-bar "normal"
}
```

These [defaults](../PLUGINS.md#default-text-size) apply to tiled and
floating panes. You can also [group plugins in an overlay](../PLUGINS.md#overlay-plugin-tabs)
or [put several plugins in one pane](workspace.md#put-several-plugins-in-one-pane).

## Respond to events

A **session hook** assigns one plugin to an event. To get a notification
when an agent needs an answer, run this inside Yinz.

```sh
yinz action set-hook agent_waiting agent-policy
```

To remove the binding, run `yinz action set-hook agent_waiting`.
Without `--write`, either change is lost when the session ends or any
saved setting changes, even an unrelated one. Add `--write` to keep it.
You can also edit **Configuration → Hooks**.

| Hook | When it runs |
| --- | --- |
| `session_start` | The first client connects to a new session. |
| `pane_exit` | A command running in its own pane exits. |
| `agent_start` | Yinz starts tracking an agent. |
| `agent_waiting` | An agent needs an answer or permission. |
| `agent_idle` | An agent returns to idle. |
| `agent_exit` | An agent exits and its pane stays open. The plugin takes the pane's place. |
| `context_menu` | A right-click requests a menu. |
| `notification` | A [notification policy](../NOTIFICATIONS.md) can change or suppress delivery. |

**Provider hooks** send information in the other direction. Use
[`yinz hooks install`](agents.md#set-up-activity-reports) to let a coding
agent report its activity to Yinz.

## Load an external plugin

**Review the source, runner and build command before loading.** External
plugins run as the session server's user. Yinz grants declared permissions
without a prompt. They govern calls into Yinz and don't restrict the
program's access to the machine.

For a complete example with source and build instructions, try the
[Rust clock](../PLUGINS.md#rust-clock). If you already have a protocol v1
executable at `panel/panel` that supports `render`, save this manifest
as `panel/plugin.kdl`.

```kdl
runner "exec"
command "./panel"
pane
permissions "ReadApplicationState"
```

The command path is relative to the manifest. Omit `pane` for a plugin
that runs without drawing. Manifests can also declare a build command,
named workers and agent providers. A [configured runner](../PLUGIN_RUNNERS.md#configured-runner-example)
lets several plugins use the same interpreter.

### Check and launch the plugin

In a Yinz shell, start in the directory containing `panel/`.

1. Run `yinz plugins check ./panel/plugin.kdl --json`. This checks the
   manifest and paths without building or running the program. In this
   example, the executable must already exist.
2. For a floating pane, run `yinz plugin --floating -- "file:$PWD/panel/plugin.kdl"`.
   To start it hidden, use `yinz plugins start ./panel/plugin.kdl` instead.
3. Run `yinz plugins list --running --json`. Find the plugin by ID and
   check that `state` is `running`. If it failed, inspect `latest_error`.

For an optional runtime check before launch, add `--handshake` to step 1.
**This runs code** and requires a runner that supports `describe`.
Skip it for Rust SDK plugins without workers, including the clock.

### Name a plugin and start it automatically

Add a name under `plugins` in `config.kdl`, replacing the path with your
manifest's location. Include `load_plugins` to start the plugin in the
background in new sessions.

```kdl
plugins {
    review-panel location="file:/absolute/path/to/panel/plugin.kdl"
}
load_plugins {
    "review-panel"
}
```

`load_plugins` adds to the defaults. Setting `clear-defaults=true` replaces
them and can remove palette pages and agent services. Add `shared true`
inside an alias to share one instance across clients using the same settings.

### Install from Git

Use `repo` in place of `location`. Set `entrypoint` to the manifest path
relative to the repository root. Substitute your repository and branch.

```kdl
plugins {
    review-panel repo="https://github.com/example/review-panel.git" branch="main" entrypoint="plugin.kdl"
}
```

Remote plugins install on first use or with `yinz plugins install review-panel`.

- `yinz plugins status review-panel` shows the selected commit.
- `yinz plugins update review-panel` updates a tracked branch. Tags and
  commits stay pinned.
- `yinz plugins reload review-panel` makes a running instance use the update.

For a local checkout, set `repo` to its path and omit `branch`, `tag`
and `commit`. Yinz loads the checkout directly.
See [Git plugin selection](../GIT_PLUGINS.md).

## Manage running plugins

Use `yinz plugins list --running --json` to find instance IDs. Replace
`plugin_10` below with yours.

| Command | Purpose |
| --- | --- |
| `yinz plugins log plugin_10` | Read runtime status and logs. |
| `yinz plugins reload plugin_10` | Reread the source while keeping the ID, settings and placement. |
| `yinz plugins stop plugin_10` | Stop all client copies and remove their registrations. |
| `yinz plugins keys` | See which keys the configuration or a plugin bound for the last active client. |
| `yinz plugins list` | Find registered builtins and managed manifests. |
| `yinz plugins dir` | Locate plugin files. |
| `yinz plugins check strider` | Check a builtin's registration and pane declaration offline. |

Use `yinz pipe` to send data to a plugin, even if it needs to start first.
For a reply, find a [registered command](../PLUGINS.md#named-commands)
in the running list and call it with `yinz plugins call NAME PAYLOAD`.
After a timeout, check whether it took effect before repeating the call.

## Build a plugin and share data across sessions

Plugins can subscribe to changes, add shortcuts and palette commands,
launch terminals or agents and add web sections. Use workers or deferred
operations to keep a plugin responsive during slow tasks.

Local sessions using the same data directory share `plugin-data.db`, a
SQLite database. Plugins can define private or shared records and watch
query results across sessions. Several changes can arrive as one update.

Use `yinz data catalog` to discover schemas, `fetch` and `count` for queries
and `apply` for atomic batches. When replacing a record, pass the revision
you read as `expect_rev`. A conflict rolls back the batch. Use the dedicated
[project and agent commands](agents.md) for records they manage.

| Goal | Guide |
| --- | --- |
| Run a complete example | [Rust clock](../PLUGINS.md#rust-clock) and [sample tools](../../example-plugins/rust-plugin-examples/) |
| Implement a plugin and test it in memory | [Rust SDK](../PLUGIN_SDK.md) |
| Write a runner in another language | [Runner walkthrough](../PLUGIN_RUNNERS.md#runner-walkthrough) and [v1 protocol](../PLUGIN_PROTOCOL.md) |
| Test in a session | [Plugin testing](../PLUGIN_TESTING.md) |
| Read offline | `yinz plugins docs` lists bundled guides. Try `yinz plugins docs sdk`. |
