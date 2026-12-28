# Agent colors

Yinz maps Claude Code and Codex colors to your terminal theme by default.
Set `agent_theme_mapping "off"` in `config.kdl` to see the original colors.
Use `"semantic"` to restore mapping. Captures and terminal cells keep their
original styles either way.

## When colors change

Yinz reads the agent's palette on the execution host once per launch. The
agent can start while this runs. Early output repaints when the palette
arrives. Yinz theme changes and previews apply immediately. Restart the agent
to pick up a change to its own theme. Scrollback keeps each run's palette.

A managed launch identifies agent output from the start. For an agent you
start directly in a shell, Yinz detects the foreground process without
hooks. Output before detection and shell text while the job is suspended
retain their colors. Redirected output, inaccessible process settings and
unsupported filesystems or namespaces can prevent detection.

If mapping fails, the agent keeps running with its own colors. Check the
launch log for missing settings, partial coverage and collisions. For SSH
panes, use matching Yinz versions on both hosts.

## Matching

Yinz matches exact foreground, background and underline colors. A specific
foreground/background pair takes precedence over single colors. Identical
colors can represent different things. For example, numbers and types in
Claude's light code palette can both use the accent. Unmatched colors and
attributes such as bold, italic and reverse are preserved.

| Role | Destination |
| --- | --- |
| Text and background | Terminal theme, falling back to unselected text |
| Muted and subtle | 65% and 40% foreground over background |
| Accent | `text_unselected.emphasis_1` |
| Success and error | `exit_code_success.base` and `exit_code_error.base` |
| Warning | `exit_code_error.emphasis_0` |
| Selection | `text_selected.base` and `text_selected.background` |
| Diff backgrounds | 18% success or error, 10% dimmed, 30% for words |

## Supported descriptors

Yinz identifies the product from `--version` and uses the same descriptor
across releases. A provider update can change colors without changing its
configuration format. The following versions are the reference palettes.

- [Claude Code 2.1.296](../yinz-process/src/agent_theme/claude.rs) covers
  six presets, custom theme inheritance and overrides, automatic light/dark
  palettes and the built-in code and diff renderer. Yinz skips settings it
  cannot resolve safely, including some managed and repository-local policies.
- [Codex 0.162.1](../yinz-process/src/agent_theme/codex.rs) uses `config/read`,
  trusted project settings, profile and command-line overrides, model themes
  and custom `.tmTheme` scopes. Derived colors need both foreground and
  background [terminal replies](TERMINAL_COLORS.md). Yinz retains the first
  samples through previews. Automatic syntax selection and animations can
  keep the provider's colors.

## Descriptor provenance and maintenance

Claude's `palettes-v2` data comes from the Linux 2.1.296 binary
(SHA-256 `24972e3bc859fab2b46ed4c1e51f7d6130f06d3bd550811a114640de3370d0de`),
including the code renderer in `chunk-48q0pbgp.js`. Codex follows
[the 0.162.1 TUI](https://github.com/openai/codex/tree/rust-v0.162.1/codex-rs/tui)
and its pinned syntect and two-face versions. When a loader or palette
changes, update the [descriptors](../yinz-process/src/agent_theme/descriptors/),
verified version and resolver, render and launch fixtures together.
