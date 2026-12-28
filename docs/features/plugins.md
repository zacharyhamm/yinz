# Plugins, hooks and shared data

[All features](README.md) · [Configuration](configuration.md) · [Automation](automation.md)

## Explore the builtins

Inside Yinz, run `yinz plugin --floating -- yinz:strider` to browse files.
Use **Plugins…** to manage instances and **Load plugin…** to open an alias,
URL or file with custom settings.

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

Use `yinz:` for a builtin directly. An alias adds settings. For example,
`duplicate-agent` and `fork-agent` both use `yinz:new-agent`. See the
[default aliases and startup services](../../yinz-config/assets/config/default.kdl).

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

Press `Alt+e` and select a Markdown file. It opens in `glow`. Other files
still use your editor. Yinz splits the command on whitespace and appends
the path unless you include `{}`. For spaces in arguments or custom search
roots, see `openers_json` and `listing_json` in the default configuration.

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

Each session hook calls one plugin. To get a notification when an agent
needs an answer, run this inside Yinz.

```sh
yinz action set-hook agent_waiting agent-policy
```

Omit `agent-policy` to unbind the hook. Use `--write` to keep the change
across configuration writes and restarts, or edit **Configuration → Hooks**.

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

To let a coding agent report activity to Yinz, install its
[provider hooks](agents.md#set-up-activity-reports).

## Load an external plugin

**Review the code, runner and build command first.** They run as the
server user. Declared permissions govern only calls into Yinz and are
granted without prompting.

For a v1 executable at `panel/panel` that supports `render`, save
`panel/plugin.kdl` alongside it.

```kdl
runner "exec"
command "./panel"
pane
permissions "ReadApplicationState"
```

Omit `pane` for a headless plugin. To share an interpreter, use a
[configured runner](../PLUGIN_RUNNERS.md#configured-runner-example).

### Check and launch the plugin

From the directory containing `panel/` inside Yinz, run the static
[manifest check](../PLUGINS.md#check-a-manifest) and launch the pane.

```sh
yinz plugins check ./panel/plugin.kdl --json
yinz plugin --floating -- "file:$PWD/panel/plugin.kdl"
yinz plugins list --running --json
```

Look for `state` set to `running` or inspect `latest_error`. To start
hidden, use `yinz plugins start ./panel/plugin.kdl` in place of `yinz plugin`.

### Name a plugin and start it automatically

Name the manifest in `config.kdl`. Include `load_plugins` for background
startup in new sessions.

```kdl
plugins {
    review-panel location="file:/absolute/path/to/panel/plugin.kdl"
}
load_plugins {
    "review-panel"
}
```

`load_plugins` [adds to the defaults](../PLUGINS.md#apply-background-configuration).
Inside the alias, set `shared true` for one instance across clients with
matching settings.

### Install from Git

[Git aliases](../GIT_PLUGINS.md) use `repo` and a repository-relative
`entrypoint` ending in `plugin.kdl`. Remote plugins install on first use.

## Manage running plugins

Use the ID from `yinz plugins list --running --json`, for example
`yinz plugins log plugin_10`. The [lifecycle guide](../PLUGINS.md#manage-a-plugin)
covers start, reload, stop and [key bindings](../PLUGINS.md#show-what-a-key-does).
Use `yinz pipe` to send data or `yinz plugins call NAME PAYLOAD` to get
a reply from a [registered command](../PLUGINS.md#named-commands).

## Build a plugin and share data across sessions

For a first plugin, follow the [standalone Rust example](../PLUGIN_SDK.md#start-outside-the-workspace)
or [runner walkthrough](../PLUGIN_RUNNERS.md#runner-walkthrough).
The [bundled guides](../PLUGINS.md#read-offline) work without a checkout.
With `jq` installed, read the Rust chapter offline.

```sh
yinz plugins docs sdk | jq -r .content
```

Local sessions using one data directory share `plugin-data.db`. Plugins
can define private or shared records and [watch queries](../PLUGIN_PROTOCOL.md#data-watch-delivery)
across sessions. Several changes can arrive as one update.

Use `yinz data catalog` for schemas, `fetch` and `count` for queries, and
`apply` for atomic batches. Pass the revision you read as `expect_rev` on
replacement. Conflicts roll back the batch. For examples, run
`yinz skills show yinz-plugin-data`. Use [project and agent commands](agents.md)
for records they manage.
