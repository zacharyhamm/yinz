# Terminal colors in shared panes

Programs in a pane share one set of color and appearance answers, even
when viewers use different host terminals. To match the reported and
displayed colors, choose a session theme with a `terminal` block.

For a light fallback, put `explicit_theme_hue "light"` in the session
configuration or run this command inside the session. Add `--write` to
persist the change.

```sh
yinz action reconfigure --kdl 'explicit_theme_hue "light"'
```

## How Yinz chooses colors

The session starts with its creator's configuration and command-line
options. File reloads replace the session theme. Session-wide reconfiguration
and saved changes update it. An attaching client's options, private plugin
edits, theme previews and host color reports cannot change the answers.

- With both `theme_dark` and `theme_light`, the mode comes from the last
  manual selection (`SetDarkTheme`, `SetLightTheme`, `ToggleTheme`), then
  `explicit_theme_hue`, then dark. Changing the explicit hue clears the
  manual selection.
- With a single `theme`, Yinz uses `explicit_theme_hue` or infers the
  mode from the terminal background, falling back to the theme background.
- Without a `terminal` block, applications get xterm ANSI 0–15 and
  `#e5e5e5` on `#000000` in dark mode or `#000000` on `#ffffff` in light
  mode. The default theme counts as dark. Registers 16–255 always use
  xterm's color cube and grayscale ramp.

With a terminal block, terminal and plugin panes, captures and web renders
use the session palette. Plugin output that names no color gets the theme's
foreground and background, and ANSI 0–15 get the theme's colors. A pane moved
in from another session takes the receiving session's theme. A theme preview
temporarily changes rendering. Without a block, each viewer's host defaults can
differ from the reported xterm colors.

Frames, bars and plugin panes can still respond to host appearance changes. With
`theme_dark` and `theme_light`, plugin panes use the terminal block of the theme
that the frames and bars show, while terminal panes keep the session mode.
Plugins receive `HostTerminalThemeChanged`.

## Application queries

The pane answers OSC 10 (foreground), OSC 11 (background) and OSC 4
(palette register) locally. An earlier application override wins,
followed by `yinz action set-pane-color` for foreground and background,
then the session defaults. OSC 110, 111 and 104 clear their corresponding
overrides. RIS clears them all.

`CSI ? 996 n` reports the session mode. Subscribers (`CSI ? 2031 h`)
receive one `CSI ? 997 ; 1 n` for dark or `CSI ? 997 ; 2 n` for light
when that mode changes.

See [color resolution](../yinz-screen/src/screen/application_baseline.rs)
and [broken theme files](native-terminal.md#broken-theme-and-layout-files).
