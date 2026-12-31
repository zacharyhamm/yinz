# Themes

Select a theme with `theme "gruvbox-light"` in `config.kdl` or preview it
in **Change theme**. See [example.kdl](example.kdl) for RGB and hex examples
and the [bundled themes](../../yinz-config/assets/themes) for complete palettes.

The optional `terminal` block sets foreground, background and all 16 ANSI
colors of terminal and plugin panes. Specify each once as `"#RGB"`,
`"#RRGGBB"` or three integers from 0 to 255. Indexed colors are invalid here.
The block leaves cursor colors, indices 16–255 and application truecolor alone.

Without that block, panes render with each viewer's host colors. Applications
querying colors receive the [session baseline](../../docs/TERMINAL_COLORS.md).
See [agent colors](../../docs/agent-theme-mapping.md) for Claude and Codex.
