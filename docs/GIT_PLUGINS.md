# Plugins from Git repositories

Declare each repository alias under `plugins` in `config.kdl`. Review
the source, executable and any build command before loading it. External
programs run with the server user's access.

```kdl
plugins {
    my-panel repo="https://github.com/example/yinz-panel.git" branch="main" entrypoint="plugin.kdl"
    panel repo="/home/alex/src/yinz-panel" entrypoint="tools/plugin.kdl"
    local-tools repo="~/src/yinz-tools" entrypoint="src/plugin.kdl" {
        greeting "Hello"
    }
}
```

Choose `repo` or `location` for each alias. A repository's `entrypoint`
must name a relative path ending in `plugin.kdl`. The `panel` alias above
selects the same file as
`git://plugin?repo=%2Fhome%2Falex%2Fsrc%2Fyinz-panel&entrypoint=tools%2Fplugin.kdl`.
The [manifest's own entrypoint](PLUGIN_RUNNERS.md#manifest) selects the
launch file. Both paths must stay inside the repository. The final
manifest cannot be a symlink.

- **Remote** repositories accept HTTPS, SSH URLs, SSH paths such as
  `git@github.com:owner/repo.git` and the Git protocol. Set at most one
  of `branch`, `tag` or `commit`. The default follows the remote default
  branch. Tags and commits stay pinned. Yinz uses native Git and existing
  credentials with prompts and checkout hooks disabled. Operations and
  lock waits have a 120-second limit. Ctrl+C cancels installs and updates.
- **Local** paths and `file:` URLs use the checkout directly. Omit revision
  properties. Relative paths start in the active configuration directory,
  including aliases in `config.d`. Use an absolute path in literal Git
  descriptors. Yinz never fetches or resets a local checkout.

## Install, update, and reload

```sh
yinz plugins install my-panel
yinz plugins status my-panel
yinz plugins update my-panel
yinz plugins start my-panel
yinz plugins reload my-panel
```

Omit names from `install`, `update` or `status` for all repository aliases.
Remote plugins also install on first use. Installed revisions work offline.

- `status` reports the selector, commit and entrypoint without fetching.
  A repository alias takes precedence over a builtin or instance ID with
  the same spelling. Use `plugins log plugin_N` to inspect that instance.
- `yinz plugins check panel` checks the local checkout. For remote aliases it
  checks the installed pinned selection offline.
  [Handshake checks](PLUGINS.md#check-a-manifest) execute the runner.
- Aliases sharing a repository and selector share a detached checkout under
  `<data-dir>/plugin-repositories`. Install, update and load validate all
  their entrypoints. A failed update preserves the previous selection.
- Launch returns an ID before cloning finishes. `LaunchOrFocusPlugin`
  reuses the pending instance. Closing it by ID cancels the clone.
- Existing plugins, workers and later client attachments keep the loaded
  revision. Use `plugins reload` to adopt an update or `plugins start` for
  an initial background launch. Put `--session NAME` before `plugins`.

## Identity

The declared source identifies private data across revision changes.
Saved layouts retain the Git descriptor. A build can write artifacts in
the selected revision without changing the selected commit. Old revisions
remain on disk. Yinz has no automatic cleanup or rollback command.
