# Plugins from Git repositories

See [manifest registration](PLUGIN_RUNNERS.md#runner-walkthrough) in
`yinz plugins docs runners` and the [Rust clock](PLUGINS.md#rust-clock)
in `yinz plugins docs guide`. For session-free tests use the [Rust SDK
Harness](PLUGIN_SDK.md#rust-sdk) in `yinz plugins docs sdk`. Run [manifest integration tests](PLUGIN_TESTING.md#testing-non-steel-plugins)
with a local fixture as described in `yinz plugins docs testing`.

Declare repository plugins in the `plugins` block of your configuration:

```kdl
plugins {
    my-panel repo="https://github.com/example/yinz-panel.git" branch="main"
    panel repo="/home/alex/src/yinz-panel" entrypoint="tools/plugin.kdl"
    local-tools repo="~/src/yinz-tools" entrypoint="src/main.scm" {
        greeting "Hello"
    }
}
```

Omitting `entrypoint` always selects `main.scm`, even when `plugin.kdl` is present.
If only the manifest exists, Yinz reports the missing `main.scm`. Choose a relative
Scheme file (`.scm`, `.ss`, or `.sld`) or explicitly name `plugin.kdl` at the root
or in a subdirectory. The `panel` alias above selects the same manifest as
`git://plugin?repo=%2Fhome%2Falex%2Fsrc%2Fyinz-panel&entrypoint=tools%2Fplugin.kdl`. The manifest's own
`entrypoint` names the launch file relative to its directory. Both must stay
inside the selected repository. The final manifest file cannot be a symlink.

Use one revision property: `branch`, `tag`, or `commit`. Without a revision property, the plugin follows the remote default branch.
Tags and commits stay pinned. Repository properties are separate from the configuration sent to the plugin.
Use either `repo` or `location` for each alias.

Remote repositories support HTTPS, SSH URLs, SSH paths such as `git@github.com:owner/repo.git`, and the Git protocol.
Yinz uses native Git and your existing authentication. Git runs without interactive prompts or checkout hooks.
Installations and lock waits have a 120-second limit per operation. Ctrl-C cancels CLI installations and updates.

Local paths and `file:` URLs load directly. Relative paths in aliases use the active configuration directory, including declarations from `config.d`.
Use an absolute path in a literal Git descriptor to select the same checkout from any working directory.
Local repositories remain under your control. Yinz does not fetch, checkout, reset, or write them.
Revision properties are invalid for local repositories.

## Install, update, and reload

```sh
yinz plugins install my-panel
yinz plugins status my-panel
yinz plugins update my-panel
yinz plugins start my-panel
yinz plugins reload my-panel
```

Omit aliases from `install`, `update`, or `status` to select all configured repository plugins.
Remote plugins also install on first use. Installed plugins load without network access.
`status` shows the source, selector, entrypoint, and selected commit without fetching.
Explicit `status` operands can mix repository aliases with builtin targets and
session instance IDs. A configured repository alias takes precedence when its
name also spells a builtin tag or an instance ID. Use `plugins log plugin_N` with
the same session selection to inspect an instance whose ID shares a repository
alias. Keep any `--session NAME` before `plugins`.
`yinz plugins check my-panel` checks installed Scheme source with the repository import boundary.
For an explicit `plugin.kdl` entrypoint, `yinz plugins check panel` validates the
local or installed pinned selection without fetching. The manifest directory is
the launch directory and the repository bounds declared files. Use `--handshake`
to execute the selected runner through `Describe` after building any missing output.
Install and load validate all configured entrypoints
sharing the repository and revision, including on local and offline reuse.
Status validates the requested entrypoint without changing the selection.

Updates select a detached commit under `<data-dir>/plugin-repositories`. Aliases with the same repository and selector share an installation.
Yinz validates their configured entrypoints before selecting the new commit. A failed installation or update preserves the previous selection.
Previous revisions remain on disk.

For Scheme, the host reads the pane declaration once the repository resolves. A declared plugin's
pane or layout animation appears then, and an undeclared plugin starts headless.
A launch does not wait for the clone: it succeeds with the plugin's ID at once. Until the
repository resolves the plugin has no pane, `LaunchOrFocusPlugin` finds it rather than
starting a second clone, and closing it by ID unloads it and cancels the clone.

Running plugins retain their loaded revision. This includes workers, delayed imports, and instances for newly attached clients.
Reload the plugin explicitly to use the selected update. Configuration reload refreshes alias declarations for future launches.
`plugins reload` resolves configured aliases first, then falls back to files in the authored plugin directory.
Reload requires an existing identity. Use `plugins start` for an initial background launch.
See [plugin lifecycle and permissions](PLUGINS.md) for identity selection, runtime status, and permission modals.

## Imports and identity

Use `require` with explicit relative Scheme imports inside the canonical repository root. A nested entrypoint can import `../shared.scm` within that root.
Imports and entrypoints cannot escape the root through symlinks.
The existing source, module graph, and runtime resource limits apply.
The SDK is available without an import. Network imports and external packages are not available.

The declared source identifies permissions and private data. Selecting another installed commit does not change that identity.
Saved layouts preserve repository declarations with an encoded `git://plugin?repo=…&entrypoint=…` descriptor.

Yinz keeps the selected revision pinned. Edit a local repository to develop a plugin, or use the existing commands for authored plugin files.
Yinz reads explicitly selected manifests and validates their declarations on Linux and macOS.
The host checks runner names against the session configuration and launches
the selected [runner](PLUGIN_RUNNERS.md#runners) in the
manifest directory. Relative launch paths may reach siblings inside the pinned
repository. Trusted build commands run in the selected manifest directory
inside the installed revision, including a nested plugin directory. They
can write artifacts there. Building does not update the selected commit or
repoint `current`.
There is no automatic reload, revision cleanup, or rollback command.
Builtin Scheme sources must be installed in `<data-dir>/plugins/builtins/` with `cargo x install`.
