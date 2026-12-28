# Configuration assets

See [theme examples](../../example/themes/README.md) for terminal palettes.

## Pane surround color

`pane_surround` colors the margins created by `max_agent_width`, including agent plugin views.
Set one color inside a theme, with either modern style blocks or legacy palette entries:

```kdl
themes {
    custom {
        pane_surround "#1c1e2a"
    }
}
```

The value accepts a hex RGB color, three RGB channels, or a color index from 0 to 255.
Application background changes do not change these margins.

If omitted, the color comes from `terminal.background`, or `text_unselected.background` when no terminal palette is defined.
Each RGB channel is reduced by 12, with a minimum of zero.
Fixed color indices 16–255 are converted to RGB before this subtraction.
Host-defined ANSI indices 0–15 stay unchanged because their RGB values are unknown.
An explicit `pane_surround` value overrides this fallback without subtraction.

All bundled themes store explicit colors using this rule.
The `ansi` theme uses `pane_surround 0`, the host's ANSI black slot.
Black stays black, and very dark themes can have little or no visible separation.

## Ghostty theme ports

691 builtin themes are ported from [iTerm2 Color Schemes](https://github.com/mbadolato/iTerm2-Color-Schemes/tree/31756e77934045c66b28f59463ddb2870606d7ca/ghostty),
commit `31756e77934045c66b28f59463ddb2870606d7ca`, the 725-theme revision pinned by
Ghostty's `ghostty-themes-release-20261005-151109-31756e7.tgz` dependency.
The upstream collection's [license notice](licenses/ghostty-themes-MIT.txt) applies;
individual themes retain their authors' copyrights and licenses.

Use the lowercase hyphenated Yinz name, for example `theme "adventure-time"`.
Camel case is split, punctuation becomes a hyphen, and `+` becomes `plus`.
The [complete inventory](../src/unit/fixtures/ghostty-themes.tsv) maps every original
name to its Yinz name and records whether it was imported or already present. Its
last column preserves source foreground, background, and ANSI colors 0–15 for tests.

The import preserves terminal colors. UI colors use the source selection
and ANSI accents, with foregrounds adjusted for 4.5:1 contrast. Yinz keeps
its existing themes where the inventory lists an equivalent. There is no
runtime importer or automatic sync.
