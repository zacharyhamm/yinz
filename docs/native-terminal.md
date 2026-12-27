# Native terminal windows

`yinz terminal` opens a GPU-rendered window on Linux or macOS.
When several sessions are running, choose one in the window. Type to filter,
use Tab to complete a name or the arrow keys to move, and press Enter to attach.
Esc closes the window. No controlling terminal is required.

With no remembered SSH hosts, `yinz terminal` attaches to the only running local
session or creates one if none are running. With remembered hosts, the picker
shows local sessions immediately and adds remote results as they arrive. If no
local session is running, choose **Local / Start a new session** to create one.
Browsing remembered hosts never creates a remote session.

`yinz terminal --remote HOST` adds HOST to the remembered hosts once its window shows the
session. From then on, bare `yinz terminal` opens the picker instead of attaching directly to
the only local session, and so does bare `yinz attach` on a terminal. See
[Remote sessions](REMOTE_SESSIONS.md#native-window), also for how to forget a host.

Use `yinz terminal --remote HOST` to limit selection to one host. It creates a
session there if the host reports no sessions. A name or local index bypasses
the picker. Local session overrides keep selection local. Headless and
duration-limited runs report ambiguous choices instead of waiting for input.

```sh
yinz terminal my-session
yinz terminal my-session --create
yinz terminal --index 0
yinz terminal --working-directory ~/project --startup-mode maximized
```

For a fresh local session, put root flags such as `--layout` before `terminal`.
Put native flags such as `--create` before the `options` child command. Explicit
options override layout settings, and layout settings override the configuration
file. For example, this opens a session with pane frames disabled even if the
layout enables them.

```sh
yinz --layout compact terminal --create demo options --pane-frames false
yinz terminal demo options --help
```

The positional name (`demo` above) selects the destination. With no positional
name, you can select one with the root `--session` flag before `terminal`.
The child flags `--session-name` and `--attach-to-session` only set session
configuration values.

A lone `options` still names a session. Both of the first two commands below
create or attach to that literal name. The third uses the root session selector
so it can also pass overrides. With `--remote`, configure session options on
the remote host.

```sh
yinz terminal --create options
yinz terminal --create -- options
yinz --session=options terminal --create options --pane-frames false
```

`yinz terminal --index N` and `yinz attach --index N` count responding local
sessions from zero. The default `yinz list-sessions` shows those sessions first
in index order. It sorts by the socket's full-precision modification time,
oldest first, and breaks ties by session name. Sockets without a modification
timestamp follow those with one. The displayed age comes from the socket's
creation time where available. Unresponsive and unreachable sessions appear
after the responding sessions, along with exited sessions if you pass
`--exited`. These entries have no index. `--reverse` reverses
the display without changing which session an index selects.

Indices count sessions. Both the ordinary listing and `--short` print literal
names, which can contain newlines or surrounding whitespace. To see one
unambiguous name per numbered entry, run `yinz attach --index N` with an
out-of-range index and without a creation flag. The order can change between
invocations as sessions change.

The native flag works in graphical windows and with `--headless`. Use it
without a positional session name, `--session`, `--create` or `--remote`.
Indexed startup attaches to an existing session and ignores `--working-directory`.
An invalid index reports how many sessions responded. If an attachment fails
after selection, the error names the chosen session and suggests refreshing
`yinz list-sessions`. The attempt ends without creating or resurrecting a
session. If another server takes the selected name between discovery and
connection, the attachment can reach that server.

Bare `yinz` continues to run inside the current terminal. Native and terminal
clients can attach to the same session. A native window needs a server that advertises native render negotiation on
its attachment. Update and restart an older server or use an ANSI attachment.
Closing a window detaches its client and leaves the session running.

Native support is enabled by the default `native-terminal` Cargo feature.
For a build without graphical dependencies, use `--no-default-features` (and
`--features vendored_curl` if the installation needs bundled curl).
The native command reports that support is disabled in such a build.

Linux needs an X11 or Wayland desktop, libxkbcommon, and an EGL driver supporting
OpenGL ES 3. macOS uses an OpenGL core context. Fonts and their licenses are
embedded in the binary; fontconfig on Linux and system font discovery on macOS
provide additional fallback fonts when available.

## Startup errors

`yinz terminal` needs no controlling terminal. A desktop launcher, a dock, or a
shell with stdin closed and output redirected can create and attach sessions.
Creating a session from a shell leaves that shell's terminal settings as they
were.

If the CLI rejects an argument, such as `--pane-frames flase`, it exits with
status 2 and prints the correction to stderr before native startup or logging.
Run the launcher command in a terminal to read the diagnostic.

After argument parsing, a native startup failure exits with status 1 and writes
the error to the client log (`$TMPDIR/yinz-<UID>/yinz-log/yinz.log`) and to
stderr. When stderr is redirected, as from a desktop launcher, a graphical
launch also shows the error in a small window titled "Yinz: startup failed".
Press Esc or close the window to exit. Headless runs (`--headless`) and bounded captures
(`--duration-secs`) report the error without opening this window. Scripts
that start a graphical client unattended should use one of them.

The window covers local session overrides accepted by the CLI that fail native
validation, such as `--scroll-buffer-size 4294967296` on a 64-bit system. It
also covers configuration and recording-destination errors, session preparation
and connection, handshake timeouts, and a session that exits or reports an
error before its first repaint. After the first repaint, an unbounded
`yinz terminal --remote` window that loses its SSH connection switches to a
[live bookmark](#session-bookmarks-and-switching) if one remains. Otherwise it
shows a reconnecting overlay, marks the retained screen stale, and retries the same session. With
[`remote_transport "quic"`](#remote-transport), the window stays attached through
[an outage of up to 10 minutes](REMOTE_SESSIONS.md#when-the-tunnel-goes-silent), with the notice
"No contact with HOST for N s", and through
[a short sleep](REMOTE_SESSIONS.md#when-the-machine-sleeps). After the reconnecting
overlay has been visible for a second, Ctrl+Shift+R skips a pending retry delay
and Ctrl+Shift+Q cancels recovery. Closing the window cancels immediately when
the event is handled. Staged IPC writes can delay control handling until their
write timeout. Pane input during recovery is discarded until the window displays
a complete repaint from the replacement. If recovery discarded input from a held
key, release it and press it again after the repaint. Permanent SSH failures,
server-reported attachment errors and definitive native protocol errors go to the
client log and stderr. An unbounded desktop launch keeps the diagnostic and reattach command
on screen until Esc or close. Captures with `--headless` or `--duration-secs` end
on a lost connection.
See [Remote sessions](REMOTE_SESSIONS.md#native-window).

If no display, GPU driver, or font is available, the window cannot open. The
original startup error then goes to the client log and stderr. Without a display, that
message names `DISPLAY`/`WAYLAND_DISPLAY` and suggests `--headless`.

Each cause has its own message and suggested action:

| Cause | Message and action |
|---|---|
| Several sessions in a headless or duration-limited run | Choose a listed name. If you supplied session options, add `--session=NAME` before `terminal` in your original command. Otherwise, run `yinz terminal <session>`. |
| Named session missing | To create it with your session options, add `--create` immediately after `terminal` in your original command. Otherwise, run `yinz terminal --create <session>`. |
| Named session starting or unresponsive | The server can accept connections while it initializes. Retry `yinz terminal -- NAME` in the same socket directory. |
| Connection refused | Check the original socket path and retry the same name. On macOS a full listener can refuse connections. Yinz leaves it in place. On Linux the server can reclaim a stale socket under its ownership lock when restoring or explicitly creating that session. |
| Checkpoint or selected config changed, unreadable or invalid | Check the path and cause in the diagnostic, correct the file or wait for the checkpoint writer, then retry. Use a UTF-8 cache path for a named checkpoint. |
| Named session not reachable | The socket is denied, for example by a sandbox, with the remedy |
| Invalid configuration or layout | The file, line and setting, or the layout's room hint (`--rows`/`--cols`) |
| Incompatible server | It did not advertise native negotiation; update the server or use `yinz attach -- <session>` |
| Session discovery failed | The socket directory and reason; set a usable `YINZ_SOCKET_DIR` |
| Server could not start | The reason, with socket-directory guidance |
| New session's server never accepts connections | Names the session, the socket and how long the client waited; check the client log, then retry |
| Connection or handshake timeout with a running session | Names the session; its server may be busy or wedged; retry, check `yinz list-sessions`, or use `yinz attach -- <session>` |

### Restoring an exited session

`yinz terminal NAME` restores a saved checkpoint with its command holds.
Press Enter in a held pane to start its command. To run the initial panes
immediately, use either name form.

```sh
yinz terminal NAME --force-run-commands
yinz --session NAME terminal --force-run-commands
```

Place `--force-run-commands` before `options` when supplying session overrides.
Force applies only to this local restoration. Later tabs and window switches
use their normal startup behavior. If the name is live or another window is
starting it, attach with `yinz terminal -- NAME` in the same socket directory.
Keep any original `--config` and `--config-dir` options before `terminal` when retrying.
If there is no checkpoint and you want a fresh session, use
`yinz terminal --create -- NAME`. After correcting a checkpoint or its config,
include force again only if you want its saved commands to run immediately.

## Configuration and input

Change these settings with **Configuration…** in the command palette, under **Window text**,
**Window look** and **Window behavior**, or add them to `config.kdl`. The palette saves them on the
machine that runs the session. Omitted settings retain their defaults;
configuration drop-ins override individual fields. The session's theme may supply
terminal foreground, background, and ANSI colors through its existing terminal
palette. Configuration reloads also reload native settings.

```kdl
terminal {
    font "Iosevka Term"
    font_bold "Iosevka Term"
    font_italic "Iosevka Term"
    font_bold_italic "Iosevka Term"
    font_size 12.0
    font_weight 400
    ligatures true
    system_fonts true
    line_height 1.0
    cell_width 1.0
    baseline_offset 2
    underline_offset -2
    underline_thickness 1
    padding 4.0
    padding_top 2.0
    padding_left 6.0
    padding_balance false
    padding_color "background"
    notch_mode false
    tall_tabs false
    minimum_contrast 1.0
    opacity 1.0
    opacity_mode "background"
    blur false
    cursor_style "block"
    cursor_blink true
    cursor_trail true
    cursor_unfocused_hollow true
    smooth_scrolling true
    button_depth true
    button_pressed_depth true
    button_edge "solid"
    button_font "Inter"
    button_font_weight 600
    button_font_italic false
    button_font_size 11.0
    title_font "Inter"
    title_font_weight 400
    title_font_italic true
    title_font_size 11.0
    scroll_animation_duration 100
    bookmark_swipe true
    bookmark_swipe_duration 200
    startup_mode "remember"
    macos_option_as_alt "none"
    open_links true
    middle_click_paste true
    clipboard_publisher false
    remote_transport "ssh"
    quic_keep_alive_ms 5000
    predictive_echo false
}
```

`font` selects the regular family. `font_bold`, `font_italic` and
`font_bold_italic` optionally select separate families for those styles; otherwise
they use the corresponding face of the regular family. `font_family` remains an
input alias for `font`. Serialization writes `font`. A single `terminal` block
must use only one regular-family spelling, even when both values agree; duplicate
settings are errors.

Drop-ins in `config.d/*.kdl` load in filename order after the main configuration.
Later fields override earlier fields, in either alias spelling. A changed regular
family logs the previous and winning requests and later-layer precedence. Invalid
drop-ins are logged with their paths and skipped as a whole. Invalid main
configuration prevents startup. Omission inherits the earlier
request; an empty or whitespace-only string explicitly clears it. [Broken theme
and layout files](#broken-theme-and-layout-files) do not make a configuration
invalid. A blank `font`
uses embedded defaults; a blank style family resumes regular-family selection.
Managed configuration writes replace either regular-family spelling as one setting.

`ligatures` enables programming ligatures by default. `font_ligatures` is a
compatibility input alias; serialization writes only `ligatures`. Both spellings
require one plain boolean (`true` or `false`). A block must contain only one
ligature setting: repeated or mixed spellings are rejected, even when values
agree. Across layers either spelling overrides the earlier value, including
explicit `false`; omission inherits. Managed writes replace either spelling as
one logical setting and preserve sibling settings. Invalid managed writes leave
the file unchanged.

`padding` sets the logical padding on all four sides (default 0).
`padding_top`, `padding_right`, `padding_bottom` and `padding_left` override
single sides. Each side resolves as its own key, then `padding`, then 0. This
happens after drop-ins merge, field by field, so a side set in any layer beats a
shorthand from any layer. A later `padding` does not clear an earlier
`padding_left`; set the side again to change it. All five keys take one plain
number (integer or decimal) from 0 to 256 logical pixels. Upstream allows up to
1000; Yinz keeps its existing 256 limit for every padding key. Errors name the
setting and point at its node. Negative, non-finite, typed (`(px)4`), named or
string values are rejected, as are repeated keys and unknown spellings such as
`padding_x`. Serialization writes each set key separately.

`padding_balance true` centers the grid in the space that padding leaves. By
default (`false`) the grid starts at the top-left padding and every leftover
pixel goes to the right and bottom. With balancing, half of each axis's
leftover (rounded down) goes before the grid, and an odd pixel goes after it.
`padding_balance` takes one plain boolean.

`notch_mode true` lays a fullscreen window out around a laptop camera notch. It
applies only while the window is fullscreen and covers a whole panel with a known
notch. The top of the grid is then drawn vertically centred in a band as tall as
the notch (or one cell, if cells are taller), so it sits beside the notch rather
than under it. The band holds as many rows as fit in it without cutting
unaccented Latin letters, digits or the brackets around markers such as `[!]`: rows
there move closer together, giving up the space above and below those characters,
if that makes room for another one. Accents
on capitals reach into that space and can be cut, so a tab named "Übersicht" may
read "Ubersicht". With a 64-pixel notch, two rows fit up to a cell height of about
35 pixels, depending on the font. The rest of the grid starts below the band. The window
tells the session which columns of those rows the notch hides, and the builtin
tab bar grows to cover them all, whatever height its layout gives it.

The tabs have the same columns on each side of the notch however many there are, and
whichever is selected. Only the window's size and font, the host and session names,
and the configured keys for swap layouts decide those columns.

One tab fills the space left of the notch after the host and session names. A
window [over SSH](REMOTE_SESSIONS.md#the-ssh-mark) has the icon 🌐 after the host name.
With two or more tabs, the bar divides them in order between the two sides in
proportion to the space available. On equal sides, an odd extra tab goes on the
left. Buttons share each side evenly and shrink to 10 columns each, including
two columns of padding. On very narrow screens the bar can shorten a button
further to keep the active tab visible.

When the tabs no longer fit, arrows show how many are hidden at each end.
Click an arrow to select the nearest hidden tab. Selecting a hidden tab by
mouse or keyboard slides the visible range just far enough to show it.
Switching between visible tabs keeps the same buttons in place. Each client
has its own focus history. When groups are enabled, only tabs in the current
group count.

Each button takes all the rows available for tabs. Its title wraps within the
button, between words where possible, and is shortened if it still does not
fit. The window centres titles in both directions, placing a single line
between two rows when needed. The text beside the buttons moves along, and the
lines at each end are centred in the whole band, as described below. Tabs, groups
and the new-tab button have no arrows in the band. Their colours are the same as in
other tab bars, and [the edges of the buttons](#button-font-and-depth) separate them,
so with `button_depth false` only their titles do. The new-tab button and the
swap-layout, scroll and hint indicators stay at the right edge. The indicators
share a fixed number of columns, which stay empty when there is nothing to show:
enough for the swap layout's keys and a name of 10 columns, and at least 15. Longer
layout names are shortened, and long scroll positions leave out the word `SCROLL`. A
hint that is too wide gives way to a shorter version or the other indicators.
Clicks over the notch do nothing.

With several rows, the host name is centred above the session name, and the
swap layout's keys are centred above its name. The two lines stay together in the
middle of the band's height, however many rows it has, and the name's ribbon is only as
high as its line. A line
without a second one, such as a hint, the scroll position or a host name without
a session name, is centred in that height too. The session name is left out if
the left side is too narrow for it.

Each side keeps room for a tab and an overflow arrow, and the right side for the
new-tab button too. If the window is too narrow for that, the indicators on the right
shrink to 15 columns, which leaves out keys beside the swap layout's name, and then
give way. On the left the session name goes first. In a band of several rows, the SSH
mark takes its place if there is no room for the mark after the host name. A session name
of six columns or more is then shortened beside the mark, and a shorter one is left out.
Then the host name is shortened, and the mark goes last. The number of tabs, a hint or the
scroll position never changes any of
this: tabs that do not fit are behind the arrows. In a window too narrow even without
the names, the bar uses a layout for narrow screens, where the buttons depend
on the selected tab.

With several tab groups, the group row takes the band's first row. The tabs take
the others, so their titles wrap only if the band holds three rows or more. Groups
share each side evenly, as tabs do. The two lines at each end span both rows, so groups
and tabs start and end at the same columns. A single line, such as a hint, the scroll
position or a swap layout without keys, as in Locked mode, is in the group row if the
band holds two rows, and the tab row leaves its columns empty. With more rows it is centred
in the band's height. In
a band of one row the tab row is below it and is laid out as usual, with arrows.

Other content in the band's rows is simply hidden behind the notch, such as a
terminal pane that covers the tab bar or a layout without the builtin tab bar on
top. If the tab is centred vertically, only the rows that still overlap the notch
count towards the bar's height. Clients sharing the tab see the tallest bar any
of them needs.

The tab bar's [compact rows](#text-size-of-one-pane) are spaced and centred by
their own height. The window checks that both normal and compact letters fit
when deciding how many grid rows to place beside the notch. The band shows its
rows' colours whatever `padding_color` says. Vertical
`padding_balance` does not apply below the band, and `padding_top` gives way to
it. Leaving fullscreen restores the normal layout. On X11 the window takes its fullscreen state from
the window manager's `_NET_WM_STATE`, so the desktop's own fullscreen shortcut counts too.
`notch_mode` takes one plain boolean and defaults to `false`. Sessions from before
notch mode never receive the cutout; their tab bar draws under the notch. Those
from before several rows keep one row in the band.

On Asahi Linux, boot with `appledrm.show_notch=1` so the panel includes the notch
area. Without it the display stops below the notch, and notch mode does nothing
unless `notch_height` is set. The notch height comes from the display controller's device-tree node
(`apple,notch-height`). The width is not recorded there, so Yinz uses a measured
value for known models (currently the 13-inch MacBook Air M2).
`notch_width` and `notch_height` override either dimension in logical pixels
(plain numbers from 0 to 1024); on an unlisted model set `notch_width` for notch
mode to take effect.

`tall_tabs true` gives every fullscreen window the tab bar of notch mode. Where `notch_mode`
applies, nothing changes: the bar is laid out around the notch. In any other fullscreen window,
such as one on an external monitor, the same bar covers the whole width: the tabs share it evenly
between the names and the new-tab button. The SSH mark and the click on the host name work there
as they do beside a notch. Windows that are not fullscreen keep the normal bar.
`tall_tabs` takes one plain boolean and defaults to `false`.

The bar is as high as the notch: `notch_height`, or else the height in the device tree. On another
monitor the latter counts in the logical pixels of the built-in panel, which must be on for Yinz to
know its scale. On Wayland the compositor must also offer `xdg-output`, because `wl_output` rounds a
fractional scale up. Without a known height, or with `notch_height 0`, the bar has two rows of normal
height. As beside a notch, as many rows go in that height as fit. With a large font that can
be one.

While there are several tab groups, the bar is one cell higher and has a row more for them, so that
the tabs keep their rows. The panes below move down by that row. The window keeps the row while a
pane covers the bar and in a tab without a bar at the top, so that panes are not resized on the way
back. The row is left out if compact letters would be cut for it; the groups then take the first of
the bar's rows, as in notch mode.

Other content in the top rows is drawn there as in notch mode, with its rows closer together if
the bar's are. With `tall_tabs` alone on a panel with a notch, the middle of the bar is behind the
notch. Turn on `notch_mode` too to lay it out around the notch. Sessions from before tall tabs keep
the normal bar.

`padding_color` chooses what the padding shows. `"background"` (the default when
the key is omitted) leaves the padding as the window clear colour. `"extend"`
continues the background of the nearest edge cell outward: each row's first and
last cell colour the left and right strips, each column's first and last cell
colour the top and bottom strips, and the four corners use the corner cells. The
right and bottom strips include any partial-cell remainder and the balancing
offset, so every pixel outside the grid is covered. In an opaque window only
backgrounds that differ from the default background are painted. With `opacity`
below 1 in `opacity_mode "background"`, only cells with an explicit background or
reverse video are painted, and default-background edges stay see-through like the
grid. In `opacity_mode "everything"` the padding is painted as in an opaque window
and fades with the rest of the window. Selection, the cursor,
IME preedit and link hover do not extend into the padding; the switch notice
draws above it. Colours come from the session theme's effective palette and follow
configuration and theme reloads (native theme adaptation is a separate issue).
The padding is recomputed on every frame, so new content, scrolling, resizing,
scale or zoom changes and reloads show on the next frame. The value is one plain
string matched ASCII-case-insensitively, like the pinned source (`"Extend"` is
accepted); serialization always writes lowercase. Other strings such as
`"mirror"`, non-strings, type annotations, properties, children, extra arguments
and repeated keys are errors that name both valid values (or the duplicate) and
point at the node. Startup reads it from the configuration. Saved file and
drop-in edits reload live and only redraw, without rebuilding fonts, rows or
geometry; a later layer wins and omission inherits.

`minimum_contrast` sets the lowest contrast ratio allowed between displayed text
and its background. It takes one plain number (integer or decimal) from 1 to 21;
the default when omitted is 1, which turns it off and draws colours exactly as
before. The ratio is the WCAG relative-luminance contrast ratio, so 4.5 and 7 are
the usual readability levels and 21 means black on white. When a cell's text
colour falls below the minimum against its background, the text colour is blended
toward white or toward black in 255 steps, and whichever reaches the minimum with
the smaller move wins. When neither can reach it, the text is drawn in whichever
of white or black contrasts more. This is the pinned source's algorithm and range.
The adjustment applies per cell to the colour actually displayed: named, indexed,
truecolor and default foregrounds, after dim (faint) and reverse video are applied,
against the cell's effective background. It also applies to explicit underline
colours, to text under a block cursor (contrasted against the cursor colour) and
to the cursor trail. Selected text swaps the already contrasted text and
background colours; the ratio is symmetric, so selected text keeps the minimum.
Concealed (hidden) text and blinked-out text are not made visible. Only the
displayed colour changes: theme colours, the palette and stored cell colours are
never modified. Setting the value back to 1, or omitting it, restores the original
colours exactly; a lower value above 1 recomputes the adjustment from the unchanged
stored colours, so pairs still below it stay adjusted.
Errors name the setting and its range and point at the node: values outside 1..21
such as `0.9` or `22`, non-finite numbers, strings, booleans, a bare node, type
annotations, properties, children, extra arguments and repeated keys. Startup uses
the configured value. Saved file and drop-in edits reload live and take effect on
the next frame; a change only redraws, without rebuilding fonts or geometry, and
content and selection are kept. A palette or theme reload re-adjusts text against
the new colours. A later layer wins and omission inherits.

`opacity` sets how opaque the window is, from 0 (fully see-through) to 1 (opaque,
the default when omitted). It takes one plain number (integer or decimal). Errors
name the setting and its range and point at the node: values outside 0..1 such as
`-0.01` or `1.01`, non-finite numbers, strings such as `"0.5"`, booleans, a bare
node, type annotations, properties, children, extra arguments and repeated keys.
This is not the multiplexer's `background_opacity`, the percentage background
opacity of Agent, the command palette and translucent overlays inside the
session.

`opacity_mode` chooses what `opacity` applies to, with the pinned source's
spelling and semantics. `"background"` (the default when omitted) lets only the
default background show through, including a session theme's terminal
background when it matches the window's own `theme`, and keeps text, coloured cells, the cursor and images solid.
`"everything"` fades the whole window evenly. The value is one plain string
matched ASCII-case-insensitively (`"Everything"` is accepted);
serialization always writes lowercase. Other strings such as `"sideways"`,
non-strings, a bare node, type annotations, properties, children, extra arguments
and repeated keys are errors that name both valid values (or the duplicate) and
point at the node. With `opacity 1` the mode makes no difference.

| Layer | `"background"` | `"everything"` |
|---|---|---|
| Window clear, default-background cells (including a theme's terminal background in the window's own background colour), default padding | `opacity` | `opacity` |
| Explicit and reverse-video backgrounds, selection | solid | `opacity` |
| Text, underlines and other decorations | solid | `opacity` |
| Cursor | solid | `opacity` |
| Cursor trail | blends over the clear | `opacity` |
| Inline images, at every depth | solid | `opacity` |
| `padding_color "extend"` fills | solid; default edges see-through | `opacity` |
| Scroll-animation layer | solid | `opacity` |
| Session switch notice | solid | solid |

`"everything"` fades the finished frame by `opacity`, so the window keeps its
look and the desktop shows through evenly. `"background"` instead leaves the
default background unpainted over a see-through clear. The session switch notice
is a Yinz addition drawn after the fade, so failure guidance stays readable in
both modes. A session theme with a `terminal` block (every bundled theme) gives
panes a concrete default background. The window draws its clear in its own
background colour, taken from the `theme` option in the configuration files it
reads. When a pane's theme background has that same colour, native windows treat
pane cells on it as default background: in `"background"` mode they show through
like the rest of the clear. When the colours differ, those cells stay solid in
the colour the session paints, so a pane never shows another theme's background
behind its text. This happens with a `theme_dark`/`theme_light` pair, which
renders panes in the pinned or hue-selected variant (dark by default) whatever
`theme` names, while a theme preview is shown, and when `theme` is unset or names
a theme without a `terminal` block. To let pane backgrounds show through with a
pair, set `theme` to the variant in use, or use `"everything"`. A background a
program sets explicitly, even to the theme's colour, stays solid, as does a pane
default background set for one pane. The built-in `default` theme has no
`terminal` block, so its pane cells already use the default background.
`"everything"` is not affected.

Startup uses the configured values. Saved file and drop-in edits reload live:
a change to `opacity` or `opacity_mode` rebuilds the drawn rows once on the next
frame, without rebuilding fonts or geometry, and content and selection are kept.
A `blur` change does not redraw (see below). A later layer wins and omission
inherits. An invalid edit keeps the working settings and logs the reload error.

See-through pixels need a compositor. Wayland compositors always composite. On
X11 a compositing manager must be running and the window needs a 32-bit ARGB
visual. On macOS Yinz asks for a transparent OpenGL config, as the pinned source
does, and makes the window non-opaque only while the effective opacity is below 1,
again after each reload. Among the configs the display offers, Yinz prefers one
that reports transparency, then one that does not say, then one that cannot, and
among equals the most antialiasing samples. EGL reports transparency from the X11
visual's alpha channel, or from the config's alpha bits on Wayland, not from
whether a compositor runs. Xorg and Xwayland normally offer an ARGB visual, so on
X11 Yinz also checks for a compositing manager, which owns the
`_NET_WM_CM_S<screen>` selection, when the window opens and on each reload while
`opacity` is below 1. When the chosen config cannot show transparency, or no X11
compositing manager is running, the window draws opaque instead of darkened and
logs one warning to the client log (`$TMPDIR/yinz-<UID>/yinz-log/yinz.log`), for
example: `terminal opacity 0.6 was requested, but no X11 compositing manager is
running (no _NET_WM_CM_S<screen> selection owner), so the window stays opaque;
start a compositor and save the configuration again to apply it`. When the config
is the cause the message reads `...but the display offers no transparent surface
(is a compositor running?), so the window stays opaque`. A compositor started
later applies on the next saved configuration change; Yinz does not watch for it
in between, and a compositor that stops while the window is open leaves it
darkened until that reload. The warning repeats only after transparency was
available again. When the X server cannot be asked, Yinz logs that and keeps the
configured opacity. Run a compositor or set `opacity 1`.

Observed outcomes for this change, on Linux with Mesa 26.2 and this build. The
outputs were headless sway 1.12 outputs over a magenta background, with text, an
explicit background, a Kitty image and `padding_color "extend"` padding. Physical
monitors were not used.

- Wayland and Xwayland under sway (composited): `"everything"` at 0.6 and 0.3
  blended every probed layer evenly with the desktop, for example the default
  background (24,19,30) became (116,11,120) at 0.6. `"background"` at 0.6 left
  `padding_color "background"` padding see-through at the same blend, and pane
  cells on the theme background stayed solid. That was before native windows
  treated a theme background as the default background (described above); the
  repaired behaviour is covered by scene and wire tests and was not observed
  again on these outputs. Live edits
  switching the mode and opacity applied without changing the grid, the cell
  pixel size or the text-area pixel size reported by CSI 14t and 16t. An invalid
  `opacity_mode "sideways"` kept the working settings and logged the error.
- X11 without a compositing manager (rootful Xwayland 24 on headless sway, no
  window manager): before the compositing manager check, both modes looked
  opaque and darkened by the opacity, and no warning was logged. With the check,
  `"everything"` at 0.5 drew opaque at full intensity (the status bar kept
  (175,255,0)) and logged the X11 compositing manager warning once.
- Xwayland managed by sway's own X11 window manager, which owns
  `_NET_WM_CM_S0`: `"everything"` at 0.5 logged no warning and kept the
  configured opacity.
- macOS: not verified in this change.

`blur` asks the compositor to blur what shows through the window. It takes one
plain boolean; omission means `false`. Bare `blur`, extra arguments, properties,
children, type annotations and other values such as `1`, `"true"` or `null`
fail at the node with `terminal blur must be a plain boolean true or false`; a
repeated key reports `duplicate terminal setting blur`. Blur affects only
see-through pixels and never makes the window transparent itself, as in the
pinned source, so it shows only while `opacity` is below 1 and transparency is
available, in either `opacity_mode`. Whether it applies depends on the windowing
system:

| Platform | Blur |
|---|---|
| KDE Plasma (Wayland) | Applied to the whole window through `org_kde_kwin_blur_manager` |
| Other Wayland compositors (sway, GNOME and others) | Unsupported; one warning, which notes when the compositor offers the staging `ext_background_effect_manager_v1` that Yinz does not use yet |
| X11, including Xwayland | Unsupported; one warning |
| macOS | Applied through winit's window background blur, visible only while the window is see-through |

Yinz uses winit's blur, which binds only KDE's Wayland protocol, does nothing on
X11 and reports no capability. When a Wayland window opens, Yinz therefore lists
the compositor's globals once, on winit's own connection, to tell whether blur
applies. winit binds the blur protocol only at startup, so a compositor that
starts offering it later needs a new window. If the listing fails, Yinz logs that
and requests blur anyway, reporting its support as unknown.

Startup applies the configured value right after the window is created, before
the first frame. Saved file and drop-in edits apply live without a redraw and
without changing fonts, geometry, content or the selection; `blur false` (or
removing the setting) clears an applied blur, and an invalid edit keeps the
working value. A reload that arrives before the window exists is applied when
it opens. On an unsupported backend Yinz does not call winit at all. Unsaved
`action reconfigure` cannot change blur; see the reconfigure section.

Each outcome is logged once to the client log
(`$TMPDIR/yinz-<UID>/yinz-log/yinz.log`) and again only when it changes. Turning
blur off logs nothing and re-arms the messages, so enabling it again reports
again. Warnings:

- X11: ``terminal blur was requested, but the window uses the X11 backend
  (including Xwayland), where Yinz has no blur protocol, so nothing is blurred;
  run the native terminal under a Wayland compositor that offers
  org_kde_kwin_blur_manager (KDE Plasma), or set `blur false` ``
- Wayland without the protocol: ``terminal blur was requested, but the Wayland
  compositor does not offer org_kde_kwin_blur_manager, so nothing is blurred;
  use a compositor that offers it (KDE Plasma), or set `blur false` ``, followed
  by `(the compositor offers ext_background_effect_manager_v1, which Yinz does
  not use yet)` when it does.
- Opacity below 1 on a display without a transparent surface, after the opacity
  warning above: ``terminal blur was requested, but the window stays opaque
  because the display offers no transparent surface (see the terminal opacity
  warning), so blur has no visible effect; it applies once transparency is
  available, or set `blur false` ``. An unsupported backend reports its own
  warning instead.

On a capable backend Yinz logs at info level `terminal blur is requested through
<protocol>`, or `..., but has no visible effect while terminal opacity is 1;
lower opacity to see it` at opacity 1. When support is unknown the text reads
`although the compositor's blur support is unknown` instead of naming the
protocol.

Observed blur outcomes for this change, from the ignored
`native_graphical_blur_reports_platform_outcome` test run on Linux under sway
1.12 (wlroots), whose Wayland registry offers neither
`org_kde_kwin_blur_manager` nor `ext_background_effect_manager_v1`, with this
build. Each run started with `blur true`, then saved an unchanged `blur true`, a
`blur false` and a `blur true` again:

- Wayland under sway, at `opacity 1` and `opacity 0.6`: the Wayland unsupported
  warning, once; the unchanged reload and disabling logged nothing, and
  re-enabling logged the same warning again.
- Xwayland under sway (`WAYLAND_DISPLAY` unset), at `opacity 1` and
  `opacity 0.6`: the X11 unsupported warning, with the same reload behaviour.
- KDE Plasma (Wayland) and KWin on X11: not verified; no such host was
  available. From the source, KDE Plasma Wayland logs `terminal blur is
  requested through org_kde_kwin_blur_manager` at opacity below 1 and the
  no-visible-effect line at opacity 1; KWin on X11 reports the X11 warning.
- macOS: not verified, and not compiled, in this change. From the source, it
  logs `terminal blur is requested through macOS window background blur` at
  opacity below 1 and the no-visible-effect line at opacity 1.

`font_features` passes OpenType features to the shaper. It is one node with zero
or more string arguments:

```kdl
terminal {
    font_features "ss01" "zero" "-calt" "+dlig"
}
```

Each entry is a four-character OpenType tag of printable ASCII (`0x21`–`0x7e`),
optionally prefixed with one `+` (turn it on, the default) or `-` (turn it off).
Only on/off values exist; forms such as `"cv01=2"` are rejected. Each invalid entry
is an error that points at that entry, for example `terminal font_features: "ss1"
is not a font feature; use a four-character OpenType tag such as "ss01", optionally
prefixed with + to turn it on or - to turn it off`. Non-string entries (`4`, `true`,
`null`), named properties, type annotations, children and a second `font_features`
node in one block are errors too. A bare `font_features` node explicitly requests
no features; omission inherits an earlier layer, and the default is none. The
spelling and syntax match the pinned upstream source; there is no alias.

The list reaches the shaper in its written order, without deduplication; a
repeated or conflicting tag is passed through as written, as upstream does.
Precedence with `ligatures`/`font_ligatures` also follows upstream. An empty list
leaves the ligature setting alone. With ligatures off, `liga`, `calt` and `dlig`
are turned off unless the list names that tag, so `ligatures false` with `"+calt"`
re-enables contextual alternates. With ligatures on, `"-calt"` disables them. Any
listed feature turns run shaping on, even with ligatures off; an unrelated feature
such as `"zero"` does not re-enable ligatures. Features shape runs only: combining
and emoji clusters shape without them, and every glyph keeps its cell, so column
ownership, cursor coordinates and selection are unchanged.

Validation checks only the entry syntax. A tag changes rendering only when the
face shaping that text provides it; a tag the font lacks is accepted and has no
effect. The embedded Iosevka Term faces provide only `calt` (the contextual arrow
joins, such as `->`) and `ccmp`, so with the default font the example above changes
only `-calt`, and `ligatures` toggles `calt`. `ss01`, `zero`, `dlig` and `liga`
need a font that provides them, chosen with `font` (with `system_fonts` on). When
the primary font lacks listed tags, an info line naming them is written to the
normal log described under font diagnostics below, at startup and whenever the
font or the list changes.

Across layers a later list, including a bare node, replaces the earlier list
whole; tags are not merged. Invalid drop-ins are skipped as a whole. Serialization
writes one node with each entry as an argument (a bare node for an empty list) and
round-trips. Managed writes replace the node as one setting and preserve siblings;
invalid managed writes leave the file unchanged.

The default is embedded Iosevka Term at 12 points, weight 400. `font_weight`
accepts integers 100–900: regular and italic request that weight, while bold and
bold italic request `min(weight + 300, 900)`. Installed static fonts use the closest
available face, so an exact requested weight is not guaranteed. Embedded faces
choose regular/italic through weight 500 and bold/bold italic above it. Named
families with unavailable styles or weights log the requested family/style/weight
and actual adopted face; missing families fall back nonfatally. Variable fonts use
their supported weight range. `system_fonts false` disables installed-family lookup
and keeps embedded fonts and fallback. Unavailable discovery is diagnosed separately
from disabled discovery. CJK, emoji and symbols retain the existing fallback stack;
style faces with different metrics are fitted into the regular face's cell.

`cell_width` and `line_height` independently multiply the font's natural cell width
and height. Both default to `1.0` and accept one plain finite number from `0.5`
through `3.0` inclusive (integers are accepted). Strings, type annotations, repeated
settings and out-of-range values are errors. Omission inherits a previous layer;
explicit `1.0` resets that dimension to natural spacing. For example,
`terminal { cell_width 1.25; }` widens spacing without changing line height,
`terminal { line_height 1.5; }` increases vertical spacing, and
`terminal { cell_width 1.25; line_height 1.5; }` combines them. These are spacing
multipliers, not font points: change `font_size` to change the glyph size itself.
CJK and emoji retain their logical column widths.

`baseline_offset` moves the glyph baseline in logical pixels: positive values
lower it and negative values raise it. It defaults to `0` and accepts one plain
integer from `-64` through `64` inclusive. Strings, fractional values (including
`2.0`), booleans, null, type annotations, named/multiple arguments, children and
repeated settings are errors. Omission inherits; explicit `0` resets an earlier
layer. Serialization and managed writes preserve that zero and sibling settings.
For example, `terminal { baseline_offset -2; }` raises the baseline two logical
pixels. This is a pixel offset, independent of the platform's font-point units.

The physical offset is `baseline_offset * zoom * monitor scale`, rounded once to
the nearest physical pixel (halfway values away from zero), then added to the
natural baseline and half of any line-height change. The result clamps inside
the cell, from physical pixel 1 to the cell height. Decorations follow the bounded
baseline and remain inside the cell. Different style families and fallback glyphs
retain existing fitting/cropping; full-cell emoji can be constrained differently
from Latin, so extreme offsets need not translate every glyph's ink equally.
Offset alone preserves physical cell dimensions, grid, hit testing, cursor and
selection ownership, Copy text and cell/text-area pixel reports.

`underline_offset` moves text underlines down with positive values and up with
negative values. `underline_thickness` adds to the font's stroke with positive
values and thins it with negative values. Each accepts one plain integer from
`-64` through `64` inclusive, using the same syntax as `baseline_offset`. With
`terminal { underline_offset -2; underline_thickness 1; }`, the underline moves
up two logical pixels and thickens by one. Omission inherits the setting from the
earlier layers. Explicit `0` restores the font-derived value, which is also the
default when no layer supplies the setting. Drop-ins load in lexical order and
each key takes its value from the last valid layer that supplies it.

The terminal multiplies each adjustment by zoom and monitor scale, including
fractional values, then rounds the result once to the nearest physical pixel.
The stroke clamps to at least one pixel and at most the cell height. The position
and each pattern stroke stay inside the row. Straight, double, dotted, dashed and
curly underlines, as well as the IME preedit underline, use the regular face's
metrics, including over fallback glyphs and selected text. Strikeout and the
underline cursor have separate geometry.

Startup and saved reload use the same underline settings. An underline-only
reload updates the affected solid geometry and retains the loaded fonts, glyph
and image resources. Cell dimensions, the grid, hit testing, pixel-size reports,
selection and copied text stay the same. Combined changes to baseline, spacing,
or shaping also refresh the resources those settings affect.

Startup and saved file/drop-in reload use the same offset. Baseline-only reloads
reuse the metric path described below: faces, discovery and independent cluster
shaping survive; effective baseline/decoration or style-fit changes invalidate
cell-dependent glyphs and atlases and redraw retained rows. When baseline rendering
and style fitting agree and other rendering inputs are unchanged, equivalent saves
(including omission versus explicit zero) preserve fonts, atlases, clean retained
rows and their row buffers. Existing terminal damage still refreshes affected rows;
combined visual or shaping changes refresh the resources they require, including
run shaping for ligature or feature changes. With unchanged image content and
placements, pane geometry, cell dimensions and held-out regions, baseline-only
text changes retain inline-image placement and vertex resources. Images refresh
when their own inputs or the renderer's scene/reset state require it.
Unsaved `action reconfigure` refuses an effective offset change atomically; use
`--write` or edit the saved file. The server compares configured integers with
default zero, even when a particular window's font/scale would clamp different
integers to identical pixels. Explicit
zero equals omission only when the effective request is already zero. Saved
changes reach native windows asynchronously through file reload and the next
frame. Invalid main-file reloads preserve the active setting until a valid
correction; invalid drop-ins are logged and skipped as a whole.

Font points convert to pixels using the platform convention (96 pixels/inch on
Linux, 72 on macOS). Zoom and monitor scale apply once to that font size; spacing
multipliers remain dimensionless. Natural physical cell dimensions round first,
then the multipliers apply and round again, with a minimum of one physical pixel.
Glyphs center horizontally in the adjusted cell and the baseline moves by half
the height change, bounded inside the cell along with decorations. This retains
the pinned source's rounding, including at fractional scales. Each padding side
converts to physical pixels on its own, as `round(logical × scale)`. Left plus
right padding is subtracted from the width, and top plus bottom from the height,
before floor-dividing by the physical cell dimensions. The grid is at least one
row/column (at most 4096). A minimized zero-size window defers geometry updates.
The grid origin is the left and top padding, plus the balancing offset when
enabled. Drawing, the IME cursor area, the switch notice, pointer-to-cell
conversion for mouse reports, selection and link clicks, and the window
observation log all use that one origin. A pointer inside the padding maps to the
nearest edge cell. Cursor/selection rectangles, hit testing, graphics and reported
cell/text-area pixels all use these same cells. Text-area pixels exclude padding
and unused edge pixels: they equal rows/columns times cell height/width.
Gestures inside the padding belong to a separate issue.

Font settings reload automatically with the session's configuration updates,
including drop-ins. A `config.d` directory first created while the session is
running is discovered during the normal polling/debounce cycle.

Changing `cell_width`, `line_height`, `baseline_offset`, `underline_offset`,
`underline_thickness`, `ligatures`, `font_ligatures`, `font_features`, effective
padding (`padding`, `padding_top`, `padding_right`, `padding_bottom`,
`padding_left`), `padding_balance`, effective `padding_color`, effective
`notch_mode`, `notch_width`, `notch_height`, effective `tall_tabs`, effective `minimum_contrast`, effective `opacity`, effective `opacity_mode` or effective
`blur` with `action reconfigure` requires
`--write`, or an edit to the session's saved configuration/drop-in. An unsaved
change to any effective value refuses the entire fragment, including sibling
settings, for all requested clients, with save guidance. Equivalent values and
omissions remain valid runtime requests; explicit metric `1.0` equals omission
when the effective value is already the default. For `font_features`, omission and
a bare node are both no features and `"calt"` equals `"+calt"`; a reordered list
counts as a change. Padding compares the resolved sides and balance, so
`padding_left 4` with a current `padding 4` is equivalent; `padding_color
"background"` equals omission, and so do `minimum_contrast 1`, `opacity 1`,
`opacity_mode "background"` and `blur false`. The refusal names the
key that caused each change: `padding` when the shorthand changed a side, or the
side's own key. Before this change, unsaved padding was accepted but never
reached native windows, which read padding only from files.
`cursor_unfocused_hollow` also requires `--write` or a saved edit. It is compared
with the session's effective saved files, where omission means `true`, so an
explicit `true` against an unset saved value is equivalent. `smooth_scrolling`,
`button_depth` and `scroll_animation_duration` work the same way: each requires
`--write` or a saved edit and is compared with the effective saved files, where
omission means `true`, `true` and 100 milliseconds respectively. So do
`bookmark_swipe` and `bookmark_swipe_duration` (`true` and 200 milliseconds),
`button_pressed_depth`, `button_edge` and the `button_font*` and `title_font*`
settings, whose defaults are under [Button font and depth](#button-font-and-depth).
A label size equal to the saved size it would inherit is therefore equivalent.
An invalid fragment, with or without `--write`, is refused with
the same per-entry message as file validation, such as the `"ss1"` error above; it
names the entry rather than drawing the source pointer that `yinz setup --check`
shows. For example, disable and then restore ligatures:

```sh
yinz --session work action reconfigure --write --kdl 'terminal { ligatures false; }'
yinz --session work action reconfigure --write --kdl 'terminal { ligatures true; }'
```

For each explicitly requested underline key, the server compares the logical
value with the winning value in the session's saved main file and drop-ins. A
missing saved key counts as zero. Only the winning saved file value establishes
equivalence. CLI refusals return a nonzero
status with save guidance. Attached plugins get enqueue success and the session
server log records any subsequent refusal. The plugin config write-failure event
reports persistence failures.

The session watches the main file and config directory it started with. `--write`
persists to that directory's `config.d/yinz-managed.kdl`. If a lexically later
drop-in supplies a key, change the winning drop-in to apply the desired value.
If an underline change requires a managed write and that write fails, the entire
fragment stays unapplied. Correct the reported setting or restore a readable
regular file at the reported path, then retry. Use KDL for configuration and
layout files, plain text for pane contents files such as a layout's
`preview.txt`, and a usable regular file for the managed lock. An invalid main
file leaves the current native settings in use, and invalid drop-ins are skipped
as whole layers. A managed save can succeed while the main file is unusable or
missing when the fragment can be validated against the built-in defaults.
The session watcher reports unreadable configuration or layout inputs in the
session log and retains the last working configuration. Restore the reported
path to resume automatic reload. An optional swap layout or pane contents file
can also be removed to use the layout's fallback. The watcher also retries
malformed KDL in the selected primary layout or swap layout. Correcting the
reported layout or removing an optional swap applies the pending configuration
without another edit to the main file or a drop-in.

#### Broken theme and layout files

A theme file that cannot be read or parsed is skipped, and the log names it.
All other themes and settings load. Yinz refuses to start only when `theme`,
`theme_dark` or `theme_light` selects a theme that is missing because its file was
skipped. If a builtin theme has the same name, Yinz uses that one. The native
window does the same: it logs an unreadable theme file that is not selected and
opens. When the configuration of a running session is changed to select a broken
theme, the session keeps its working configuration, with the theme in use, until
the theme file is repaired or another theme is selected. The log names the file.
`yinz action reconfigure` keeps the theme in use too, applies the rest of its
fragment and, with `--write`, saves all of it.
A session that was opened with a good theme on the command line, such as
`yinz options --theme nord`, uses that theme instead and applies the other edits,
and the log says that the selected theme was not used. Saved edits inside
a theme whose file was skipped stay in their file and take effect once the theme
file is repaired. Until then a new edit of that theme is refused. A managed save
is still refused while a theme file cannot be read at
all, for example because of its permissions. The error names the file.

A key binding or context menu item can name a layout that is missing or broken.
Only that `NewTab` or `OverrideLayout` stops working. The other bindings and
settings load, and the binding is written back unchanged by a save. Using it
opens nothing and shows a notification with the layout file and the reason, or
says that the file loads by now and the binding must be set again. The later
actions of the same key are skipped, except `SwitchToMode`.

A change that brings such a binding is applied, and a notification names its
layout. `yinz action reconfigure` also prints the layout file and the reason to
stderr and exits with status 2, with or without an attached client. The rest of
the fragment stays applied, and saved with `--write`. If clients look up the
same name in different folders, the command and session log report each
distinct failure.

`yinz setup --check` reports broken themes and layouts, one line for each theme
file and for each key or menu item with its layout. A key that is bound in
several modes is reported once. The check reads the configuration on disk. The
session log also reports the bindings of session layouts.

```text
[THEME ERROR]: <the theme file, the line and the reason>
[LAYOUT ERROR]: Alt d in normal mode: <path>: The layout was not found
[LAYOUT ERROR]: Alt e in 16 modes: <path>: The layout was not found
```

When a missing or broken layout file is repaired, the session reloads its saved
configuration and the binding works. It retries the folder used when reading
the binding, even if a later layer changes `layout_dir`. Restoring read access
or repairing a pane contents file also triggers recovery.
Repair does not reach a binding that was
applied without saving, or one from a session layout. Apply such a binding again.
In every other case a refused binding stays refused until the configuration is
reloaded or the binding is set again: through edits of other settings, a live
update and a client resume, even if the file came back meanwhile. A binding that
did load keeps its layout through the same changes when its file is later removed
or broken, except that a live update or a resume reads the file again.

On a session file-update notification, each native window rereads its own
`--config` and `--config-dir` layers. Use shared watched paths for automatic
updates. Native configuration inputs must be
readable regular files. Symlinks to regular files work. Startup errors are
reported as described in [Startup errors](#startup-errors). Opening or switching sessions also checks the selected layout and
its swap and pane contents files. With a configured layouts directory, an
implicit or bare built-in name such as `default` selects the built-in unless
`default.kdl` exists in that directory. If both `default` and `default.kdl`
exist there, the extensionless file takes precedence. Use an explicit path
such as `./layouts/default` to select an extensionless file directly. For a
new native session, the server checks the same selected file, swap and pane
contents as it opens them, and reports any unusable input.

### Session bookmarks and switching

Press **Ctrl+Shift+B** in `yinz terminal` to bookmark the current session.
The window shows the first free number. Press Esc to dismiss the notice.
During a QUIC outage, bookmark results and failed jumps appear below the
typing warning if there is room. Esc goes to the session until contact returns.
Bookmark a second session the same way, then press **Ctrl+Shift+1** or
**Ctrl+Shift+2** to jump between them. **Switch session** puts available
bookmarks first in number order. Type `bookmark` to filter the list.

Choose **Manage session bookmarks…** in the command palette to see all nine
numbers, including empty slots. Each occupied slot shows its machine, session
and status. **Could not verify** means the window could not determine whether
the session is running or saved. Choose a number to edit it.

- **Assign session…** or **Change session…** opens the session picker. You can
  choose the current session. Choosing a session here saves the shortcut and
  leaves the window on the session you were using.
- **Move to…** changes a shortcut’s number. Choosing an occupied number swaps
  the two shortcuts, even when all nine numbers are in use. Each session can
  have one shortcut, so use this action to renumber an existing bookmark.
- **Remove…** asks for confirmation and leaves that number empty.

The manager stays open after each edit. You can move and remove offline
bookmarks. **Remove bookmark…** in the main palette still offers a direct way
to clear a shortcut. Reordering keeps background connections open. Removing
or replacing a bookmark releases its background attachment in this window
and leaves the session running.

| Shortcut | Action |
|---|---|
| Ctrl+Shift+B | Add or remove the current session |
| Ctrl+Shift+1 through 9 | Switch to the running session with that number |
| Ctrl+Shift+Alt+1 through 9 | Clear a number, even if the session has ended |

Bookmarks keep their numbers across window restarts. Windows sharing the same
Yinz data directory share `session-bookmarks.json`. Each bookmark identifies
a session by its name and local machine or SSH alias. When a window sees a
session rename, its bookmark follows the new name if that destination has no
other bookmark. A bookmark stores no terminal contents.
If the session has stopped, select its saved entry in **Switch session** and
press **Enter** to restore it. Only running sessions show a numbered shortcut.
The number alone never starts a new session.

An interactive window checks bookmarks in the background at startup, when you
open the manager or **Switch session**, after a failed jump, when a bookmarked
session disconnects and every 15 minutes while focused. It removes a shortcut only
after two checks at least five seconds apart confirm that the session is
neither running nor saved. The window briefly
shows which shortcuts it removed. Other shortcuts keep their numbers. A session
that reappears or cannot be checked resets the confirmation. Offline hosts,
older remotes that cannot check names and unresponsive sessions keep their
bookmarks.

For a local bookmark, the window records the socket and session-info directories
when you assign the shortcut. A window can remove it automatically only if
both directories match. Older shortcuts without this information
remain usable. Assign the session again to enable automatic cleanup.
SSH checks use the same environment as a jump to that host.

Once you visit a bookmarked session, the window keeps its client connected
when you switch away. Returning can show its latest screen immediately, including
output received in the background. Each live bookmark counts as an attached
client and uses memory and, over SSH, a forward and bandwidth. While its window
shows another session, it does not limit the size of a tab for others. Only the
visible session receives keyboard and mouse input.

If the visible session ends or disconnects, the window switches to a bookmark
that is still connected. If a background session disconnects, the visible session
stays active. The next shortcut to the disconnected session tries a fresh
attachment. Closing the window releases all its connections.

Clearing a number in another window releases the hidden client
when this window next reads the shared list successfully. After system sleep,
the window drops parked SSH forwards and lets QUIC tunnels resume.
Recording, timed runs or a held mouse button can also require a fresh
attachment.

If you leave the bookmark manager open in a background session, it reads
changes to the shared slots but keeps the last visible availability results
until you return.

A numbered shortcut to a session that stayed connected slides it in from the
side while the current one slides out: from the right for a higher number, from
the left for a lower one. Your typing goes to the new session at once. The first
visit, which opens a connection, and switches from the palette or a command
change the window without a slide. Set `bookmark_swipe false` in the `terminal`
block to always switch at once. `bookmark_swipe_duration` sets the length of the
slide, as a plain integer from 1 to 1000 milliseconds, 200 by default. A saved
change to either applies when the window reloads its configuration. A resize
ends a running slide.

`yinz --session SOURCE action switch-session DESTINATION` and
`yinz --session SOURCE action open-sessions` skip hidden bookmarks, headless
captures and connections still preparing to show SOURCE. A window returning
to a bookmark can receive either command once it finishes the switch, even
without keyboard focus. If no window shows SOURCE, return to its bookmark or
attach to SOURCE, then retry the command.

If a paste is pending, finish it before switching to a bookmark. Finish or
cancel text composition before switching to a bookmark or leaving one, even
for an unnumbered session on another machine. The paste, queued keys and
composed text stay with the original session. Retry with **Enter** in the
palette, the numbered shortcut or the same server request. A key held across
a bookmark switch must be released and pressed again to type in the new session.

A hidden client that receives an update request disconnects so the update
can proceed. Switching away while the visible client still owes its first
restart reply also disconnects that client. Its number stays saved and a later
visit opens a fresh connection. Abandoning a retry preserves the earlier
reusable record. When a replacement window is waiting for the server to
approve its restart, it briefly refuses switches. You can keep using the
session. Retry **Enter**, the shortcut or the server request once the restart
settles.

In the command palette, **Switch session** lists the running sessions of this
machine and of every remembered SSH host, and the saved sessions of the server
that the window is on. Choose one to move the window there, also from one
machine to another. A host is remembered once a native window or
`yinz attach --remote HOST` has shown a session there, so open the first window
on a new host with `yinz terminal --remote HOST`. The picker shows saved
sessions on the current machine. To restore one on another machine, first
switch to a running session there, or use `yinz terminal --remote HOST NAME --create`.

Choose **New remote session…** to start a session on a remembered SSH host.
In **Switch session**, type the host name and select its **no live sessions**
row to open the same form. Enter an unused name or leave it blank for the
host to choose. Select **Create and switch** to move this window to the
new session. If you cancel during connection, the host may have already
started the session.

A live bookmark is ready immediately. If the palette needs to open a connection,
the current session stays visible while you wait. Esc in the palette cancels
the switch. If the destination closes during confirmation, the window keeps
the current session and the palette explains the failure. A normal session
exit closes the window only when no other session remains connected.

The `OpenSessions` action opens the list directly. So does a click on the host
name in the tab bar or the compact bar. A click on the session name does
nothing, and one on the path of a nested session still goes to the session
around it.

A `SwitchSession` keybinding gets tab metadata from the primary layout when
available. Its swap is read only when that layout
is selected. If a selected input is reported as unusable, restore a readable
regular file or remove an optional input to use the layout's fallback before
retrying. A plain named request can resume a live bookmark on the same machine
immediately. It keeps its own forward, environment and transport even on the
same SSH alias. There is no first-frame wait or opportunity to cancel with Esc.
A missing or stale connection or an explicit tab or pane target requires a fresh
opening. For a fresh opening, a graphical native window connected to a server
from the same build keeps its source active until the destination supplies its first
structured frame. While you wait, the notice names the destination. If the
source has already shown its first repaint, the notice names it as the session
receiving input. Otherwise, pane input waits for the first repaint. A session on
an SSH host is named `HOST / NAME`. A line that is too narrow for both leaves out
the host. A second switch request leaves the current attempt in progress. Press
Escape without modifiers to cancel the pending attachment and keep the source
open, unless a tunnel contact notice is showing. A destination session that has already started opening may still be
available later. Use the same switch action to try again.

If the destination fails to open or render, the window shows the error and
keeps the source available. Press Escape to dismiss the error notice. If the
connection to the source is lost first, the window drops a fresh opening and
tries a live bookmark. If none remains, the window reports the dropped switch
after reconnecting or in the error that ends the run.

A window opened with `yinz terminal --remote` switches in the same way, to a
session on its own host. See [Remote sessions](REMOTE_SESSIONS.md#native-window)
for what it refuses.

If the window cannot read its configuration on reload, it keeps its
current settings and reports the error in the client log. After repairing a
private path, reopen the window or make a valid edit to shared watched settings
to trigger another reload.
Successful `--write` completion confirms persistence. Reload and redraw follow
asynchronously when the window can load the files and the edited values win.

Startup applies the effective ligature setting; a live
ligature-only change clears cached shaped runs and redraws retained text rows.
Faces, discovery, independent grapheme/emoji shaping, raster glyphs and atlases
remain cached. Cells, column ownership, cursor coordinates, selection and copied
source text stay unchanged. Ligature-only changes keep physical cell metrics and
the grid unchanged, so they emit no resize or pixel-size reports. Combining and
emoji clusters still shape with programming ligatures disabled; cursor, pane,
style and fallback boundaries retain their existing behavior.

Startup applies the effective feature list. A live change to `font_features`
alone, or together with `ligatures`, takes the same path as a ligature-only change:
it clears cached shaped runs and redraws retained text rows, and keeps faces,
discovery, cluster shaping, raster glyphs, atlases, cells, cursor, selection, Copy
text and physical geometry, so it emits no resize or pixel-size reports. Upstream
rebuilds all fonts for any font change; this lighter path is a Yinz adaptation, and
tests check that its output equals a fresh build. Combined with a `cell_width` or
`line_height` change, it follows the metric path below and still clears shaped runs.
Combined with a family, weight, size, zoom or monitor-scale change, it follows the
replacement path.

Metric-only changes retain loaded faces, discovery, character/cluster coverage
choices and independent grapheme shaping. They recompute physical metrics and
style-face fitting, discard cell-dependent rasters, cluster/procedural sprites
and atlases, and redraw retained rows when effective metrics or fitting change.
Width/fitting changes also clear cell-relative run shaping. Multipliers that round
to identical effective output retain those resources and send no geometry reports.
A simultaneous ligature toggle or feature-list change still clears run shaping,
including when only the line height changes. Other effective font
changes (family, weight, font size, zoom or monitor scale) replace affected face,
shaping, glyph and atlas caches. Both paths preserve visible content and selected
Copy text. When a grid resize reflows text, the local highlight follows a unique match of the selected
display units and surrounding context. If content moves offscreen or its location
is ambiguous (including pane-layout changes), the highlight disappears and Copy
retains the original text until a new selection, Escape, typing or session switch.
The structured frames do not identify hard versus soft wraps, so Copy preserves
the original selection’s newline semantics. Equivalent settings
and paint-only changes retain font caches. Padding and balance changes update
geometry and the grid origin without reloading fonts. Reload, resize, zoom and
monitor-scale changes recompute the physical sides and origin, so pointer
targeting follows the drawn cells. An origin-only change, such as toggling
balance or resizing within one cell, sends no cell, text-area or grid report. Zoom and monitor-scale changes use the same path; final raster
sizes are bounded to 4–512 physical pixels with a diagnostic when adjusted, without
changing configured point values. Cell/text-area reports refresh when their values
change; grid resize reports refresh when rows/columns change. New connections and
explicit size queries always receive current reports. Invalid reloads retain the
working native settings. Replacing installed font files in place is not a watched
configuration source; restart to reload those files.

Focused ligature checks cover both configuration spellings, sorted drop-ins,
managed writes and warmed enabled/disabled/enabled transitions through the
production font-update path. Linux headless EGL pixel checks compare live output
with independent fresh renders, including cursor interruption, selection and
Copy preservation, four styles, CJK and emoji. Headless EGL does not establish
Wayland/X11 desktop or macOS GL behavior. A separate Wayland smoke check for
this ligature change at scale 2 captured joined programming symbols, unjoined
symbols after a live legacy-alias drop-in, and the restored joined output after
a canonical drop-in. Desktop selection/clipboard behavior was not established
by that capture; the deterministic application and GPU checks cover selection
and Copy. X11 and macOS execution were unavailable.

Focused `font_features` checks cover entry validation and spans, omission versus
an empty list, round trips, wholesale layering through sorted drop-ins, managed
writes, unsaved `action reconfigure` refusal, production font options and
precedence with the ligature setting. The unprovided-tag log is unit-tested
against the embedded faces. Warmed reload checks with embedded Iosevka
Term toggle its `calt` arrow join through feature-only, feature-and-ligature,
feature-and-metric and replacement updates, comparing live scenes with fresh
caches. Linux headless EGL pixel checks compare live output with fresh renders at
two cursor positions. Wayland/X11 desktop and macOS rendering of this setting were
not checked.

An earlier font-settings change recorded a native Wayland smoke check at scale 2
for drop-in reload and CSI cell/text-area replies. Its powered-off display
prevented visual capture and manual selection/zoom checks; that observation is
prior evidence, not a ligature-toggle visual check.

Fresh issue #106 smoke evidence (2026-11-13): this worktree's debug `yinz`
ran on Linux/Sway Wayland, output DP-6 at 5120×2880 and scale 2, with embedded
Iosevka Term (`system_fonts false`, 12 points, padding 4). Saved drop-in reloads
produced the following measured physical geometry. CSI 16t cell replies, CSI 14t
text-area replies and the pane's TIOCGWINSZ pixel/grid values agreed:

| Width × height multiplier | Cell pixels | Grid columns × rows | Text-area pixels |
|---|---|---|---|
| 1 × 1 | 16 × 40 | 157 × 67 | 2512 × 2680 |
| 1.5 × 1 | 24 × 40 | 104 × 67 | 2496 × 2680 |
| 1 × 1.25 | 16 × 50 | 157 × 54 | 2512 × 2700 |
| 1.5 × 1.25 | 24 × 50 | 104 × 54 | 2496 × 2700 |
| Reset to 1 × 1 | 16 × 40 | 157 × 67 | 2512 × 2680 |
| Reset, resized window | 16 × 40 | 88 × 19 | 1408 × 760 |

Cropped desktop captures showed the changed horizontal/vertical spacing in four
styles, CJK, emoji and box drawing, followed by reset and window resize. The
fixture repainted after grid changes. Earlier one-shot raw-output captures became
blank when server reflow moved that output into scrollback; full server dumps
retained the text. Those captures do not establish viewport preservation, and
this change does not alter server scrolling policy. Structured application and
headless EGL tests separately exercise combining/ZWJ units, retained rendering,
selection/Copy and resize reanchoring, including zoom and simulated scale changes.

Desktop keyboard zoom/reset and drag/clipboard interaction were not exercised in
this run. Only one physical output was available, so no real mixed-DPI monitor
transition was verified. X11 (`DISPLAY` unset) and macOS were unavailable. These
remain desktop acceptance limitations; headless EGL and simulated scale matrices
do not substitute for those checks. Historical smoke observations above retain
their original scope and are not current issue #106 verification.

Issue #107 baseline-offset observations (2026-11-15): this worktree's debug
binary ran in bounded foreground Linux/Sway Wayland sessions on DP-6 at
5120×2880, scale 2, using embedded Iosevka Term, 12 points and padding 4.
Cropped captures of a visible native window showed `+2` lowering Latin ink by
4 physical pixels and `-2` raising it by 4, with the same Latin/four-style,
CJK and emoji sample retained. Saved `--write` changes and direct drop-in edits
reloaded; an invalid main file retained the prior placement, and a corrected
file applied the negative offset. Unsaved reconfiguration returned save guidance.
After the window was resized and the sample repainted, offset-only changes kept
the 98×18 grid, 16×40 cell pixels and 1568×720 text-area pixels; native CSI 16t,
CSI 14t and pane TIOCGWINSZ replies agreed before/after the changes.

These observations establish Wayland scale-2 placement and file-event delivery.
Earlier obscured/expired-window crops are excluded. Desktop keyboard zoom/reset,
drag selection/clipboard, physical normal-scale and mixed-DPI transitions remain
outstanding acceptance checks; X11 and macOS were unavailable. Portable CPU tests
and Linux EGL pixel tests separately cover signed/boundary offsets, fractional
scales, zoom/reset, distinct style families, CJK, emoji/combining/ZWJ clusters,
selection/Copy, geometry, resource invalidation and clamped-equivalent updates.
They do not substitute for the outstanding desktop observations.

Font diagnostics go to the normal log, `$TMPDIR/yinz-<UID>/yinz-log/yinz.log`
(`/tmp` when `TMPDIR` is unset).

`startup_mode` accepts `windowed`, `maximized`, `fullscreen`, and `remember`.
Set either or both startup dimensions in the host configuration or a drop-in.

```kdl
terminal {
    initial_columns 100
    initial_rows 30
}
```

Each setting accepts a whole number from 2 to 1000 cells. For each axis, an
explicit `--cols` or `--rows` takes precedence, followed by the cached physical
size in `remember` mode, the configured cell count, and the default of 120
columns or 40 rows. A missing or invalid cache falls back to the configured
size. The CLI startup mode takes precedence over the configured mode.

Windowed startup adds left plus right padding to the requested columns and top
plus bottom padding to the requested rows, at the display's measured scale. Wayland limits the correction to the inner size already granted by the
compositor. At fractional scales Yinz fits cell-based axes to whole logical
pixels and chooses the closest legal physical extent for each remembered axis.
The grant can leave fewer cells than requested, even on a large display. X11
waits briefly for initial window-manager placement before correcting at the
observed scale. Subsequent moves and resizes use the live window geometry.
Maximized and fullscreen extents follow the compositor or window manager.

Very large windowed or remembered requests are reduced to fit drawable and
cell limits. Yinz checks actual opening grants while placement or the correction
is pending and reports a sizing error if a grant exceeds either limit. Session
layouts must first fit the provisional grid of 120 by 40, or the explicit
`--cols` and `--rows` values subject to the graphical cell limit. If Yinz
rejects the initial layout for lack of room, retry with larger explicit
`--rows` or `--cols`. The headless diagnostic uses its explicit flags or 120 by 40.

Save these settings in the host configuration or a drop-in, or use
`yinz action reconfigure --write`. Explicit axis values require a save even
when they match the current values. An axes-only save affects new windows
according to drop-in order and preserves the open window's viewport and content.
A saved fragment with other live settings still applies those settings to the
running session.

Run the desktop fixture at an observed 1× scale and again at 2×. It reports the
granted extent, scale, cell metrics, per-side physical padding, balance, grid
origin and viewport containing the pane marker for each mode. Its configuration
uses asymmetric, balanced padding. The test checks each side's rounding at the
observed scale, and checks that the observed grid and origin match the fit
formula above. In windowed mode, once the grid settles, it rewrites the
configuration to move the top padding and turn balancing off. It then expects the
reload to move the origin without changing the grid. The test checks Wayland's configured state and reads `_NET_WM_STATE`
with `xprop` on X11. Confirm the mode independently in the desktop when that
observation is unavailable, including on macOS.

```sh
cargo x test -p yinz --test native_terminal --run-ignored only --no-tests fail --no-capture -E 'test(=native_graphical_startup_fits_configured_grid)'
```

For exact-grid checks, arrange for floating windows with enough granted space
for the configured cells and use a desktop that honors the requested modes.
Set `YINZ_NATIVE_TEST_FLOATING=1` for that run. Windowed should settle at 100 by
30. Remember should fit the saved 800 physical pixels in width, with the explicit
30 rows checked independently. A tiling grant or a mode the desktop declines
is reported as limited desktop coverage.

The fixture does not move windows between outputs or send pointer input, so check
padding by hand for those cases. Use asymmetric, balanced padding (the fixture's
`padding 4; padding_left 6; padding_top 3; padding_balance true`). Move the window
between outputs with different scales. After each move, the logged observation's
sides should match the new scale and its origin should match the fit formula.
Content must not cross the far padding. Then run a mouse-reporting program such as
`printf '\033[?1003h'; cat -v` and click cell centres and points just inside each
cell edge near all four sides. Shift-drag a selection too. The reported cells and
the highlight should match the cells under the pointer. Repeat after a balance
reload and after a zoom change.

Issue #110 padding observation (2026-11-22): this worktree's debug binary ran the
desktop fixture on Linux Wayland, on one 5120×2880 output at scale 2. The
compositor tiled the windows, so exact floating fit was not checked. The run
passed with these observations, given as left/top/right/bottom sides:

| Mode | Extent | Sides | Balance | Origin | Grid |
|---|---|---|---|---|---|
| Remember, maximized | 5088×2780 | 12/6/8/8 | on | 18, 9 | 316×69 |
| Fullscreen | 5120×2880 | 12/6/8/8 | on | 18, 19 | 318×71 |
| Windowed, after reload | 5088×2780 | 12/2/8/8 | off | 12, 2 | 316×69 |

The windowed reload moved the origin without changing the grid. The desktop did
not apply maximized mode. Mixed-DPI moves, the manual pointer checks above, X11
and macOS were not exercised.

`cursor_style` accepts `block`, `bar`, and `underline`.

`cursor_trail` is enabled by default. A jump of at least two cells can show a
comet immediately. If the cursor moves again less than 25 ms later, the window
drops the trail and shows the cursor at its latest position. After a burst, a
jump of at least two cells with a gap of 25 ms or more draws a trail from the
most recent position. Set `cursor_trail false` to disable the effect.

`macos_option_as_alt` accepts `none`, `left`, `right`, and `both`.

`cursor_unfocused_hollow` takes a plain boolean, `true` by default (the pinned
source's default and the earlier always-hollow behaviour). While the window is
unfocused, `true` draws an outlined block that does not blink, whatever
`cursor_style`, `cursor_blink` or the program requests. The outline leaves the
cell's colours alone and its stroke follows the physical cell metrics, so it
scales with HiDPI. `false` keeps the configured `cursor_style` and `cursor_blink`
while unfocused, or the program's requested shape and blink when those are unset.
Regaining focus restores them. A hidden cursor stays hidden in every combination,
and the composed session state still decides which pane or overlay owns the
cursor, including IME preedit. Other values, typed values, extra arguments,
children and duplicates are rejected at the node, as for `cursor_trail`.
Startup reads the setting with the rest of the terminal block, and a later
drop-in wins. A file reload applies it to the cursor only: when the effective
cursor changes, only the cursor row is rebuilt, without font, cache or geometry
work. A focus change does the same, and a repeated focus event does nothing.
Content and selection are preserved.

`smooth_scrolling` takes a plain boolean, `true` by default. When the session
reports that a pane's view moved through its scrollback (see Scroll metadata
under [Frame features and image media](#frame-features-and-image-media)), the
window slides that pane's rows into place instead of jumping. While the slide
runs, the pane's rows are drawn in a separate layer and left out of the retained
scene; they return when it ends. `scroll_animation_duration` sets how long a
slide takes, as a plain integer from 1 to 1000 milliseconds, 100 by default.
Other values, typed values and duplicates are rejected at the node. `false`
jumps immediately. A full repaint, a clear, a geometry change, a frame error, a
session switch, a font or cell metric change, and a reload that changes either
setting cancel running slides. Headless capture applies the same frames but
never draws. Touchpad momentum is not provided.

Issue #115 observations (2026-11-24): this worktree's debug binary ran in
bounded foreground headless Sway 1.12 sessions (GLES2 renderer) on a
1200×600 output at scale 2. A second empty output received focus, and a
scratch `zwp_virtual_keyboard_v1` client gave the headless seat a keyboard, so
the window got real keyboard enter/leave events. Without that keyboard Sway
reported the window unfocused, but the client got no focus event and kept its
configured cursor. Captures with embedded Iosevka Term at 12 points showed:

| Case | Wayland (scale 2) | X11 (Xwayland) |
|---|---|---|
| Default, unfocused, bar/underline/block | Outline, 2-pixel stroke on a 16-pixel cell | Outline |
| Focus regained | Configured bar/underline/block | Same |
| `false`, unfocused | Configured bar/underline/block | Same |
| `false` with `cursor_blink true`, unfocused | Bar blinks | Same |
| Default with `cursor_blink true`, unfocused | Outline, no blinking over 3 captures | Same |
| Drop-in reload to `false` while focused, then unfocus | Bar | Same |
| Drop-in reload to `true` while unfocused | Outline immediately | Same |
| Invalid drop-in (`cursor_unfocused_hollow 1`) | Drop-in skipped, main file applies | Same |

The session's own desktop output, an active selection under the cursor (no
pointer device in the headless seat; selection is covered by the window tests),
mixed-DPI moves and macOS were not exercised.

Use Ctrl+Shift+C/V (Command+C/V on macOS) for copy/paste. Hold Shift while
dragging to select locally when the session handles mouse events. Ctrl-click
opens a hyperlink: one the program set with OSC 8, or a URL in the pane's text.
Yinz reads URLs from the text on screen at every render, so a link follows the
text also when a program repaints only a part of it. It recognizes `http`,
`https`, `ftp` and `mailto` URLs.

Right-click a hyperlink for **Copy URL** and **Open URL** in the default context menu, also
in a terminal client. Open URL starts the browser on the machine the client runs on, not
on the session's host, even with `open_links false`. It is offered for `http`, `https`,
`ftp`, `ftps`, `mailto` and `file` URLs. A client older than this feature ignores it.

A URL on several rows is one link if the terminal wrapped it. It is also one link
if a full-screen program broke it at the pane's right edge, moved the cursor
straight to the start of the next row and printed the rest there. `less` prints
the rows of a line from the last to the first when it scrolls back, and can print
the next row over its prompt when it scrolls on. On the alternate screen, which
`less` uses unless an option such as `-X` turns it off, these rows are joined as
well. If only the first rows of a URL fit above the prompt, the link ends with them.
When other programs scroll back and print a row above another, the two rows stay
separate. Other text printed later at the start of a joined row begins a new line,
such as a status line that replaces a longer one, and so does text that follows a line
feed at the edge. A shell that edits a wrapped command line keeps it one line.

When a program breaks a URL in any other way, such as on the main screen, inside a
margin or panel, or with a line feed, only its first row is linked, and that link
opens an incomplete URL. The same happens when an editor prints only the second row
of a wrapped URL and its first character changed, because that looks like a new
line. It also happens when `less` scrolls back on the main screen, as with
`less -FRX`, the options Git gives `less` by default, and after you delete back to the
start of a wrapped row in a shell that does not use bracketed paste, such as bash
before 5.1. Copy the whole URL instead, or have the program draw the screen again.

A link can also be too long. `nano` and other curses programs print a line that is
exactly as wide as the pane in the same way as a URL that they broke there. If such a
line ends with a URL, the word at the start of the next line becomes a part of the
link. Copy the URL without that word instead.

The copy shortcut copies that local selection to the regular
clipboard. A pane's OSC 52 write keeps its selection: `p` writes PRIMARY and any
other selection writes the regular clipboard, so `copy_clipboard "primary"`
copies land in PRIMARY. macOS has no PRIMARY and uses the pasteboard for both.
Ctrl+Shift+V pastes the regular clipboard. The middle button pastes when
`middle_click_paste` is enabled: on Linux it reads PRIMARY when
`copy_clipboard` is `"primary"` and the regular clipboard otherwise.
The window takes `copy_clipboard` for this rule from its own local
configuration, while the attached server routes copies by its own setting. If
you set `copy_clipboard "primary"` only on a remote host (`--remote`) or only
for the session (`options --copy-clipboard primary`), copies land in PRIMARY
but middle click still reads the regular clipboard. Set it in the local
configuration too.
Ctrl+Shift+plus/minus/0 or Command+plus/minus/0 changes or resets font zoom.
Host queries do not receive clipboard contents.

### Button font and depth

The server marks the cells of tabs, tab groups, key hints, other ribbons, command
palette buttons and, with `pane_frame_style "titles"` (the default), pane titles. The
window gives those buttons raised or sunken edges, and can draw their labels in a font of
their own. All these settings go in `terminal { }` and reload while the window is open:

| Setting | Value | When omitted |
|---|---|---|
| `button_font` | Any installed family, monospace or not | The terminal's font |
| `button_font_weight` | Integer from 100 to 900 | Each label's own weight, regular or bold |
| `button_font_italic` | `true` or `false` | Each label's own slant |
| `button_font_size` | Points from 3 to 384 | `font_size` |
| `title_font`, `title_font_weight`, `title_font_italic`, `title_font_size` | The same, for pane titles only | The matching `button_font` setting |
| `button_depth` | Whole logical pixels from -16 to 16, or a boolean | `true` |
| `button_pressed_depth` | The same, for selected buttons | The opposite of `button_depth` |
| `button_edge` | `"solid"` or `"soft"` | `"solid"` |

```kdl
terminal {
    button_font "Inter"
    button_font_weight 600
    title_font_italic true
    button_depth 3
    button_pressed_depth -2
    button_edge "soft"
}
```

A positive depth raises a button, a negative one sinks it in, and 0 or `false` draws it
flat. `true` draws an edge as thick as the font's lines: raised for `button_depth`, sunken
for `button_pressed_depth`. Pane titles always use `button_depth`. Depths in pixels follow
zoom and the display's scale. An edge takes at most a third of the row's height and one
cell of its width, so a deeper setting looks the same from there on; a larger `line_height`
makes room for more. The light and dark shades come from each button's own color, by the
rules of Tk's 3D borders. `"soft"` fades them into that color, which needs an edge of two or
more pixels to show. Where a button ends in an arrow, the arrow stays and that side gets no
edge. A tab that takes several rows beside a notch is one button, and the edges follow the
rows where the window spaces or crops them. Its title is centred there also if buttons are
flat.

The session sizes buttons in cells of the terminal's font, so a label font does not change
how wide a button is or where clicks land. A label is centered where its cells were, or
stays at the side it was aligned to. One that is too wide shrinks to as little as 70% of its
size and then ends in `…`. A font that is too tall for the row shrinks to fit it. Characters
that the font lacks, such as emoji and icons, keep the terminal's fonts and cells. A label
is drawn in cells of the terminal's font while part of it is selected or under the cursor,
and always if it has right-to-left text, a hyperlink, or a line under or through only part
of it. `ligatures` and `font_features` apply to labels in
the terminal's font, and another font keeps its own ligatures.

A blank `button_font` or `title_font` is the terminal's font, so `title_font ""` keeps
titles in it when buttons have another. With `system_fonts false` no family is looked up,
and with a family that is not installed, or that has only bitmaps, the window logs that and
uses the terminal's font.
Labels in the terminal's font also skip a `font_bold`, `font_italic` or `font_bold_italic`
family that has only bitmaps.
A family without the weight you ask for, or without an italic, uses its closest face and
logs that too.
None of these settings affect other terminals or the web client. The mark is three bits of a
cell's attributes, needs no negotiated feature, and is ignored by older windows. ANSI
clients never receive it.

### Text size of one pane

A window can show a single pane, tiled or floating, with smaller or larger text than the rest. The
sizes are 50, 60, 70, 80, 90, 100, 110, 125, 150, 175, 200, 250 and 300% of the window's
font size. Usually the pane keeps its place and its program gets more or fewer columns and
rows. Borders and titles keep their text size. Zooming the window scales every pane and
keeps their proportions.

With `max_agent_width` set to 80 or more, an agent pane can widen as its text gets larger
so the same number of columns still fits. Smaller text keeps the width limit at its 100%
value. For example, with `max_agent_width 100` and enough space, the agent gets 100 columns
at both 100% and 200%, and 200 columns at 50%. The window that sizes the shell sets this
limit for everyone. Neighbouring panes can use any space the agent leaves free.

The pixels past a pane's last whole cell belong to no cell. A click there focuses the pane and
the wheel scrolls it, but a program that tracks the mouse hears of neither.

An image shown at its own size is scaled to cover as many cells as at 100%. If there is no
memory left for the scaled copies, those of images that are not on screen make room. After that,
further images are drawn unscaled: at small text sizes they cover fewer cells, and at large ones
their right and bottom are cut.

**Choosing a size.** These keys act on the focused pane:

| Keys | Text size |
| --- | --- |
| Ctrl+Alt+Shift+minus, or Command+Option+minus | One size smaller |
| Ctrl+Alt+Shift+plus, or Command+Option+plus | One size larger |
| Ctrl+Alt+Shift+0, or Command+Option+0 | Forget the choice |

A press skips sizes that look the same as the current one at the window's font size, and
does nothing at the smallest and the largest. With a server from before these sizes, the
keys choose 80% and 100%.

When the focused pane has no choice of sizes, such as an overlay, the same keys
zoom the whole window.

**Defaults.** `plugin_text_sizes` in `config.kdl` sets the size that a plugin's panes
start with:

```kdl
plugin_text_sizes {
    files "compact"
    strider "125%"
}
```

See [default text size](PLUGINS.md#default-text-size) for what an entry can name. Shells
have no default and start with normal text.

The builtin tab bar is compact without an entry. The status bar, the compact bar and the
titles of all panes, with stack headers and subtitles, take the same size. An entry for
`status-bar` or `compact-bar` gives that bar a size of its own. Bars and titles keep their
height, with their rows centred in it, and all of a bar's height takes clicks. A title or a
bar with one row has no space for larger text, so above 100% it stays normal. For normal text
in all of them:

```kdl
plugin_text_sizes {
    tab-bar "normal"
}
```

**Precedence.** The window's own choice for the pane comes first, then the plugin's
default, then normal text. A choice belongs to one window and one pane. It lasts until
you reset it, the pane closes or the window detaches, and it is not saved.

**Shells have one size.** A plugin draws each client separately, so every client has its
own size. A shell runs one program for everybody:

- The first window to choose another size than 100% for a shell sets its columns and rows,
  and other windows cannot take that over. It keeps them while it steps to other sizes, and
  gives them up when it returns to 100%, resets, detaches or goes to another tab. Then the
  earliest other window in the tab that chose a size for the shell takes over. If there is
  none, the shell returns to its normal size.
- Larger text fits fewer rows and, unless the pane widens, fewer columns. Clients that show
  the shell with smaller text can see blanks to the right and below.
- If everybody leaves the tab, the shell keeps its last size.
- A client with fewer cells than the shell sees part of it. This applies to ordinary
  terminals and to windows that show the shell with larger text. The part follows the
  cursor until you pan.

**Panning.** Focus the shell and enter Scroll mode (Ctrl+s) or Search mode. The default
keys are:

| Key | Action | Configured as |
| --- | --- | --- |
| `,` and `.` | Pan half a view left and right | `PanPane "Left"`, `PanPane "Right"` |
| `;` and `'` | Pan half a view up and down | `PanPane "Up"`, `PanPane "Down"` |
| `v` | Follow the cursor again | `FollowPaneCursor` |

The actions can be bound in any mode. The view stays where you pan it, also while you
type, until you follow the cursor again. Panning changes only your own view, not the
shell's size or what others see. Clicks, selection and copy use the cells you see. The
keys do nothing when you already see the whole shell.

**Attaching, detaching and resizing.** The tab is as wide as its narrowest interactive
client and as high as its lowest one. When a client attaches, detaches or resizes, the
panes are laid out again if that changes, and a pane with another text size then gets as many
of its cells as fit its new place. Zooming a window, or moving it to a display with another
scale, also measures its cells again. Attaching never changes the text size another
window chose.

**When text stays normal.** These cases use normal text:

- Ordinary terminals, and windows or servers from before this feature. They can still
  pan a shell that a newer window gave smaller text, if the server has this feature.
- Every size but 80%, in windows or servers that know only compact text.
- Overlay panes.
- A pane that shows an image. In a shell only images in view count.
- A plugin pane under the display cutout of a window in notch mode, except the builtin tab
  bar at 80%.
- A pane too small for one whole cell of the size, or a font size at which its cells and
  normal ones come out the same.
- Panes beyond the limit of 524288 scaled cells in one window.

Except for old programs, the chosen size returns when the reason ends. See
[scaled panes](#scaled-panes-928) and
[shared geometry and input](#shared-geometry-and-input) for the details.

### Pane `TERM`

A session created by `yinz terminal` sets `TERM` for its panes and ignores the value
of the terminal or launcher that started the window. It uses `/usr/bin/infocmp` to check
which terminfo entries load, trying `xterm-kitty` before `xterm-ghostty`.
If neither entry loads or `infocmp` is missing, it uses `xterm-256color`. It also
sets `COLORTERM=truecolor`. Sessions created with `--remote HOST --create` make the same
choice from the entries installed on the host, unless the SSH login supplies a `TERM`
other than `dumb`.

To choose another value, set it in the configuration of the machine that runs the
session:

```kdl
env {
    TERM "xterm-256color"
}
```

A remote pane uses `xterm-256color` if its host lacks the chosen `xterm-kitty` or
`xterm-ghostty` entry. So does a Bubblewrap pane that cannot see the entry, such as one in
the host's `~/.terminfo`. Bubblewrap skips entries reached through symlinks because
their targets may be outside the sandbox.

`ssh` passes `TERM` unchanged to the host it connects to. If programs there report an
unknown terminal, install the entry on that host or use the setting above. Some programs
treat `xterm-kitty` as Kitty itself and may try features Yinz does not have. A running
session keeps the environment it started with, so recreate it to pick up a change.

Programs can also ask any Yinz pane about its features with XTGETTCAP
(`DCS + q`), which needs no terminfo entry and works over `ssh`. Panes report
truecolor, styled and colored underlines (unless `styled_underlines` is off),
strikethrough, cursor styles, synchronized output, scrolling and clipboard
writes. The terminal name (`TN`) is not answered; use `TERM` or XTVERSION.

### Remote transport

`remote_transport` names the transport a native remote window uses to reach its host:
`"ssh"` (the default) or `"quic"`. With `"quic"`, SSH still authenticates and starts the session,
and the window then attaches through a [QUIC tunnel](REMOTE_SESSIONS.md#quic-tunnel) over UDP. If
the tunnel is unavailable, for example because a firewall blocks UDP, the window uses SSH
forwarding, and the client log says why. See how to tell [which transport is
active](REMOTE_SESSIONS.md#which-transport-is-active), and what to set for
[hosts behind ProxyJump](REMOTE_SESSIONS.md#hosts-behind-proxyjump). If an attached tunnel loses
contact, the window shows "No contact with HOST for N s" and waits up to 10 minutes for the tunnel to
resume; see [what to do](REMOTE_SESSIONS.md#when-the-tunnel-goes-silent). It also behaves differently
[when the machine sleeps](REMOTE_SESSIONS.md#when-the-machine-sleeps). The value is
one plain lowercase string; anything else fails with `terminal remote_transport must be "ssh" or "quic"`. Set it
inside `terminal { }`. Yinz ignores unknown top-level settings, so a `remote_transport`
outside the block does nothing. A later drop-in's explicit `"ssh"` overrides an earlier
`"quic"`.

The window reads it from the configuration of the machine the window runs on, never from
the remote host's. It is captured together with the SSH environment when
`yinz terminal --remote` launches, or when you pick a host in the session picker.
Recovery and an update restart reuse the captured value, so an edit affects windows opened
later. An unsaved `action reconfigure` of this key is accepted but does not reach any
window. `yinz attach --remote` does not use the setting.

A build without this setting refuses any explicit value, `"ssh"` included. If you only
want the default, leave the line out. The value is refused in:

- the configuration file;
- the state a native window, local or remote, carries across an update restart, and the
  state a `yinz attach` client carries, which includes its configuration as KDL;
- the state a session server hands to its replacement when the session is updated in
  place, even with no native window attached. It includes each client's session
  configuration, so it carries a value from the session host's files or from an unsaved
  `action reconfigure`.

Before you roll back to such a build or pin it, remove the line on the window's machine and
on the session's host, including from `config.d/yinz-managed.kdl`, and reopen the windows
and `yinz attach` clients. A value set by an unsaved `action reconfigure` is in no file, and
reconfiguring to `"ssh"` keeps it explicit. End the session to drop it. You can instead edit
the session host's configuration file by hand and change another setting: the reload
replaces every unsaved session setting. An edit that changes only `initial_columns`,
`initial_rows` or `plugin_runners` does not, so change some other setting, such as `theme`.

#### QUIC keep-alive

With `remote_transport "quic"`, `quic_keep_alive_ms` sets how long both ends wait before
pinging an idle tunnel. Use a plain integer from 500 to 30000 milliseconds in the local
`terminal` block. The default is **5000** (5 seconds). Longer intervals save data on
metered connections but can delay the contact warning and recovery after an outage or
network change. Set `quic_keep_alive_ms 500` for the previous, faster cadence.

The window captures the interval with the transport at launch or host selection and
reuses it on reconnect and restart. An older relay uses 500 ms at both ends. SSH
forwarding is unaffected. See [the traffic and recovery measurements](REMOTE_SESSIONS.md#quic-tunnel).
Before rolling back to a build without this key, remove any explicit value and follow
the same restart precautions as for `remote_transport` above.

### Predictive echo

`predictive_echo true` draws the letters you type in a native remote window at once, before the host
echoes them. Backspace is drawn at once too. The default is `false`. It works over
SSH and QUIC. On links with a round trip above about 160 ms, the letters have a dotted underline until the
host's echo replaces them. The session receives the same input either way, and selecting, copying and recording
use only what the session has shown.

If you delete a whole word that the session has shown, its letters stay hidden until the session deletes them
too. There is an exception: if the word you type in its place begins with the same letters, those letters of
the old word can appear for a moment, because they look the same as the new ones. After `gti` is replaced by
`git`, that is the `g`. If you press Enter in between, old letters can also appear when they end like the text
typed after it. Near the right edge of the pane and in text that wrapped, deleted letters can also return for a
moment. What you type in place of the word appears at the speed of the link until the program has
echoed a letter of it, except in an empty Claude or Codex composer.

Letters that were already drawn can vanish until their echo arrives when you press Tab, an arrow, Esc or another
control key, because the window cannot know what the key does to them.

Drawn text is not yet confirmed by the host, even without an underline. After 3 seconds without an
answer, it gets the dotted underline on any link, so underlined text that stays is a sign that the connection may be
gone. SSH takes about 60 seconds to notice that. If the connection is lost, the text drawn early disappears
and the session may never have received it. The reconnecting overlay then says `Any unsent typing was lost.` if it
has room. Check the line after the window reconnects.

The setting is read only on the machine the window runs on. It has no effect on a local session, on
`yinz attach`, or on a window opened with `--record` or `--duration-secs`.

After you edit the file on the window's own machine, close the window and open it again. A reconnect keeps the
settings the window already has. An open window rereads its settings only when the session it shows reports a
changed configuration file, and for a remote window that is a file on the host. If a window does reread them,
turning the setting off takes effect at once, and turning it on at the window's next connection.

Typed text is drawn early only when all of these hold:

- The link is slow: round trips above about 60 ms. Once shown, it continues until they fall to about 40 ms.
  A letter that takes longer because the program or a computer is busy does not make the link count as slow.
  A new connection counts as slow until it is measured. If its round trips are between these two values, letters
  are drawn early from the start, and between about 100 and 160 ms they are underlined from the start.
- The program has echoed a letter that you typed since the last Enter, click or other pointer input, or key that
  is not text or Backspace. The first letters on each line therefore appear at the speed of the link, and
  nothing is drawn at a prompt that shows no letters or masks them. Empty composers of Claude and Codex are the
  exception, see below.
- The program shows its cursor.
- The session runs a Yinz that reports handled input. If it does not, the client log says so once per
  connection, and the window works as without the setting.

One password case is not covered. After `ssh host` and Enter, the terminal still echoes until `ssh` turns that off
to ask for a password. If you type the password before the prompt appears, its first letters can be echoed on
the screen, as they are without this setting, and the letters after them can then be drawn too until the prompt arrives. Wait
for the prompt before typing a password.

#### Claude and Codex

An empty Claude or Codex composer shows what is typed, so there letters are drawn from the first one, over the
placeholder. `predictive_echo` controls this too. The first letters still appear at the speed of the link:

- after `!` or `?`, which both programs act on when the composer is empty;
- for a message that starts with a digit, because Claude can take a digit as an answer to a question beside the
  empty composer. The digit appears with its echo, and the letters after it are then drawn at once again;
- for text typed before the composer appeared, or before the host confirmed the Enter that emptied it. The
  confirmation comes about 250 ms and a round trip after Enter, and later while the program's output fills a slow link;
- shortly after the pointer moved;
- for a first message typed while Codex's start screen animates the empty composer. The animation ends at the first
  key, or by itself about 15 to 20 seconds after Codex starts;
- sometimes in Codex, after a long message that wrapped was deleted;
- after any other key, click, drag or scroll, and after text that the program has not shown yet. The first letters
  of the next message then wait for one echo in that pane. Messages after it are drawn from the first letter
  again. Enter, Shift+Enter, Backspace and pasting are not such keys, but a paste has to show up first.

Letters that one of Yinz's own modes or Vim's normal mode takes are not drawn, because a key such as `Ctrl+n` or Esc
comes before them. They can show for a moment only if the mode was already on when the window connected, or was
changed from elsewhere.

Yinz recognizes these composers by how they look. If an update changes that, only the first round trip of each
message comes back.

A build without this setting refuses any explicit value, `false` included. If you only want the default, leave
the line out. The value is refused in the same places as [`remote_transport`](#remote-transport), so take
the same steps before you roll back to such a build or pin it.

### Clipboard publisher

On Linux, a window's copies normally go through arboard, whose selection
ownership lives in the window process. When the window closes, arboard makes a
best-effort X11 `SAVE_TARGETS` handoff to a running clipboard manager. With
`clipboard_publisher true`, copies instead go to a separate publisher process,
which serves them until another program takes the selection or the window
closes. The option is off by default, takes a plain boolean, and is read again
on reload. It is ignored on macOS.

Enable it when the window's copies should not depend on the window process
serving every paste request:

- A paste client that stops reading cannot block other programs' pastes or the
  window. The publisher serves each transfer with its own deadline.
- Pastes from the window are read off the window thread, so a slow selection
  owner does not freeze the window. Keys, typed text and further paste gestures
  that follow a pending paste wait behind it and are sent after it, in order,
  so a paste followed by Enter submits the pasted line. Mouse reports are not
  held. A bookmark switch during the read shows a reminder to retry with
  Enter, the shortcut or the server request once the paste finishes. A paste that yields no text releases the held input with a log
  warning only.
- Copies are served only on the display and seat the window itself uses. The
  default path follows `WAYLAND_DISPLAY` rather than the window, silently
  falls back to X11 when the compositor lacks data-control, and writes to every
  Wayland seat.
- On a Wayland compositor without PRIMARY support, PRIMARY copies are reported
  as unsupported and are not sent to another selection.

The publisher does not outlive its window. Closing the window shuts it down, and
if the window process dies, the publisher sees its control socket close. Either
way it releases every selection it holds. Publisher mode makes no `SAVE_TARGETS`
handoff, so a clipboard manager keeps a copy after the window closes only if it
already took the selection itself. The one exception is an executable
replacement or rollback on Linux, where the publisher changes controller through
a lease (see [Publisher lease across replacement](#publisher-lease-across-replacement)).

The publisher is the `yinz` executable started with the internal
`--native-clipboard-publisher` argument. It is controlled only through a socket
inherited on its standard input, runs in its own session with a 256 MiB address
space limit, and connects only to the display the window itself uses:

- The window derives the display from its own connection's peer address and
  checks it against the environment captured at startup. The log records one
  `native clipboard binding` line with the backend, display or socket, seat,
  PRIMARY support and whether the publisher is on.
- On Wayland the compositor must offer `ext-data-control-v1` or
  `zwlr-data-control-v1` (version 2 or later for PRIMARY) and exactly one named
  seat. `WAYLAND_SOCKET`, several seats or no data-control protocol refuse the
  binding. GNOME's Mutter offers no data-control protocol, so a GNOME Wayland
  session always refuses it.
- On X11 the publisher owns the selection with a server timestamp, serves
  `UTF8_STRING`, `TEXT` and `text/plain;charset=utf-8`, and uses INCR for text
  larger than one core request. It does not enable BIG-REQUESTS.

A refused binding is reported as a warning in the debug log
(`$TMPDIR/yinz-<UID>/yinz-log/yinz.log`) when the window opens with the option
on or a reload turns it on. The window then copies and pastes
through the same in-process system clipboard as with `clipboard_publisher
false`, so copies still reach other programs. Offers are limited to 4 MiB. A
larger copy is refused with a log warning, and the publisher keeps serving the
previous copy, so other programs still paste the earlier text. The publisher
discards a write it has not received completely within 2 seconds and keeps its
previous offer. The window gives up on such a write at the same deadline: it
stops the publisher, so the previous offer is gone as well, and the next copy
starts a new one. The publisher serves at most 16 transfers at once,
each for at most 5 seconds. Once another program owns every selection the
publisher held, it reports idle and the window shuts it down; the next copy
starts a new one. A paste from the window first waits up to 2 seconds for the
window's own earlier copies to reach the publisher, then reads the desktop
selection for up to 3 seconds, so input typed after it can wait up to about 5
seconds. Pastes are limited to 4 MiB as well: in publisher mode, a paste of
larger text copied by another program pastes nothing and logs `the clipboard
text exceeds the paste limit` in the debug log above. With `clipboard_publisher
false`, pastes have no such limit.

#### Publisher lease across replacement

On Linux, the same publisher process can keep serving the window's offers while the
window's executable is replaced (forward) or rolled back. The handoff is bound to one
replacement operation and to #361's bound native record (see [Verified resume
inputs](#verified-resume-inputs)). A native in-place update restart runs these steps
(see [Native restart](#native-restart)): the source window prepares and releases, its
successor claims and activates, and a failed exec reclaims the lease.

1. **Prepare.** The source window closes its write gate, so new copies are held, not
   sent. It then waits until every sent copy is answered and asks the publisher for a
   `Settled` reply. The reply must come from the publisher process the window started
   or adopted. If that publisher is gone or another process answers, the step fails as
   unavailable. A publisher that owns nothing and serves no transfer has nothing to
   hand off. The publisher then creates a private 0700 `.yl-*` directory under the
   runtime temporary root with a 0600 socket `l`, and returns the lease. The lease
   records the operation, the endpoint path with the device and inode of the directory
   and socket, the publisher's pid and start time, the desktop context and the display
   server's pid and start time from `SO_PEERCRED`, a 32-byte random nonce and the grace
   period (at most 120 seconds). Preparation is refused when the display server cannot
   be named (TCP, another pid namespace) or the kernel lacks `SO_PEERPIDFD`.
2. **Probe.** The launcher runs `--native-clipboard-publisher-support` on both pinned
   images. It must print exactly `{"publisher_lease":1}`. Any other answer is refused as
   `unsupported-publisher`, and the window cancels the lease. Builds that are not
   native Linux builds exit with status 1.
3. **Record.** The lease is stored only in the bound version 4 state. The state still
   records desktop observations, but the publisher keeps the offers, so recorded text
   never sets or replays a selection. An observation too large for the record is
   recorded as indeterminate, so it never prevents a lease. The unleased version 3
   path refuses any state that carries a lease.
4. **Release.** `ReleaseForExec` names the record's original. The publisher opens a
   read-only view of the record's attempt entry and starts the single grace deadline.
   A copy held since preparation refuses the release (`newer_write`); cancelling
   delivers the held copies in order and reopens the gate. After `Released` the window
   stops its controller without shutting the publisher down, and the exec closes the
   control socket. If the source dies before sending the release, the lease is
   aborted, and the publisher releases its selections and exits as before. A source
   that lost the reply can query the lease's status through its endpoint.
5. **Claim and activate.** The replacement window binds to its own display
   connection and claims with #361's current attempt ticket and its desktop identity.
   A copy made while the claim is still provisional is held by that window, so no
   second owner starts. The publisher accepts a claim only from the same user. The
   first frame must arrive within 2 seconds and fit 64 KiB. The claim must match the
   operation and nonce (`mismatch`), the desktop (`desktop_mismatch`), and the current
   attempt (`stale`). Repeating the same ticket is refused as `busy`, while a newer
   ticket fences the older provisional claimant. `Activate` checks again that the
   attempt is current and installs the claimant as controller. The adopted controller
   supervises the publisher through a pidfd, never a reusable pid. `CloseRecovery`
   ends the lease, and the ordinary idle shutdown resumes.

When the grace deadline passes without an activation, the publisher retires as an
orphan and exits. On X11 it destroys only its window, without clearing the selection by
timestamp. On Wayland it destroys its data sources. Either way, a program that took a
selection in the meantime keeps it. If an active controller dies before
`CloseRecovery`, the lease returns to released within the original deadline, so a
rollback claimant can adopt the same publisher. Once the deadline passes while a
controller is active, only the endpoint is closed.

## Structured rendering protocol

An interactive attachment starts in ANSI mode. The server advertises negotiation
revision 1 in optional field 9 of the attachment's own `Connected` message.
A probe on a separate socket gives no authority to send an offer. On revision 1
the native client offers its frame versions, feature mask and image media. The
server sends its decision before the first full native repaint. Ordinary controls
can precede either message. Graphical startup and switching process controls in
order while waiting. A new window displays a waiting notice and accepts pane
input after applying its first repaint. A staged window promotes the destination
after applying its first repaint. While waiting, the window answers host queries
on the destination connection. A failed opening leaves the source window available.

When both peers support attachment generations, the opening `Connected` also
advertises a 16-byte generation. The viewer echoes it on its offer. The server
tags the decision and subsequent messages, and the viewer tags its ACKs and
input on that same connection. Reattaching to the same session starts a new
generation. The viewer discards messages for a different generation before
applying a frame, changing the window or answering a host query. During a
switch, the destination confirms its first repaint on its own socket. If the
destination fails, the source remains available. Peers that omit the optional
generation continue to use the existing revision-1 exchange.

The server discards a message tagged with another generation before decoding
it, whatever its kind. A previous attachment's late ACK, resize, withdrawal or
exit therefore cannot release the replacement's media, open its transfer window,
change its grid or detach it. Messages on the old connection affect only the old
attachment: its ACKs release its own media, and closing it releases the rest.
A replacement starts its own transfers from the first chunk under its own ids.

When an ANSI client switches sessions or recovers its server connection, the
host terminal may still owe a reply to the previous connection. The client waits for the
old Primary DA barrier or OSC 52 clipboard reply before sending a new query
of the same kind. A request that reaches its deadline while waiting uses the
usual timeout fallback. Host theme, color and pixel-size reports still update
the client while it waits.

When a color report crosses the first repaint, the terminal and the keyboard
share one byte stream. The client gives digits that extend a legal RGB or hex
color to the report. If the terminal sent `#abc` before repaint and then sends
`def`, typing `z` before BEL applies `#abcdef` and delivers only `z`. Typing
all of `defz` produces the same result. A digit beyond a legal hex width goes
to the pane if it arrived after repaint. For example, `#abc` followed by `d`
and BEL applies `#abc` and types `d`.

A key that interrupts a complete value ends its color digits. With `#abc`
followed by `z12` and BEL, the pane receives `z12`. An incomplete value can
resume after a key. With `#abcd` followed by those same bytes, the pane
receives `z` and the color becomes `#abcd12`. Digits can also be lost to an
unfinished RGB channel. With `rgb:1111/` followed by `z12!` and BEL, the
pane receives `z!` and the previous color stays in effect.

While the color report is open, Escape can begin the terminal's two-byte
string terminator (Escape followed by backslash). The client holds it across
idle deadlines, even after Enter. A backslash finishes the report without
sending a cancellation to the pane. A different next byte distinguishes the
Escape from a terminator. A complete arrow key or encoded Escape can therefore
be used while the report is open. Pressing Escape twice also distinguishes
the first press, which reaches the pane on its usual deadline. A lone Escape
pressed after the report ends uses that deadline as well.

If a source clipboard reply is open at handoff, the client discards bytes
that could belong to that reply until BEL or Escape followed by backslash.
This includes letters typed on the replacement, even after Enter. Enter,
Ctrl-C, spaces and complete arrow keys reach the keyboard handler while the
client continues draining the old reply. A terminal string or bracketed paste
can carry its own terminator. That terminator leaves the old query pending.
Inside a paste, the client discards bytes that fit the unfinished clipboard
field. Once clipboard data has started, pasted semicolons and question marks
reach the pane. A color or graphics probe reply that spans the replacement's
first repaint still updates that attachment.
The old reply's own terminator releases the next waiting clipboard query, and
typing after it works normally. If the terminal never sends the terminator,
ambiguous typing continues to be discarded and waiting clipboard queries can
time out.

On a legacy terminal, Alt+Shift+P can send the same bytes as the start of a
device control string (DCS). If this happens during the clipboard drain, even
a following BEL, Enter or Ctrl-C can belong to that string. The client waits
up to two seconds from the ambiguous prefix for the string terminator and
then the clipboard terminator. If both arrive, typing and clipboard queries
resume. Otherwise the client detaches, even while a frame is waiting on a
full terminal. Before restoring the terminal, it discards terminal input until
none arrives for half a second, for at most five seconds, then flushes the
terminal's input queue. The rest of the clipboard reply therefore does not
reach the shell that gets the terminal back. Keys typed during that interval
are discarded as well. The client then restores the terminal and displays a
diagnostic. The session stays available to reattach from a fresh terminal.

| Client and server | Attachment behavior |
|---|---|
| ANSI client with either server | Ordinary ANSI render messages (server tag 1), including when other clients use native frames. |
| Older boolean native client with revision-1 server | Legacy support (client tag 42) selects the v4 legacy profile with inline images, without row shifts or scroll metadata. No negotiation result is sent. False returns to ANSI. True can resume the same profile with a full repaint and the next sequence. A revision-1 offer requires a fresh attachment once the legacy profile has been used. |
| Revision-1 native client with an older or silent server | Missing advertisement on Connected or an opening timeout ends native startup with endpoint-specific recovery guidance. |
| Revision-1 native client with an unfamiliar advertised revision, including zero | Reports the received and supported revisions and stops before sending an offer. |
| Revision-1 endpoints with no common frame version | An explicit rejection lists the first eight offered versions, the count of any remaining entries, and the writable versions. An empty offer appears as `[]`. If the server cannot deliver a negotiation result, it closes that attachment. Other attachments keep their profiles. |
| Revision-1 endpoints with a common version | Client request tag 45 and server result tag 36 establish a profile. The receiver checks the selection against its offer and proof. Frames use server tag 35 and cumulative ACKs use client tag 43. |

Use `yinz attach NAME` locally or `yinz attach --remote HOST NAME` for SSH.
If the forward has no host label, substitute the host used to establish it.
The native library can consume an already-established forward through
`run_forwarded`, or prepare its own. `yinz_client::remote_sessions::prepare_remote`
takes an OpenSSH destination (an `ssh_config` alias or `user@host`), discovers the
only running session or attaches to, explicitly creates, or newly starts a named one,
and stops at the caller's deadline or cancellation token without prompting or
installing signal handlers. `run_prepared` attaches through the returned forward and
releases it, killing its ssh and removing its local socket, when that attachment ends
or fails. Each prepared attachment owns its forward apart from every other. Through either
function, a graphical window without a duration limit remembers its host name for the session
pickers once it shows the session, if the name is a valid SSH destination. Pass `None` as the
host of `run_forwarded` to opt out. The native
CLI opens remote sessions with `yinz terminal --remote HOST [NAME] [--create]`, which
prepares the forward off the window loop and shows a connecting window until it opens. A
graphical window without a duration limit opens a fresh forward to the same session
if it loses the connection after its first frame and has no live bookmark to resume.
It also carries out a request to switch to
another session on that host. A window opened through the library cannot prepare another
forward, so it refuses such a request and keeps the active attachment, as does any window
over a forward without a known host. Open a new forward to reach the other session. No forwarded
window opens a local session in place of one that its server requested. See
[Remote sessions](REMOTE_SESSIONS.md#native-window).

On Linux and macOS a graphical window can answer internal inventory requests
while it continues to accept input and render the active session. Discovery
reports progress for client-local sessions and remembered SSH aliases. A
labeled forward identifies its source by alias, and an unlabeled forward
identifies it as the current server. The server supplies its own running and
saved rows. Replacing or cancelling a search retires its results. If adding
bookmark numbers would push a snapshot over 256 KiB, that poll keeps all
rows and omits the numbers. A smaller poll can show them again. A snapshot
over 256 KiB without numbers returns an explicit inventory error for that poll. An SSH
host whose raw inventory response exceeds 4 MiB shows a size error in its row.

A graphical window of the `yinz` command can open a session on an SSH host beside the one
it shows. The second attachment has its own forward. The source keeps its input and rendering
until the window switches. A cancelled, failed or expired opening is released on another
thread, so a slow `ssh` or tunnel does not hold up the window. Windows opened through the
library cannot make such an opening.

- A plain named `SwitchSession` or `yinz action switch-session` resumes a usable
  live bookmark on the same SSH host with its own reader, forward, environment
  and transport. There is no wait for a new frame and no Esc cancellation period.
  A miss, stale connection or explicit tab or pane target uses a fresh opening.
  The host creates or restores the session if needed. Unnamed requests and
  layout or directory overrides are refused. The window switches on the first
  frame unless you cancel with Esc.
- The palette can attach to a running session, create a new session on a
  remembered SSH host or restore a saved session on the current server. It switches only
  when the palette commits the preparation. Numbered shortcuts attach only
  to running sessions.

A fresh opening on the same host uses the current connection's SSH environment
and transport. A fresh opening on another host uses the current configuration.
The window keeps those settings for the new connection.

If the source's tunnel [loses contact](REMOTE_SESSIONS.md#when-the-tunnel-goes-silent) while a
switch is opening or prepared, its notice says that typing may be lost, because the switch can
replace the source before the link returns. It takes the place of the opening notice, and
Escape goes to the pane, so it cannot cancel a `SwitchSession` until contact returns.

A session request can name a running session on this machine, on the server the window is
attached to, or on a remembered SSH host. The window attaches to that session beside the one
it shows, so a session that has ended is reported as a failure and is not started again. A
request for a saved session of the server that the window is attached to restores it on that
machine, including on older servers. A fresh preparation is pending until
the destination's first full frame arrives. The window holds that frame
without acknowledging it and pauses reading until commit. A live bookmark
is ready immediately and keeps applying and acknowledging hidden frames.
Both leave input, including Escape, with the current session. The palette
shows progress and reports failures.

The window prepares one switch at a time. It refuses an invalid name, a host it does not
remember, the session it already shows, and the server behind a forward without a valid host
label, which it cannot reach again. It also refuses a saved session of any machine but the one
it is on. A switch that the server requests during a preparation is ignored and logged.

Cancel or close the palette to release a fresh connection. A live bookmark
returns to the background on cancellation while its number is still saved,
so it continues to use its SSH connection and bandwidth. A failure, expiry
or shutdown releases the prepared connection. The deadline covers opening
and waiting for commit together, 10 seconds locally and 85 seconds over SSH.
A restored session keeps running on its machine. Losing the source drops the
switch and the palette. The window reports this after reconnecting or in the
error that ends the attempt.

A commit makes the prepared session the one on screen. The window first checks that the
session is still connected and tells it the window's current size. If that fails, the commit
is refused with the reason, the prepared session is released and the current one stays. For a
session that ended or detached the window meanwhile, the reason is `the destination closed before
the switch`. A
commit that comes before the status is ready is refused too, and the preparation goes on.
Otherwise the window answers on the current connection and shows the latest live
screen or the held first frame followed by what the session has sent since. It detaches from the previous session unless it keeps
that session as a [live bookmark](#session-bookmarks-and-switching). Input goes only to the new
session. A mouse button held across the commit is not released in the new session. If the
answer cannot be written, the window switches all the same.

The window takes over the machine with the session. Recovery, updates and the commands shown
for either name the new SSH host, and any retries reconnect there. On a session of this
machine there is no recovery, so nothing reconnects to the host that the window left.
When the window detaches, it releases the old SSH connection on another thread once
the old session has closed the attachment or after half a second. The end of the run
cuts that wait short.

An interactive window advertises session requests in every opening: a new, attached or restored
session, a forwarded one, each session that it switches or reconnects to, and the promoted
successor of an in-place update. A window opened through the library does too, and refuses a
session on an SSH host with the reason. Runs with `--headless`, `--record` or `--duration-secs` do
not advertise them. For those, and for clients of older builds, the palette lists the sessions of
the current server only and lets that server switch.

| Forwarded AttachClient fields | Values |
|---|---|
| Terminal assets | Reported size, host-terminal environment, timezone and requested tab/pane focus. `over_ssh` is true, also on the QUIC tunnel. `over_quic` says whether the window's forward is that tunnel, and is absent for a forward that Yinz did not make. |
| Source retention | True for graphical switching, false for headless capture. |
| Session requests | True for an interactive window, false for headless captures, recordings and duration-limited runs. |
| In-place update, source update, checked native layout | False. Update and bootstrap fields are empty, and no forwarded window advertises the terminal client's in-place update. Only the interactive `yinz terminal --remote` window, over the forward its own process prepared, advertises the native participant revision, source updates and `native_remote_participant` (#260); embedded forwards (`run_forwarded`), recordings, duration-limited runs and headless captures never do. Local CLI windows advertise the revision and source updates (see [Native restart](#native-restart) and [SOURCE_UPDATES.md](SOURCE_UPDATES.md#native-windows)). |
| Config, config directory, clean, layout, data directory, maximum panes, cwd, debug and other local options | Wire defaults. The destination server supplies its session settings. |

### Frame features and image media

The server selects the highest version it can write that the client can read.
Today's server writes v4. Native clients read v2, v3 and v4. Only selected
features and media can appear in a live stream. Unknown offer bits are ignored.
Each attachment has its own profile. A local shared viewer, a forwarded portable
viewer and an ANSI client can watch the same pane at once, and each receives
images in its own medium.

| Feature bit | Meaning and current production behavior |
|---|---|
| Geometry (1) | Pane bounds locate graphics and constrain clipping to the owning pane. The record lists the visible scene; see [Pane and overlay composition](#pane-and-overlay-composition). |
| Links (2) | Hyperlink table and cell references. A full repaint carries every mapping its cells use; deltas carry only new or retargeted entries. See [Unicode cells, clusters and hyperlinks](#unicode-cells-clusters-and-hyperlinks). Disabled clients receive plain cells. |
| Kitty (4), Sixel (8) | Independently selectable. Both require geometry and inline media. Kitty also follows the server's graphics setting. Every native client gets Kitty Unicode placeholder cells as blanks that keep their styles; a Kitty client receives the image they name as placements. See [Graphics composition](#graphics-composition). |
| Row shifts (16) | Move existing cells within the current grid. When a pane's whole viewport scrolls up (main or alternate screen), the writer moves the pane's rows and sends only the rows that changed. The repaint of a viewer that missed frames also moves rows; see [Full snapshots and incremental frames](#full-snapshots-and-incremental-frames). Other frames send ordinary rows instead for partial scroll regions, reverse scrolls, scrollback viewing, panes holding Sixel or Kitty images, a selection, search results, plugin highlights painted wherever they match (highlights shown only under the pointer, such as those of the default link plugin, resend just the hovered line), a command-output flash or a synchronized-output frame, and for recipients the moved rectangle does not fit or that see a floating pane, overlay pane, translucent layer, toast, context menu, command palette or permission modal over it. |
| Scroll metadata (32) | Signed lines for a pane indexed in the preceding applicable geometry. Requires v3 or later and geometry. The writer reports how far each pane's view moved through its scrollback since the previous frame, only when that frame carried the same geometry, the frame neither clears nor repaints fully, and the pane's scrollback was not reset, resized or swapped in between. The reader accepts the records only under this agreement and resolves each index before animating (see `smooth_scrolling`); unresolved indices are skipped. |
| Pane associations (64) | Requires v4 and geometry. Each association identifies a terminal and its supervisor by index in this frame’s geometry. Local graphical CLI windows offer this feature when opened without a duration limit or a recording. Missing or ambiguous associations leave the selection out of a capture. |
| Input acknowledgements (8192) | Requires v4. Record 16 tells the window how many of its inputs the server has finished with. Only a remote window with [`predictive_echo`](#predictive-echo) on asks for it. |
| Echo reports (32768) | Requires input acknowledgements. The window sends `PredictiveEcho` when it starts or stops drawing typed text early on a connection. The session takes it as off until then. The tab bar shows it in the tooltip of [the SSH mark](REMOTE_SESSIONS.md#the-ssh-mark). |
| Pointer leave (65536) | The window sends `PointerLeft` when the pointer leaves it. The session then ends that client's hover, such as a tooltip in a tab bar or a highlighted link. Drags go on. Every native window offers it. |

**Input acknowledgements.** A window that draws typed text early cannot tell from a frame that a
program ignored a key: the screen may not have changed yet. With this feature, both sides count
the `Key`, `Text` and `Paste` messages of a connection, starting at 1 on each connection. When the
newest input that the server has finished with is 250 ms old, the client's next frame carries its
count, a `u64`. Newer input starts the 250 ms again, so steady typing sends no extra frames, and a
pause sends at most one. The count covers input that a pane, an overlay or a key layer took, and
input that the server refused. The frame with the count already has the cells of everything the
program answered until then, or an earlier frame had them. A window whose frames were withheld
gets the newest count with its repaint. A program that answers after more than 250 ms draws after
its count. The reader fails a frame with a count it did not agree to.

Inline (media bit 1) carries image bytes on the connection and works across a
forward. Shared (bit 2) is an optional addition for Kitty RGBA on a proven local
attachment. A local viewer creates a private file in its canonical temporary
directory with two independent random tokens. It offers the directory, generated
basename and first token. The server checks the file under its own pinned
directory and returns the second token. Both peers validate the proof. A failed
probe selects portable output. A forwarded client always offers portable media.

Chunked (bit 4) splits portable Kitty RGBA into transfer chunks carried by
ordinary frames and paced by ACKs (see
[Pacing, budgets and cleanup](#pacing-budgets-and-cleanup)). Every revision-1
reader offers it, and the server selects it only with Kitty. It is optional
on acceptance, as Shared is. A reader accepts an agreement without it, so an
older server keeps sending inline images to a newer reader. An older reader
never offers the bit, so it is never sent chunks. Chunk, cancel and transfer
residency records appear only on attachments that agreed Chunked, and the
reader fails a frame that carries them otherwise. Portable frames never carry
a usable server path: the reader refuses a shared-file residency unless Shared
was agreed.

For an agreed shared transfer the server stages a Kitty upload of at least
256 KiB as a file when the viewer's media budget has room. A chunked viewer
without shared media receives such an upload as a chunked transfer. Smaller
uploads travel inline. For a chunked viewer they travel inline only while they
fit the frame's media allowance, which adapts to a portable viewer's link (see
[Pacing, budgets and cleanup](#pacing-budgets-and-cleanup)); the rest become transfers. Viewers with
neither shared nor chunked media receive inline bytes. The reader requires a generated image basename directly
beneath its pinned directory. It opens without following symlinks and verifies
ownership, private mode, regular-file type and exact RGBA length before copying.
A failing live read or a Kitty placement that references a missing image fails
the frame. A palette image crossing pane boundaries uses a text meter. Image
and placement identifiers are unsigned 64-bit values throughout the live scene. Row shifts apply to fully contained rectangles on incremental frames of
the same grid size. A clear, full repaint or resize starts a new baseline.
Media failure requires a new attachment and full repaint.

### Pane and overlay composition

A native frame carries the cells an ANSI client of the same tab receives. These
are the tiled, floating and overlay panes, with toasts, menus, the command
palette and the permission modal drawn over them. Translucent overlays blend the
same way. A clipped or occluded cell appears in neither output.

The geometry record lists every visible element of that scene, bottom to top:

1. Tiled panes, in pane-id order. A tiled fullscreen pane appears alone. Each
   member of a classic stack has a rect, so a collapsed member's one-row title
   has its own rect with no content rows.
2. Floating panes, in stacking order. All of them appear while the floating
   layer is shown, and only pinned ones while it is hidden. A floating
   fullscreen pane covers the others.
3. Overlay panes.
4. Screen overlays as popups, in paint order: toasts or the notification
   browser, the notification return cue, the context menu, the command palette,
   toasts over a palette that owns input, and the permission modal.

A hidden pane appears in neither the cells nor the geometry. Hidden panes
include those behind a tiled fullscreen pane, an inactive pane tab, a member
the stacked pane list does not show, and an unpinned float while its layer is
hidden.

| Flag | Meaning for viewers |
|---|---|
| `PANE_FRAMED` | The pane has a frame or title inset around its content. |
| `PANE_FOCUSED` | This client's focused pane. On a popup: the overlay takes this client's input. The palette, context menu, permission modal and notification browser do; toasts do not. |
| `PANE_FLOATING` | A floating or overlay pane, which can be moved and resized. |
| `PANE_UNDER_FLOATING` | A tiled pane while the floating layer is shown with at least one pane. Pinned floats left up while the layer is hidden do not set it. Viewers treat these panes as covered: their pointer is inert and a selection is not remapped into them. |
| `PANE_POPUP` | A screen overlay. Its insets are zero, so its border belongs to the popup rather than to the pane beneath. A sliding toast's rect covers only the columns it has revealed. |
| `PANE_SELECTABLE`, `PANE_WANTS_MOUSE`, `PANE_PLUGIN_UI` | The pane accepts focus, its program has requested mouse reporting, or it is plugin chrome without text selection. |

A change to a pane's record alone, such as a program turning mouse reporting on
without drawing, sends a frame without rows. The server refuses presses from a
window whose last frame described other panes.

Popups never own images. A Kitty placement or Sixel anchor beneath a toast or
the palette belongs to the pane under it. If no pane's content contains the
anchor, the viewer discards the Sixel chunk or removes the Kitty placement with
that image and placement ID. Replacement geometry also discards existing
placements and chunks whose anchors have lost their owner. The viewer applies
and acknowledges the rest of an otherwise valid frame. The server handles
occlusion beneath overlays. See [Graphics composition](#graphics-composition).

Popups coming and going elsewhere leave a local selection mapped. A toast or
menu painted over the selected text hides the highlight but keeps the copy. A sliding toast changes its rect every frame, so
the viewer rebuilds its scene for the length of the animation.

The frame header carries the cursor that client would see on an ANSI host. It
shows only in the client's focused pane. It is hidden where a floating pane,
toast or context menu covers it. When the palette owns input, its caret
replaces the pane cursor in its input field. The palette hides the cursor when
it has no input field, for example while busy. The permission modal hides the
cursor. A hidden cursor keeps its position and shape for when it shows again.

Each client receives its own frames. Focus flags, the cursor and the
presentation offset are per client. A context menu or palette belongs to the
client that opened it, while toasts reach every client. A viewer larger than
its tab centers it. Cells, geometry, the cursor and image anchors then share
one offset.

The tab follows the smallest attached client that views it. A window that shows
another session and keeps this one as a live bookmark does not count until it
returns, except that the display cutout of its notch mode still sets the height
of the tab bar. If nobody else views the tab, the tab keeps its size meanwhile. A
recipient is smaller than its tab only in such a window, or while a reflow is
pending or refused, for example for a stack that cannot fit. The frame clips
cells and pane rectangles to the recipient's grid
and hides the cursor until it is back inside. The pane rectangles identify
which pane owns each image anchor.

A full repaint carries the complete cells, geometry and cursor. Full repaints
follow a new attachment, a resize, a presentation change or a display clear.
Reattaching starts a fresh sequence.

### Compact shell text feasibility (#920)

Separate text scenes fit inside fixed frames. The headless
`mixed_cell_sizes` tests use the embedded font at 12 pt and 9.6 pt (80%
before zoom and display scale). At 96 PPI and zoom 1, the same 80 × 24 interior
in base cells gave these measurements after frame insets. macOS uses
72 PPI, so its cell sizes and capacities differ.

| Scale | Content pixels | Normal cell | Compact cell | Compact columns × rows | Unused right × bottom pixels |
| --- | --- | --- | --- | --- | --- |
| 1 | 640 × 480 | 8 × 20 | 6 × 16 | 106 × 30 | 4 × 0 |
| 1.25 | 800 × 600 | 10 × 25 | 8 × 20 | 100 × 30 | 0 × 0 |

The last compact cell had visible mask coverage and mapped back to itself.
The neighboring text and divider stayed fixed. Returning to scale 1 restored
the original pixels and hits. The feasibility tests use synthetic pane grids.
The section on scaled panes below describes how a pane's own grid is sent, drawn
and hit, and how viewers with less room pan across a shell sized by a smaller cell.

The `mixed_clients` tests in `yinz-server` put real clients together: a native window and
an ANSI terminal share a tab with a shell on a real PTY and a plugin that is compact by
default. They check the size each program is told, panning, clicks, copy and reset, and
a window that does not offer pane grids. They decode the frames instead of drawing them.

Keep frames, dividers and overlays in base cells. Bound effective raster
sizes to 4–512 px. Use `derive_metrics`, which rounds the M advance and
ascent plus descent plus leading to whole pixels (minimum one) before cell
adjustments. Floor each inset pixel extent by its measured cell extent,
cap each axis at 4096 and leave trailing pixels as padding. Fall back to
normal for invalid or indistinguishable text sizes, tiny panes or
unsupported image or overlay intersections. If no whole cell fits, skip
drawing and hits.

Each scene can use its own `GlyphCache` with its own shaping and raster
entries. The feasibility test translates and clips glyph masks on the CPU. The
GPU renderer has a mask and color atlas pair for each text size on screen, because
raster keys alone omit size. The pair goes away when no pane shows that size.

#### Negotiated pane grids (#924)

A graphical window can offer `PANE_GRIDS` (bit 256) with geometry on
revision 1, frame v4, after the server advertises an attachment generation.
The offer and subsequent messages echo that generation. Older peers and
headless or recording clients continue with the outer grid alone.

Record 14 carries a geometry epoch, metric revision and measured normal
and compact pixel sizes. Revision zero means the window has yet to report
measurements. Each entry corresponds to the same index in this frame's
geometry. Its opaque token identifies a pane on this attachment and stays the
same while the pane exists, whatever its size, focus or grid. Zero identifies a
screen popup or a mouse target outside panes.

Only a pane with its own grid carries cells. Every other pane has a
token-only entry with zero dimensions: the frame's cells are its content. An
entry with a grid has the dimensions, an optional cursor in the grid's own
cells, and either complete rows of WireCells with a pane cluster table and frame
link IDs or no cells. Nonzero dimensions without cells reuse the grid the window
already has in the same epoch. An entry also has these fields:

| Field | Meaning |
| --- | --- |
| Flag 1 | The grid has other cells than normal ones: compact ones, unless the tail says otherwise |
| Flag 2 | This client can choose the pane's text size |
| Flag 4 | A builtin tab, status or compact bar, whose rows the window places. Only with flag 1, and only for windows that agreed to `COMPACT_TAB_BAR` (1024) |
| Flag 8 | There are several tab groups. On every entry with a token, whether or not the tab shows a tab bar. With or without a grid, and only for windows that agreed to `TALL_TABS` (16384) |
| Header rows | Rows at the top of the pane's content (a subtitle or pane tab bar) that belong to the frame. The grid starts below them |

**Every text size.** `PANE_TEXT_SCALES` (bit 2048) needs `PANE_GRIDS`. A window with it
measures its cell at each text size and reports them all; a size it did not measure is
unavailable. So is a size whose cell is not smaller than the normal one below 100%, or not
larger above it: its panes get no grid. Record 14 then ends in a tail: the number of sizes (13), the width and
height of each size's cell as `u16`, and one byte per entry with the index of its size.
Without the bit the window reports only the compact cell, and the record has no tail and
the same bytes as before. Without it the server ignores a report of other cells and the
Smaller and Larger choices, and the window rejects a record that has the tail.

**Tall tabs.** `TALL_TABS` (bit 16384) needs `PANE_GRIDS`. With it the window can report a
top-row cutout with the columns `0..0`, which hides nothing: its rows are the tall tab bar of a
window without a notch. Flag 8 tells the window to add a row for the groups. It follows the number of
groups, not the height the bar has or whether the tab shows one. Without the bit the window keeps its normal bar.

**Pane titles.** `PANE_TITLES` (bit 4096) needs `PANE_GRIDS`. The frame's own cells always
have every title at normal size. With the bit, record 15 also has them laid out for smaller
cells, and the window draws those over the frame's, centred in the row. Titles stay with the
frame when the tab bar has normal text or when one row has no space for the size.

The record has the index of the text size, the normal and title cell sizes that the server laid
them out for, and an entry for each title: the geometry index of the pane it belongs to, its
first column, row and number of columns in the frame, its number of title cells, and its cells
with a cluster table. There are enough cells to fill the columns, and the window cuts off what
the last one has beyond them. The window draws `─` and `│` in a title as thick as the
frame's borders and in the frame's row, so that they meet. Panes and popups painted after the owner cover the title.
The server leaves out titles behind an expanded pane, also beside its column. A stack header
belongs to the stack's visible pane. A frame without the record changes no title. A record lists
every title there is; an entry without cells keeps those the window has at the same place. A
full repaint drops them all. A decoder rejects an entry outside the frame or without a pane, one
whose number of cells does not follow from the cell sizes, and cells with links.

A decoder rejects unknown flags, a tail with another number of sizes or an unknown index, a popup with either flag, and a grid whose
dimensions do not match the capacity of the pane's rectangle below its header.
Geometry is clipped to the window, so a grid sized for an unclipped rectangle is
an error.

Each axis is limited to 4096. A record can describe 4096 rectangles,
524288 cells and 1 MiB of cluster data, within a 16 MiB record limit.
The server keeps the outer frame intact and reserves 1 KiB of the 64 MiB
IPC limit for framing. Without a binding, the window suppresses mouse input
until a fresh roster arrives. A pane whose cells are missing or miss the budget
is sent token-only and permits one ACK-driven repaint.

A negotiated mouse message carries the outer event, pixel offsets,
epoch, revision and target token. Screen checks the live layout before
notifying plugins of the original outer action. Only pane delivery uses
the selected cell size. A stale event is discarded without a legacy retry.
Pixels past the last whole cell of a grid belong to the pane but to no cell. The window
sends presses and wheel steps there, but no hover. The server focuses or scrolls the pane
and reports no position to its program. A wheel step reaches a plugin without the hover
position that otherwise comes first. Older servers ignore such a press, and older windows
do not send it. A drag or release goes to the pane that holds the press, at the
row and column the pointer projects to, which can be outside the grid.

#### Scaled panes (#928)

A window can show one pane with smaller or larger text while its frame, the other panes and
every other client stay as they are. Every tiled and floating pane supports this. A plugin renders
each viewer at that viewer's own size (#925). A shell's grid is shared, so the choice
also sizes the shell for every viewer, as described under
[shared geometry and input](#shared-geometry-and-input).

**Defaults.** [`plugin_text_sizes`](PLUGINS.md#default-text-size) sets the size a
plugin's panes start with. Without an entry the builtin tab bar is compact in windows that
agreed to `COMPACT_TAB_BAR`, the other builtin bars take its size there, and other plugins
are normal. The screen matches entries by the
identity the plugin host gives the plugin, so a pane gets its default once that and the
plugin directories are
known. Shells start with normal text.

**A size is a step, not a length.** `TextScale` is an index into the fixed percentages.
The window multiplies its font size, the step, its zoom and the display scale, and only
then limits and rounds the result, so zooming keeps the proportion between panes.

**Choosing.** `PaneTextSize` (Smaller, Larger, Normal, Compact or Reset) applies to the pane the
client has focused when the server reaches the message, in order with its keys and
clicks. The server ignores it while the command palette or a permission modal has
the keyboard, and for overlay panes. The choice
is kept per attachment and pane until the pane closes, the client resets it, or
the attachment ends. Reset returns to the plugin's default. The window keeps no copy.

The server finds the next step for Smaller and Larger. It starts at the client's choice,
else the plugin's default, else normal text. It skips unavailable steps and steps whose cell
is the same as the current one.

Ctrl+Alt+Shift, or Command+Option, with minus, plus or zero sends Smaller, Larger
or Reset when the focused pane has flag 2. Without `PANE_TEXT_SCALES` minus and plus
send Compact and Normal. Otherwise the same keys zoom the window,
as they do without Alt.

**Sizing.** `Tab::sync_pane_grids` is the only place that gives a pane its own grid
or takes it away. It derives the answer in every render pass, after the pass's
layout changes. A pane has its own grid while all of these hold, and the grid of
its content rectangle otherwise:

- the client is connected to the pane's tab, or left the pane with a grid there when it
  went to another tab;
- the client agreed to pane grids, reported a cell for the text size that differs
  from its normal one, and has a known window size;
- the client chose another size than normal, or made no choice and the plugin's default
  is one;
- at least one whole cell of that size fits in the pane;
- the pane is tiled or floating, not an overlay, and its content is drawn (not suppressed,
  behind an expanded pane, in a hidden floating layer, a collapsed stack member or an
  inactive pane tab). An expanded pane hides what is beside its column too, when a width
  limit makes it narrower than the screen;
- the pane shows its own content to that client, not the guest session modal or the
  message of a pane tab that is loading;
- its content has no Kitty, placeholder or Sixel images. In a shell only images in
  view count, not those in the scrollback;
- a plugin pane is not under the display cutout of the window, where the frame's rows can
  be closer together than cells are high. This does not apply to shells. The builtin tab
  bar can be compact there if the window agreed to `COMPACT_TAB_BAR` and no compact row
  would cross the edge of the cutout's rows (`CellDensity::band_split`). It is then told
  the hidden columns and rows in compact cells;
- the window shows all of its content;
- the window's grids fit the 524288 cell budget, in pane order.

A state that ends a condition needs no reset of its own, only a render pass.
Detaching runs the same rule at once, because no later pass draws the pane for the
client. Switching tabs changes nothing: the pane keeps its grid, and the plugin
goes on drawing at that size, so the first frame after the client returns is complete.
Meanwhile the size follows the pane's layout. Whether the window shows all of the
pane is decided again on return.

For a shell this keeps only the client's own grid and its view, with the pan offset. It
does not keep the shell's size, which passes to the viewers who stay. If nobody stays,
or on return the client takes the size back, its first frame has the whole grid.

**Plugin sizes.** The tab sends `PluginInstruction::ResizeClient` when a client's grid
changes, and once with no size when it ends. The host renders each client at its own
size and labels the frame with it. The pane drops a frame with another label, which a
resize can leave in flight, and states the size again.

**Departure.** When a viewer with a scaled pane leaves, its watchers keep the visible
part of an unshared plugin's last frame at that size, because the plugin's instance leaves
too. A shared plugin is drawn again for them at the normal size.

**The frame.** The frame always has complete cells for the pane: the part of the
pane's grid that fits, without splitting a wide character, and blanks where the grid
ends first. For a shell it is the
part of the client's view around the cursor. For a plugin pane it is the top left
part. Watchers of the client see this part and cannot pan. The frame's cursor is hidden
when the pane's cursor is outside that part, and the pane's entry has the cursor in
either case. A change confined to rows or columns outside it still sends a frame.

**Drawing.** The window draws the frame without the cells a pane's own grid replaces,
then each grid from the glyph cache of its text size, in paint order. A scissor keeps a grid
inside the pane's content, below its header rows and outside every popup and pane
above it. Popups do not end a pane's grid. Remaining pixels at the right and
bottom edge are padding in the edge cells' background. The tab bar's rows (flag 4) are instead
centred in the pane's height, and in a notch band they are spaced by their own height
(`render/bar_rows.rs`). The bar's colours fill what is left around them. When a grid goes
away or changes size, or the window's normal cell or its cell at that text size changes, its
cells, highlight and cursor go with it and the frame's cells show until the next grid
arrives. Copy keeps the selected text.

When the window cannot make glyphs for a text size, or they do not have the cell it measured,
it reports the normal cell for that size. The server then sends those panes without a grid, so
drawing and input both use the frame's cells. Panes at other sizes keep their grids. The window
tries the size again when its fonts, zoom or display scale change.

**Input.** The pointer, links, local selection and copy use the cells that are
drawn: the pane's own grid inside it, the frame's cells for headers, borders and
popups. Over the tab bar the window sends the position that the drawn row has in a grid
without gaps, so the server needs no knowledge of where the rows are. A local selection
stays in the grid it started in and survives frames that do not end that grid, such as a
toast's. When the grid ends, the text selected in it stays available to Copy until a new
selection, Escape, typing, paste or session switch, as in a normal pane. The highlight
does not return with the next grid.

#### Shared geometry and input

One viewer's text size can make a shell's grid larger or smaller than the pane. Every
viewer shares that grid, and each sees its own part of it.

- **Resize ownership (#922).** A terminal pane keeps its frame and sizes its
  emulator grid, PTY grid and PTY pixels together from one viewer's scaled
  cell. In the 96 PPI example at 1×, a compact left pane has a 106 × 30 shell
  and 636 × 480 PTY pixels, and its neighbor does not change. The size follows
  the frame and the owner's measurements.
  - A request counts while its viewer is attached, interactive and viewing the
    pane's tab, has negotiated `PANE_GRIDS`, and has measured a cell for the size
    it chose that differs from its normal one. The earliest such request owns the size
    and keeps it, also when its viewer steps to another size. A shell has ordinary sizing
    while it is an overlay. Focus, repeated requests and other viewers' pixel reports cannot
    take it.
  - With larger text the shell has fewer cells than the pane, for every viewer. The rest
    of the pane is blank, and a press there is not sent to the program.
  - When the owner resets, detaches, withdraws or changes tabs, the earliest
    remaining request takes over, otherwise ordinary sizing returns. A detached
    viewer's requests are forgotten. The last size stays while nobody views
    the tab. Each server instruction gives the process one final size.
  - Every viewer gets the same output, cropped to its own view along with its
    images. The server answers CSI 14t and 16t for such a pane itself, from its PTY pixels.
  - Widening the window by one base column still sends `TerminalResize`. The
    server reflows the tab using per-axis minima across its interactive viewers.
- **Pan and cursor (#923).** The shared grid is rendered once and cropped for each
  recipient: ANSI clients, Yinz inside Kitty and native windows with different
  text sizes.
  - Each attachment has one view of each shell. Its offset stays between zero and
    `max(0, logical - visible)` on each axis, also after a resize.
  - The view follows the cursor by default, moving no further than it must.
    `PanPane "Left"`, `"Right"`, `"Up"` or `"Down"` moves it by half a view and
    holds it there. `FollowPaneCursor` returns it to the cursor. A cursor outside
    the view is hidden.
  - A search or a jump to a prompt moves the shared scrollback, so every view that is
    not held moves to the match or prompt as well. It stays there while the shell is
    scrolled, and on the live screen until the shell prints. Typing, or
    `FollowPaneCursor` for that viewer alone, returns it to the cursor. A held view
    stays where it is.
  - `m` in Scroll and Search modes selects the command at the top of the view of
    the client that pressed it, not at the top of the shared grid.
  - In Scroll and Search modes `,` and `.` pan left and right, `;` and `'` pan up
    and down, and `v` follows the cursor. The keys act on the focused shell and do
    nothing where the whole grid is in view.
  - A pan repaints the pane for that viewer alone. It needs no output from the
    program and leaves the scrollback, the PTY size and other viewers unchanged.
  - A view lasts across tab switches and ends with the attachment or the pane. It
    is not saved.
  - A viewer whose frame or own grid is larger than the shared one sees blanks at
    the right and bottom.
  - A wide character cut by the edge of the view shows as a blank. Images are cut
    at the same cell.
  - A shell in an overlay has ordinary sizing, so its whole grid is in view and the pan keys
    do nothing.
- **Input (#923).** Overlays have first refusal. The pointer's cell in the view plus
  the view's offset is the cell in the shared grid, for mouse reports, selection,
  copy, links and the context menu. In the 96 PPI example at 1×, an 80 × 24 view of
  106 × 30 panned to column 26, row 6 hides a cursor at (0, 0). Local (79, 23)
  reaches (105, 29), zero based. A click at the exclusive right edge has no cell.
  A press on blanks beside the shared grid does nothing. A drag that began on a
  cell and is released there ends on the last cell. So does a selection: it never takes
  rows that are scrolled out of sight. Copying a wide character that
  the edge cuts takes all of it.

### Graphics composition

Kitty placements and Sixel slices follow the scene the client sees. When a pane
moves or resizes, its images arrive at the new anchors and the old ones are
taken down. A hidden pane's placements are retired and come back when it shows
again. Its Sixel cells are painted over by whatever covers them. The server
crops each chunk to the recipient's view of its source pane using the cell
size that produced the chunk. It omits empty crops and anchors outside the
recipient's grid. Anchors share the client's presentation offset. The viewer
uses its own cell size for the final crop to the visible pane rectangle.

Floating panes, overlay panes and translucent layers cut the images beneath
them, as they do for ANSI hosts. Native frames also cut images under every
popup the recipient sees: toasts, the notification browser and return cue, the
context menu, the command palette and the permission modal. Each client is cut
only by its own popups, so a menu or palette hides images for the client that
opened it alone. The palette's quota image is cut only by popups painted above
it, such as a toast over a palette or the permission modal. The cut uses the
cell size the quota image was drawn with.

A pane does not have to render for its Kitty placements to follow a popup.
Each viewer keeps the placements of every visible pane as it last rendered
them. When the viewer's popups appear, move or go away, the writer re-cuts the
panes that did not render and sends only the fragments that changed. It never
retransmits pixels for this. A Sixel the frame does not re-send is cut by the
client: every cell a frame writes, including a popup's, erases the Sixel pixels
under it.

ANSI Kitty and Sixel hosts keep their existing behaviour. Images are cut by
floating and overlay panes but not by toasts or menus. An image re-sent while a
toast or menu is up can draw over it, as before.

Kitty animation is client-driven. Making a frame current (`a=a,c=N`) or
retransmitting an image replaces its raster: the viewer gets the new pixels and
the stale placement is taken down. Playback commands such as `s=3` change
nothing, because the server has no playback clock. Unicode placeholder
placements resolve from the pane's viewport. Scrolled into the scrollback they
stop drawing, and they return when the view scrolls back. An explicit placement
follows its line.

A new attachment, a reattach or any frame that clears rebuilds every visible
image from the server's state. When an attachment's first pass also repaints it
for itself, each image is still sent once.

Composition does not depend on how an image's pixels arrive. A local viewer
that receives a large upload as a shared file and a portable viewer that
receives it in transfer chunks see the same placements. Both follow the
same moves, resizes and scrolls and apply the same clipping to the pane.
Both retire the placement while its pane is hidden and drop the image when it
is deleted. A new
shared attachment gets its own staged file, because the server removes each
file once its viewer has consumed it.

Sixel stays inline, with no residency or acknowledgement. Every render of a
pane's rows re-sends the visible Sixel slices for those rows. Text written over
a Sixel erases the covered pixels on the server. A re-sent slice shows those
pixels as the image's background: transparent when the image asked for one
(`P2=1`), otherwise the background colour. For an oversized Sixel, every
slice uses the same top-left crop of the source image. The crop is at most
10,000 pixels on either axis, with height further limited to fit 100 MiB of
RGBA pixels at the cropped width.

Images at z-index 0 and above draw above text, as in Kitty. They cover the
frame cursor in the cells they occupy. The cursor itself is still hidden under
floating panes, toasts and menus.

Limitation: one session-wide cell size scales every recipient's images. Kitty
fitted rasters, Sixel pixel sizes and placement offsets use the cell size the
most recent client reported. Each client's own cell size is still tracked for
plugins and pty geometry. A native window with a different font or DPI draws
images at that session size, so a cell-fitted image under- or overfills its
cells. It is always clipped to its owning pane. Like Zellij, the server keeps
one cell size, and per-recipient scaling would need the source cell size on the
wire.

### Full snapshots and incremental frames

Every native frame is either a baseline or a delta. A baseline (full repaint or
clear) resets the viewer's cells, clusters and graphics; a full repaint also
resets its hyperlink table. It carries every visible row, the margins of a
centered view and, with links, every mapping its cells use, so it never depends
on what the viewer showed before. A baseline never carries row shifts or scroll
records. The server sends one:

- on a new attachment, including after a reattach or a revision-1 profile
  change;
- when the recipient's terminal size or presentation (tab size, centering
  offset or margin colour) changes;
- when the recipient's display is cleared, such as for an explicit client
  repaint or a layout change that clears the tab. A clear that is not part of a
  whole-tab repaint requests a targeted repaint of that client in the same pass,
  so the clearing frame still carries every visible row.

A delta changes only the rows it carries, after applying its row shifts. Each
recipient's shifts are decided on its own from the same composed rows: a shift is
translated by that recipient's centering offset, and dropped for that recipient
when it would not fit its grid, when anything cut into the moved rectangle, or
when one of its toasts, its context menu, an input overlay or any other popup in
its geometry covers it. Toast, menu and popup rectangles are compared with the
shift before the offset, in the session coordinates they share. A dropped shift falls back to sending every row of the
pane. Simultaneous native clients of different sizes and offsets, cropped
recipients, recipients that did not agree to shifts, and ANSI clients therefore
watch the same scroll independently. ANSI output does not change: ANSI clients
always receive every row.

Every frame sent to an attachment reaches it in order through its bounded writer
queue, so a shift always applies to the cells the previous frame left. Sent frames
are never coalesced; a future coalescing writer must fold shifts into the merged
frame or send a full repaint. A viewer whose window is full is skipped instead
(see [Pacing, budgets and cleanup](#pacing-budgets-and-cleanup)): the server
drops that viewer's part of the pass before it is encoded and keeps no delta to
merge. The viewer's state, including its links and images, goes on describing the
last frame it was sent. It then recovers with one targeted repaint, or with a
baseline if a skipped frame cleared or resized the display. The server keeps a
copy of the cells each viewer was sent, and this repaint leaves out the rows the
viewer already shows. If a pane scrolled up meanwhile, the server finds how far by
looking for its rows further down in that copy, and the repaint moves them with a
row shift. This needs the row shift agreement, and a pane without a Sixel. Unlike
other shifts, one of these may pass under a popup or a floating pane, because the
repaint writes again whatever it displaced. It is used only if it saves cells.

The copy also records which parts of which Sixels show over each cell, in the order
they were drawn. A Sixel that did not change is left out, except the slices in the
rows this repaint writes. If any Sixel of a pane appeared, moved, was cut or went
away, all of the pane's rows and Sixels are sent, because the viewer keeps a Sixel
until the cells under it are written, and draws it at its own cell size. Any other
targeted repaint carries every row and writes them after the pass's shifts, so they
overwrite the moved cells.

Watchers receive ANSI output. When a watcher replays a render the followed client
already consumed, a render that moved rows is replayed as every row, because the
watcher never saw the shift; the same holds for the followed client's replay
state preserved across another client's targeted repaint. Pane frames and
boundaries that a recovery draws differently for the followed client reach its
watchers with the next pass of its tab. A recording replays
its frames, shifts and scroll records included, through the same reader, so a
replayed capture reconstructs what the live viewer showed.

### Unicode cells, clusters and hyperlinks

The server's grid emulates one code point per cell, as Zellij does with grapheme
mode (DECSET 2027) off. A combining mark, zero-width joiner, variation selector
or other zero-width code point from U+0300 on (and the soft hyphen) is attached
to the cell before it. A cell keeps at most 32 code points, and later marks are
dropped. A mark with no cell before it on the row is dropped. Kitty placeholder
diacritics stay image coordinates and never attach to a placeholder cell. Native
frames send placeholder cells as blanks with their styles and spend no cluster
entry on them. ANSI hosts that support Kitty still receive them. Code
points with their own width, such as skin-tone modifiers, regional indicators
and the person after a joiner, keep cells of their own. Cell widths, wrapping,
erasing, insertion, deletion and reflow therefore behave exactly as before.

Attached text is kept in a per-screen-thread table. Identical texts share an
entry, entries are reference counted and freed IDs are reused. IDs are 23 bits,
as in Zellij, and the table holds at most 32 MiB. When it is full, new marks are
dropped and a warning is logged once. Copying a selection, screen dumps, pane
contents (plain and with ANSI) and session migration include attached text.
Migration stores the text, not table IDs, in an optional field. The snapshot
format version does not change. Older snapshots restore without marks, and an
older server that receives a newer snapshot ignores the marks. Search and
highlight rules match base characters only. Search also drops the code points
the grid would attach (zero width from U+0300 on, and the soft hyphen) from
the typed or pasted search text, so a copied selection finds the text it was
copied from, and `cafe` and `cafe` + U+0301 find the same cells. A search
text made only of such code points matches nothing.

Frames group the cells of one grapheme cluster when serialized. A group is the
run that Unicode's grapheme rules join, of at most 32 cells or 255 columns. It
is split where the effective style changes, including a selection or highlight
edge. In a native frame a cell whose text has more than one code point carries a
cluster ID from that frame's cluster record. Each group member after the first
has `ATTR_GROUP_CONTINUE`; wide continuation cells never set it. The per-frame
record holds entries of at most 4 KiB and at most 1 MiB in total. Past either
limit a cell carries only its first code point, and the frame stays valid. A
narrow cell's VS16 is dropped so the glyph keeps its one column. Built-in UI
text (pane tabs, notifications, modals) gets the same clusters as pane content,
because a width-0 entry in a composed chunk joins the glyph before it.

ANSI clients receive the same units. Text whose widths all agree, including a
letter with combining marks, is written as is. A group, or a cell whose width
a host could draw differently, is written as an erase of its columns (`ECH`),
its text, then an absolute cursor position (`CUP`) after its last column. So
does every piece of a cluster that a style, selection or group-size edge
splits, because a terminal that joins graphemes draws those pieces as one
glyph. Later cells stay on their columns with or without mode 2027, and
centered clients translate the `CUP` like every other cursor move. A cropped
client, watcher or native viewer never receives part of a unit. The visible
columns where a cluster or wide character does not fit are blanked with its
background, without its link or other attributes.

Each native viewer has a table of at most 255 hyperlink IDs. A link's identity
is the program's explicit OSC 8 `id=` together with its URI, or the URI alone
when the program gave no ID. Two explicit IDs for one URI are distinct links;
detected URLs are keyed by URI. A URI longer than 65535 bytes is sent as a plain
cell. The full mapping works as follows:

- A full repaint clears the receiver's table together with its cells, and the
  frame carries an entry for every ID its cells use.
- A delta carries only IDs allocated or retargeted in that frame. The receiver
  merges them into its table.
- The server shadows the ID shown in every viewport cell. Before assigning IDs
  for a frame it releases every cell the frame writes, including edge blanks.
  When the table is full, it retargets only an ID that no shadowed cell shows and
  that no row emitted earlier in the same frame uses. With none free, the cell
  is sent without a link.

- A frame's row shifts move the shadow with the cells, before the frame's written
  cells are released, so a moved cell keeps its ID pinned and reclamation never
  retargets an ID a visible moved cell shows. Cluster texts move with their cells
  on the viewer.

### Pacing, budgets and cleanup

Native frames are paced by the viewer's ACKs. A native viewer is behind while it
has 4 unacknowledged frames, or as many unacknowledged frame bytes as its byte
limit allows. Bytes are counted as encoded, including inline and chunked media
but not shared files. Both limits are checked before a frame is built, so the
frame that crosses the byte limit is still sent, and with nothing outstanding one
frame of any size may go. The window applies to revision-1 and legacy viewers
alike.

The byte limit is what the viewer acknowledges in 200 ms, from 32 KiB to 256 KiB.
It starts at 32 KiB. Each ACK that covers a recorded frame sets it from the newest
frame it covers: the bytes outstanding once that frame was sent, scaled from the
time its ACK took to 200 ms. The server keeps no other history. An ACK that covers
no recorded frame leaves the limit alone. A frame skipped for a viewer behind the
others is not sent or recorded, so it does not count towards the limit.

- **200 ms** bounds how long new content, such as the prompt after a Ctrl-C, waits
  behind output already sent. A target of 100 ms is too short: over a 100 ms link
  the limit would not grow.
- **32 KiB** is the limit on a slow link, whose ACKs take longer than 200 ms. A
  larger fixed limit queues more output there: without compression, 256 KiB doubled
  the wait after a Ctrl-C at 80x24.
- **256 KiB** is the size from which an image is never sent inline. A frame that
  carries the whole of such an image fills the window by itself. One with a smaller
  image, or with one chunk for a slow link, may leave room for text.
- **4 frames** bounds small updates, and limits a 100 ms link to about 40 updates
  a second.

If the link suddenly slows, at most one window, or one larger frame, is already on
its way before an ACK corrects the limit.

No limit helps while one repaint is itself slow to send. A full repaint takes 20
bytes a cell, which is 0.6 s at 80x24, 1.1 s at 100x30 and 3.7 s at 200x50 over
512 kbit/s. Remote sessions therefore also
[compress their SSH forward](REMOTE_SESSIONS.md#compression).

Measured for #943 through a remote session's own forward. "Before" is a fixed 32 KiB
limit without compression. Ctrl-C to prompt interrupts `yes` on the `Rtt150`
[slow link](REMOTE_SESSIONS.md#slow-links), at 150 ms, 1% loss and 512 kbit/s; it is
the median of five presses, with the slowest in parentheses. Repaint rates are for
full-screen random colored text at 100x30, one run each, over 1 Gbit/s without loss:

| Measurement | Before | After |
|---|---|---|
| Ctrl-C to prompt, 100x30 | 2080 ms (3227) | 291 ms (402) |
| Ctrl-C to prompt, 200x50 | 5543 ms (6913) | 260 ms (315) |
| Repaints a second, 40 ms round trip | 22.6 | 72.8 |
| Repaints a second, 100 ms round trip | 9.0 | 36.2 |
| Repaints a second, no added delay | 90.6 | 90.4 |
| Repaints a second, local socket (median of 3) | 90.6 | 90.4 |

Compression does not replace the window. In a prototype with compression and no
window, the prompt took 6 s to appear during repaints of random colored text.

Every client is also paced by its writer, which has a bounded send queue of 5000
messages and 64 MiB of render allocations. A client with a queued frame is
behind. ANSI clients send no ACKs and are paced by the writer alone.

The screen defers rendering a tab only while every recipient is behind. Deferred
output is not queued: the ACK that reopens a window, or the writer that drains,
resumes rendering with one frame of the current content. Stale, duplicate and
future ACKs reopen nothing. Withdrawing, sealing or detaching ends the
viewer's window with its stream. ACKs keep this effect while a session migrates
to another server.

A native viewer with a full window beside healthy ones is not waited for, and is
sent nothing past its window. Each pass is compared with what it was last sent,
and if anything differs the viewer is marked out of date. The ACK that reopens
its window, also by raising its byte limit, then brings one repaint of what its
tab shows now. The repaint is composed for that viewer alone: the others get no
frame for it, even with a toast or a translucent overlay on screen, and still get
what they are owed. A viewer that missed nothing gets no repaint. The repaint
moves rows that scrolled and carries only those that differ from what the viewer
shows. After small changes, including a few scrolled lines, it therefore leaves
the window open and the viewer returns to ordinary deltas. One that clears the
display, replaces most of a pane or carries a changed Sixel can still fill the
window by itself. So can one for a pane that scrolls down, or that scrolls with a
Sixel on screen, for which ordinary deltas also carry every row. Skipped frames
lose no controls. A bell rings once with the repaint, which also carries the
current title and directory. Clipboard writes and desktop notifications are
separate messages and are sent while the viewer is held. A window answers a desktop
notification only by asking for attention while it has no focus, also for a live
bookmark that it does not show. The text of the visible session's notifications reaches
it in frames, as the [toast](NOTIFICATIONS.md) the session shows.

A portable viewer, which agreed chunked media and has no shared directory, also has
a media allowance: the inline images and chunk bytes one frame may carry. It is what
the viewer acknowledges in 500 ms, from 16 KiB to 2 MiB, and starts at 256 KiB for
each attachment. An ACK that covers frames with media sets it from the newest of
them, by the frame window's rule: the bytes outstanding once that frame was sent,
scaled from the time its ACK took to 500 ms. An ACK within 500 ms never lowers it,
because the ACK time of a small frame is mostly round trip. Frames without media,
and stale, duplicate and future ACKs, leave it alone. A viewer with a shared
directory keeps a fixed 8 MiB, also when a file write fails and the image travels as
a transfer. Viewers without chunked media have no allowance: their inline images
travel whole. Sixel output does not count towards it.

- **500 ms** bounds how long text waits behind an image frame once the link has been
  measured.
- **16 KiB** is the allowance on a link slower than about 32 KB/s, or with a round
  trip over 500 ms.
- **2 MiB** is as low as the ceiling can be while two images of 1 MiB, redrawn
  together, still fit in one frame. Images that are new in a frame share its allowance
  in a fixed order, so with 1 MiB the second would never appear while the redraws
  outpace the ACKs. A higher ceiling lengthens the wait described below.

Measured for #945 through a remote session's own forward, on the `Rtt150`
[slow link](REMOTE_SESSIONS.md#slow-links), one run: while a 2 MiB image of random
pixels loaded, 12 typed keys appeared after 583 to 715 ms, with a median of 588 ms.
The prompt after the command that showed the image took 4.7 s, behind the first
256 KiB chunk. With a fixed 8 MiB the whole image would be one frame, which is about
33 s at this rate.

The limits of this rule, with figures from a simulation of the link rather than
measurements unless stated:

- An image that compresses well makes a slow link look fast, because the allowance
  counts bytes before SSH compresses them. One following image that does not compress
  can then hold back text for one frame of up to 2 MiB. At 512 kbit/s that is about
  33 s, against 131 s with the earlier fixed 8 MiB. The ACK of that frame corrects
  the allowance. The wait can recur with each such pair of images.
- An image over 2 MiB, or images that total more in one frame, always load in several
  frames. On a long-distance link they, or those past the first 2 MiB, do not change
  while they are redrawn faster than that. Static ones take longer: 100 MiB at
  1 Gbit/s and a 150 ms round trip takes 8.6 s, against 2.7 s with a fixed 8 MiB.
- Images that together take more than about 500 ms to send do not change while they are
  redrawn faster than they load, for example 1 MiB at 10 Mbit/s or 196 KiB at
  512 kbit/s. The last version that arrived whole stays in view, or the position stays
  blank if none did. The latest version appears once the redraws pause.
- Static images load more slowly on slow links, because each chunk waits for an ACK:
  2 MiB at 512 kbit/s takes 45 s, against 33 s in one frame.
- An image redrawn beside one that takes several frames to load can stand still until
  that one is complete, unless it fits in half of the allowance.
- With a round trip over 500 ms the allowance always ends at 16 KiB, and 7 MiB at
  1 Gbit/s and 600 ms takes 263 s. Just below 500 ms it grows slowly.

Shared and chunked media are paced by ACKs. Every negotiated viewer has its own
media budget: at most 32 retained entries and 128 MiB, including any withdrawn
or sealed prefix that viewer still holds. Staging reserves from the budget
before creating a file or copying a transfer buffer. A refused reservation
creates neither. Budgets are not shared, so a stalled viewer can never delay
another viewer's images. Any image up to the 100 MiB shared limit fits a
viewer with nothing outstanding.

When the budget is exhausted, the image is deferred. That frame omits the
image's residency and placement and takes down any placement that showed
another image at the same position. Cells, links, cursor, geometry, sideband
and deletes are still delivered in order. The server logs one warning per
overload episode, which ends when the viewer's budget has drained. When the viewer's next ACK releases media, the screen
re-renders the deferred panes and the image arrives as a shared file or
transfer. A transfer abandoned before its first chunk returns its share at
once, and the next ACK re-renders the deferred panes as if it had released
media. A budget refusal never falls back to inline bytes. An image above
the 100 MiB shared limit is dropped with a warning. A chunked viewer whose
file write fails receives a transfer instead. Inline fallback remains only for
viewers with neither shared nor chunked media, images below 256 KiB and a
failed file write without chunked media.

A chunked transfer holds one lease for its whole image. One frame carries at
most the viewer's current media allowance, counting inline residencies and chunk
bytes, so a 100 MiB image takes at least 50 frames on a portable viewer. A
transfer that spans frames sends new chunk bytes only after the viewer ACKs the
last frame that carried chunks, or that ran out of allowance for them. At most one
such frame is unacknowledged. Throughput for those transfers is therefore one
allowance, at most 2 MiB, per round trip.

A portable viewer's transfers that wait from earlier frames are served first, the
oldest first, whichever panes they are in. An image redrawn faster than it loads is
a new transfer each time, so it cannot keep a still image in another pane from
loading. A newer image goes ahead of older ones only if the whole of it fits while
half of the allowance is left for them. Otherwise it gets what they leave.

A transfer that fits what remains of the frame's allowance is sent whole in
that frame without waiting, as long as whole transfers in unacknowledged frames
stay within one more current allowance. A replacement that fits therefore
arrives in the frame that deletes the image it replaces, without a blank gap. A
frame with a whole transfer of 256 KiB or more also fills the frame window. A
program that redraws such an image faster than the round trip has its replacements
shown one per round trip, and the viewer sees only the latest, with or without
healthier viewers of its tab. Each lease counts against the viewer's budget until its frame's ACK.
Unacknowledged chunk bytes never exceed twice the largest allowance, well below the writer's
64 MiB limit. A placement whose transfer
is incomplete is withheld like a deferred one, without a warning, and the ACK
that opens the window re-renders its pane. The frame that
carries the last chunk also carries the residency and placement. The server
keeps its copy of the pixels until the last chunk, then only the lease, which
accounts for the client's assembly.

When a larger image replaces one in the same pane at the same position, with the same
displayed size and stacking order, the old picture stays until that frame, which also
deletes it. That holds whether the program transmits the image again or places another
in the frame that removes the old one, and through any further replacements meanwhile.
The position is empty while the new image loads if the program first shows a frame
without either, if the new image has another place or size, or if the viewer's frame
clears.

A viewer that never ACKs, whether or not it still reads, receives no more frames
once its window is full. Frames therefore neither take it to the writer limit nor
stage more media for it, and it keeps what it holds until it resumes or closes.
Other viewers of its tab stay current. When every viewer of a tab is behind,
including a sole viewer that stops reading or ACKing, the screen defers rendering
that tab. Messages outside the window, such as clipboard writes and
notifications, still count towards the writer limit. No ACK deadline applies
outside a sealed drain, so a viewer must ACK every frame it applies.

The server classifies each ACK before the screen sees it. A future ACK, above
the last written frame or the sealed high mark, is rejected and releases
nothing. Duplicate and stale ACKs are accepted and release nothing more. An
ACK carrying another attachment's generation is ignored, so a reused client
number never releases the current attachment's files.

Staged files are unlinked when their consuming frame is ACKed, and otherwise
when the viewer detaches, its peer disappears, a write to it fails, it
withdraws and then ACKs or closes, its sealed drain is abandoned, or the
session exits. Each file returns its share of the budget only after it is
unlinked. Transfer leases are released on the same occasions. Turning Kitty
support off for a viewer, or a frame that clears its images, also abandons its
pending transfers.

An attach that leaves a tab's size and pane-frame style unchanged does not
clear the displays of its existing viewers, so their retained images and
in-flight transfers continue. A frame that clears starts a new baseline and
sends the visible images again. Resizes and changes to the layout or pane-frame
style produce such frames. An attach can cause them too: a smaller arriving
client shrinks the tab it joins, and an arriving client whose configuration
sets another pane-frame style applies it to every tab.

Limitations: a crash, `SIGKILL` or panic exit can leave `yinz-native-image-*`
files in the temporary directory. Budgets are per viewer, so the total grows
with the number of attached shared or chunked viewers. For a peer without
chunked media, a frame carrying more than 64 MiB of sub-threshold inline images
still ends native output as described below.

`yinz_runtime::native_media::MediaBudget` reserves `MediaLease`s, and each
lease returns its entry and bytes when dropped
(`NativeRenderState::media_budget`).

### Sequence, withdrawal and oversized frames

Frames belong to one attachment and arrive in order, beginning with a full
repaint. The viewer ACKs a sequence only after successfully applying every
covered frame and copying all data needed later. For a residency copied in
frame R, ACK(R) or a later contiguous ACK releases the staging file, even if the
GPU draws later. ACK of an earlier frame, receipt, socket write, queueing,
recording and header decoding alone are insufficient.

A chunked transfer staged in frame T takes its wire id when its first chunk is
emitted, so first chunks carry strictly increasing ids within an attachment.
Ids need not be contiguous. A transfer abandoned before its first chunk (it is
replaced, hidden, cleared, cancelled, withdrawn or sealed) leaves no record and
returns its lease at once. A started transfer is completed in frame C, which
carries the last chunk followed by its `Transfer` residency, or abandoned by a
`TransferCancel` naming its id, or by a frame that clears. Its lease is released
by ACK(C), or by the ACK of the cancelling or clearing frame. ACK(T) alone
releases nothing.

The reader validates every transfer before allocating. A new id must exceed
every id started on the attachment and begin at offset 0, with a total of at
most 100 MiB. At most 32 transfers may be incomplete, with at most 128 MiB of
declared totals. Each chunk continues at exactly the received length and stays
within its total. A cancel names an incomplete transfer. A `Transfer` residency
names a transfer completed in the same frame whose length matches the RGBA
dimensions. A transfer completed but not consumed by its frame, or any
violation, fails the live frame. Incomplete transfers are discarded at the
start of a frame that clears or fully repaints, and on a new attachment, so a
late or reused id cannot complete.

Duplicate frames have no repeated side effects. Duplicate and stale ACKs are
idempotent. Future ACKs cannot release files. A missing predecessor or failed
consuming frame ends the stream at the last successfully applied sequence.
Reattach for a fresh full repaint. ACKs never cross attachments. Chunk records
carry no attachment generation of their own: their envelopes are generation
tagged, and both peers keep transfer state per attachment.

A revision-1 withdrawal stops production at the screen transition. The ordered
Withdrawn result names the last emitted sequence H. The client can apply and ACK
the in-flight prefix through H or close and abandon it. The server retains that
prefix's media until application is acknowledged or the connection closes.
Started transfers that have not completed are retained at H; unstarted ones are
released at the withdrawal.
A different native profile requires a fresh attachment. A duplicate offer
cannot reset the stream.

An individual frame allocation above the writer's 64 MiB limit, or an encoded
protobuf envelope above the 64 MiB IPC limit, ends native output to that viewer.
The writer delivers the preceding writable FIFO prefix, then an ordered error
and write-side EOF. The read half remains available for cumulative ACKs and
client exit. A pre-write envelope refusal can shorten an already sealed prefix.
An actual partial-write or socket failure abandons the broken stream. A drain
with no socket-write or advancing ACK progress for 30 seconds is abandoned.
Local socket progress can include bytes buffered by a forward. Only the
receiver's application ACK releases media during an orderly drain. Other
viewers continue receiving output. Chunked media keeps every frame far below
these limits. A frame can still exceed them through cells alone, such as an
explicit-margin presentation for a very large terminal, or through Sixel, which
stays inline as a cropped visible slice. Peers without chunked media remain
subject to them for large inline images.

## Diagnostics

Native windows log configuration fallbacks to the client log
(`$TMPDIR/yinz-<UID>/yinz-log/yinz.log`), including the opacity warning when the
window must stay opaque and the `terminal blur` warnings when the backend cannot
blur or the window is opaque; see the opacity and blur sections above.

The hidden `--headless` option exercises the same session and structured frame
path without opening a window. `--rows`, `--cols`, and `--duration-secs` bound a
capture. `--record PATH` also works with graphical windows. Both modes open the
recording for replacement after applying the first repaint. A local graphical
window checks the recording destination before opening the session. To record
to a named pipe, start its reader before the first repaint. If the pipe has no
reader at that point, the capture exits with an error naming the pipe. A duration
limit, normal detach or host-initiated disconnect before the first repaint
produces a nonzero exit and names the untouched recording path. The message
identifies a host-initiated disconnect. A graphical `yinz terminal --remote`
window without a duration limit reconnects to the same session if its forward drops
after the first frame and no live bookmark remains. Captures with `--headless` or
`--duration-secs` end on loss. An explicit disconnect from the server after the
first repaint ends the capture successfully. An interactive window switches
to another connected session or closes if none remains. To reopen the window, run
`yinz terminal --remote HOST -- SESSION`. If a disconnect is reported as an
error before the first repaint, the diagnostic includes a command to reattach.
See [Remote sessions](REMOTE_SESSIONS.md#native-window).
A headless session switch ends the capture with a nonzero exit and reports the
source, requested destination and last applied frame, or that the switch
preceded the first repaint.

During shutdown, a headless recorder may save a frame but fail to acknowledge
it. It waits up to one second for the session to exit, within any remaining
capture time. A normal exit still succeeds. If the recorder skips any later
frames while waiting, it warns once on stderr with the recording path and
last saved frame number. Replay ends at that frame.

```sh
yinz terminal demo --create --headless --duration-secs 5 --record demo.frames
```

To check pane associations in a live session, open a local graphical window with
`yinz terminal SESSION` and omit both `--duration-secs` and `--record`.

A recording contains repeated little-endian u32 frame lengths followed by frame
bytes. Decode each frame with `yinz_types::structured_render::decode`. Inline
and chunked images are replayable from the recording: a capture contains the
chunk, cancel and transfer residency records, and replay assembles them with
the reader's rules, reporting and skipping what a live reader would refuse. A
raw capture of shared media records its temporary pathname. The referenced file can disappear after its consuming
frame is acknowledged or its attachment closes.

Windows, remote web attachment, tray/background services, desktop session/inbox
panels, and application registration are outside this first port.

## Upstream source

The rendering, font, input, frame codec, and graphics-consumer code is adapted
from the Zellij checkout at commit
`c8585459c37186fae1321727ad8dd4c96480ef41`. The upstream MIT license and individual
font licenses are retained under `yinz-native-terminal/`. Session startup,
configuration integration, and structured frame production use Yinz's existing
crate boundaries and IPC transport.

### Private graphical capture

Every interactive opening of an update-enabled CLI window is an update participant: a
local window's, and a `yinz terminal --remote` window's over the SSH forward its own
process prepared (#260). Its first opening, every switch, every recovery of a lost
forward, a native restart's failure reconnect and a successor's fallback attachment
advertise the native participant revision (`native_participant`); a remote window's
also advertise `native_remote_participant`. Embedded forwards, provisional, headless,
recording and duration-limited openings never do. A participant answers update
requests, and a restart captures it. A remote window's record also names its SSH host
and the SSH environment and [transport](#remote-transport) it connected with, so the
successor reattaches to that host with those settings, attach-only. An `ssh` transport is
left out of the record's target, and a target without one is `ssh`. After a switch the
window still takes part, and its record names the session on screen and its machine: the new
SSH host, with the settings its connection was prepared with, or no host for a session on
this machine.

The internal native record describes the active local graphical attachment,
including its session name, original client ID, operation, applied colors and fonts,
zoom, scale and physical window bounds. Last observed normal bounds are independent
of maximized and fullscreen state. Monitor identity and global position are optional.
The compositor controls global placement on Wayland.

Capture reads the regular and primary clipboard separately. One 4-second capture
deadline covers reader preparation, launch, the Wayland seat probe (at most a quarter
of it), both provider reads, reply validation and cleanup. Each read runs a disposable
reader with its own process group, `RLIMIT_CPU`, `RLIMIT_NOFILE`, `RLIMIT_FSIZE` and
`RLIMIT_CORE` limits and a wall-clock timer, all set before exec. Linux readers also
get a 256 MiB `RLIMIT_AS` and die with the thread that spawned them. The capture sends
each reader its remaining budget. At its deadline the capture kills the reader's
process group and reaps it within 250 ms. A capture that finds earlier readers still
running past their deadlines starts its own reader, up to two at once.

Each reply must echo its request's version, nonce, selection, desktop and, on macOS,
the reader image. A stale, mismatched, failed, late, older or newer reply to a
selection read leaves only that selection with an unavailable status. So does an
oversized selection: the record cannot hold an oversized marker. Two Linux cases
leave both selections unavailable. On Wayland the seat probe gates both reads. If its
reply has any of those faults, or the probe finds no single seat, capture reads
neither selection. Capture also starts no reader when the window has no bound
display: before a window exists, or when its binding is refused (see
[Clipboard publisher](#clipboard-publisher)). Linux capture reads the display bound
from the window's own connection, not one chosen from `DISPLAY` and
`WAYLAND_DISPLAY`, so a window on a desktop that sets both, as typical Xwayland
desktops do, reads its own display. When the record would exceed 4 MiB, the capture drops the visual selection first. It then drops the primary
text if the regular text fits without it. Otherwise it drops the regular text and
keeps the primary text if that fits. The shipped `--native-clipboard-reader <mode>`
entry keeps its bare reply for older parents.

On macOS only the regular pasteboard is supported. AppKit can materialize a
provider's object in the disposable reader before its UTF-8 copy is bounded. macOS
does not enforce an address-space limit, so the CPU limit, timer and group kill bound
that reader. The reader runs a private hard link to the running executable and reports
whether its mapped image is that file. If the temporary directory is on another
volume, the link fails and the regular pasteboard is unavailable. A local selection
is included only while the live frame still identifies its pane, supervisor and
unique text range.

The isolated desktop tests start a private headless sway and a rootful Xwayland, so
both must be on `PATH`. They are ignored by default. Run them with
`cargo x test -p yinz-native-terminal --run-ignored only -E 'test(/native_capture_desktop_/)'`.
These tests, the reader supervision tests and the reader entry tests have run on Linux.
The macOS reader tests have not run on a native macOS host, so macOS image identity,
enforced limits and the total deadline there are unverified.

The serialized envelope fits in 4 MiB, including escaping. The reader verifies an
owner-only directory and a singly linked mode-0600 regular file. Untagged terminal
records retain their existing resume behavior. Graphical clients keep executable
replacement disabled.

### Reopening a migrated window

The internal `--resume-client` entry reopens a native v3 record on the migrated local
session. Historical v1 and v2 records are refused and left in place. The entry probes
the recorded session and connects only to its existing socket: it never creates,
restores or resurrects a session. A missing, dead or unresponsive session is refused
before any window opens. The record is kept, and the reason, the record's path and
`yinz terminal -- SESSION` appear in an error window, or on stderr when stderr is a
terminal or no display is available.

The window opens with the recorded settings, colors, zoom and normal bounds. Fonts
are prepared for the restored zoom at the window's actual scale. When the recorded
monitor is still present (matched by name, origin and size, then a unique name, then
origin and size), the window returns to its recorded position. Otherwise it moves to
the primary monitor, or the first one, keeping its offset from the old monitor and
staying wholly visible, shrinking if it must. The record holds no frame size, so
this fits the window's content. Once the window manager has decorated a positioned
window, a frame that crosses the monitor's right or bottom edge moves back inside,
and shrinks when it is larger than the monitor. A window the window manager placed
elsewhere is left there. Maximized and fullscreen windows are
created at their normal bounds, then change state. Fullscreen uses the matched
monitor. Wayland never receives a global position.
An in-memory clipboard is seeded from the record. A system clipboard is never written.

The window then attaches through the destination's provisional socket. It presents
the recorded claim, reports its content area, applies the fresh baseline before any
ordinary frame and acknowledges it. A second, ordinary attachment carries that
acknowledgement as a promotion ticket. The destination accepts the ticket only for
the current attempt's latest written or in-flight baseline, retires the attempt, and
reports the client as resumed after its first acknowledged ordinary frame. After that
frame the window releases the provisional socket, asks for focus, restores the
recorded selection if its pane and text still match exactly once, and removes the
record and its private directory.

The claim is single use and expires 30 seconds after issuance. After the window
presents it, any failure, including closing the window, cancels the attempt and
removes the record. The window then reports the failure with
`yinz terminal -- SESSION`. The destination refuses a ticketless attachment that
names a granted original client, a replayed or forged ticket, and a ticket on a
provisional or new-session opening.

The isolated placement tests open reopened windows through the same window
attributes as the terminal, on a private headless sway with two outputs and on a
rootful Xwayland screen. They need sway, swaymsg and Xwayland on `PATH` and are
ignored by default. Run them with
`cargo x test -p yinz-native-terminal --run-ignored only -E 'test(/native_resume_desktop_/)'`.
On Wayland, a window saved on a missing monitor maps wholly inside an available output
at its saved logical size, and fullscreen restores on the saved output when sway
focuses another. On X11, with no window manager, a saved position is honored, a
missing monitor's offset is clamped onto the available screen, and maximized and
fullscreen windows open at their normal bounds, then request their state, fullscreen
on the chosen output. Sway has no maximized state, so maximizing on Wayland is
unverified, as is the decoration correction under a real window manager, which only
unit tests cover. Window placement and focus have run only on Linux. macOS placement,
focus and monitor hot-unplug during a reopen are unverified.

### Verified resume inputs

Executable replacement and rollback use a bound native record (version 4). It lives
in a fresh private 0700 directory owned by the launcher (the update coordinator or
participant). Every entry is a singly linked 0600 file, opened without following
symbolic links and checked against its directory entry by device and inode.

- The **original** (`.yinz-client-resume-native`) and the **backup**
  (`-backup`) are written once with the same state. Each binds the operation, the
  original client, its role, the pinned forward and rollback executable identities
  and the SHA-256 of the state. They carry no grant, because grants are re-issued and
  a rollback can target another destination.
- The **attempt entry** (`-attempt`) names the authorized direction, a strictly
  increasing sequence and the destination grant. The launcher replaces it atomically
  (through `-attempt-next`, never accepted as input) before every exec. A grant from
  the current attempt's destination must not be older than that attempt's grant.
  Grants from another destination, or from a restarted server, are not compared,
  because each server counts its own generations.
- The **consumption marker** (`-consumed`) is written and synced before the original
  is unlinked. It records the consuming attempt and the original's inode.

The launcher execs `--resume-client <original> --native-entry 1 --native-expect
<forward|rollback> <sequence> <grant-fingerprint>`. argv carries only a SHA-256
fingerprint of the grant, because command lines are world-readable. Before exec the
launcher re-checks the executable's `(dev, ino, size)` against the record and runs
`--native-resume-support`, which must print exactly
`{"record":4,"unleased":[3],"attempt":1,"entry":1}`: the bound record version, the
native record versions the plain entry accepts, the attempt entry version and the
entry revision. Any other answer is refused as an unsupported executable, with the
probe's exit status or signal and its bounded output, so an executable that predates
the probe (which rejects the flag), a build without native resume, another revision
and a crashed probe can be told apart. On Linux the running identity comes from
`/proc/self/exe`. On macOS it is the metadata of the executable path, which is
weaker. A failed exec leaves every entry in place, so the launcher can retry the same
attempt or discard the record.

The entry refuses malformed arguments and other entry revisions before opening any
file. It then requires argv to name the current attempt and the running executable
to be the one bound for its direction. With the original present it claims the
original and the backup. With the original gone it requires a bound marker: without
one the input is refused as missing, never replaced by the backup. The backup is
selected only for an attempt newer than the one that consumed the original, in
either direction. The consumer's own relaunch is told to authorize a newer attempt.
If a marker exists for the same original inode that is still linked (a crash or lost
reply between the two steps), consumption finishes the unlink. When that marker names
an older attempt, it is first replaced atomically (through `-consumed-next`, never
accepted as input) by one naming the attempt that finishes the consumption, so that
attempt's own relaunch is also told to authorize a newer attempt. Any other refusal
leaves every entry unchanged.

A refused entry exits with status 1. Its stderr holds the error on one line and, for
a typed refusal, a final `code=<token>` line that a waiting launcher can branch on:

| Code | Meaning and next step |
|---|---|
| `busy`, `authorize-busy` | Another live launch holds a claim, or another launcher is authorizing. Retry later and leave the record alone. |
| `stale-attempt`, `already-consumed-by-attempt`, `older-generation` | argv no longer names the current attempt, the original was already consumed by this attempt, or the grant is older than the current one. Authorize a newer attempt with a current grant. |
| `missing-without-consumption`, `entry-missing`, `entry-rebound`, `unsafe`, `binding-mismatch`, `identity-mismatch` | The record is missing, replaced, unsafe or bound to something else. Never fall back; abort the native launch. |
| `unsupported-entry`, `unsupported-record`, `unsupported-executable` | The arguments, record or executable are not supported by this build. |
| `exec-failed` | `execve` failed. The launcher still owns the record and can retry or discard it. |

`authorize-busy`, `older-generation`, `unsupported-executable` and `exec-failed` come
from the launcher's own steps (authorizing, probing and exec), which report the same
tokens. An untyped failure, such as an invalid resume path, has no `code=` line.

Claims are exclusive `flock` locks on close-on-exec descriptors. They are never
stolen or expired. A launch that meets a held claim fails as busy and changes
nothing. A launcher revokes a live holder's authority by authorizing a newer
attempt. The holder sees that its attempt entry was replaced and must relinquish
its claim. A holder's death releases its claims, because helpers it spawns do not
inherit the descriptors. A holder must not fork without exec while it holds a claim.

After activation the holder retires the record: the backup, the marker, the attempt
entry and then the directory are removed, each with an explicit outcome. Discarding
an unclaimed record, or finishing an interrupted retire, reports which entries were
removed, already absent or kept because they were replaced or still claimed.

The production entry admits a verified bound input (see [Native restart](#native-restart)).
It refuses an invalid state before it opens a window or consumes anything. The plain
`--resume-client <path>` entry keeps reopening v3 records as described above, refuses
historical v1 and v2 records, and refuses bound records untouched. A v3 record carries
the destination's grant; a bound v4 state leaves it out, because each attempt's grant
lives in the private attempt entry.

### Native restart

An in-place update restarts a native window in two phases, so the destination's
30-second attempt lifetime starts only after the slow source work.

1. **Prepare** (`Restart` with native data, within 20 seconds). The window checks the
   request (publication acknowledged for this operation, the prepared installation as
   the executable, an attach-only target naming its own session), captures its state,
   with the request's target as the session the successor reopens. When the coordinator
   has already renamed the source `.retired-<operation>` and that rename reached the
   window, the target is the name the session had before it, which the replacement now
   holds; the record never names the retired source. The window then prepares the
   Linux publisher lease and writes the bound record pinned to the forward image (the
   prepared installation) and the rollback image (the running one). A record the window
   kept from a failed launch, or the one the request names, is reused when it is pinned
   to the same executable. The window probes the forward image's support (and, when
   leased, both images' lease support) and replies `NativePrepared` with the record
   path. The coordinator records it in its journal.
2. **Hold** (at most 10 seconds). The coordinator obtains a grant for the original from
   the replacement. A window whose launch does not arrive ends its lease, keeps the
   record and reconnects.
3. **Launch** (`NativeLaunch`, at most 5 seconds to exec). The window authorizes a
   forward attempt with the grant, waits up to 2 seconds for a superseded holder to
   release the record, replies `Restarting`, releases the lease for exec, detaches,
   marks every inherited descriptor from 3 up close-on-exec and execs the pinned image's
   leased `--resume-client` entry. At least 25 seconds of the attempt remain.
4. **Admit** (within 24 seconds of the successor's start). The successor presents the
   attempt's grant on the provisional socket, measures, applies and acknowledges the
   baseline and promotes, as a reopened window does. A Linux lease claim runs alongside
   and is bounded at 2 seconds; a refused or late claim continues lease-free. Like a
   fresh window, the successor captures its display environment before its event loop,
   so the claim carries the desktop identity its clipboard binds to. The
   promoted attachment is a participant and answers readiness (pending, then resumed).
   A signal ends the successor as it ends a launched window, with status 128+N. Before
   promotion that keeps the record.
5. **Consume and activate.** After the promoted first frame the successor asks the
   destination to authorize consuming its record, and, when leased, to authorize
   activating the lease. It consumes, then activates, only after each authorized
   decision while its attempt is still current, then retires the record and closes the
   lease.

The destination records three validity points per promoted successor: readiness
observed, consume authorized and activate authorized. Each decision is taken under the
session's live receipt epoch. A decision is refused as `retired` once a rename, a
migration preparation or release, or shutdown revoked the epoch; `detached` once the
client is gone; `superseded` once a newer grant exists for the same original; `stage`
out of order; and `mismatch` for another grant. A replayed authorized step is
authorized again while the epoch lives.

A native window never acknowledges a replacement it could not start. Before its reply
it refuses with the typed code and discards the record unless a newer attempt can use
it (`exec-failed`, `stale-attempt`, `older-generation`, `busy`, `authorize-busy`). After
`Restarting`, a refused release cancels the lease, and a failed exec reclaims the
released lease with the window's own attempt and keeps the record. In every failure the
window reconnects to the restart target, the replacement, as a participant, never
staying on the retired source. Esc cannot cancel that reconnect: after a failed exec
the window has no attachment left, and before one it is still on the source that commit
retires. Its overlay says the window was not updated and that input resumes when the
session appears. The reconnect only attaches, on the machine of the session on screen. For a
session on this machine it returns to the tab and pane that the update asked for. Over SSH it
attaches by the session's name, and the server chooses the focus. It never starts a session or restores a saved
one, so a local target that has ended fails it. If the reconnect fails or times out, the
window shows an error window with `yinz terminal -- SESSION` and the `--resume-client`
recovery instead of silently dropping input. Unlike the reconnect, that command restores the
session if a checkpoint of it was saved, and otherwise refuses. Once the reconnect lands, a notice says the window was not updated and gives
`yinz update --resume-client ORIGINAL --client CURRENT --session SESSION` with the
original filled in; Esc dismisses it. Closing a window discards a record no launch
claimed. Complete follows the successor's readiness, so it can land before the successor
consumes. It keeps the record of a launched original while that record is recoverable
(the original, or a consumption marker with the backup), claimed or not. It discards
every other unclaimed record and finishes partial retires. A kept record stays in the
private runtime directory until a successor retires it. Until then `--resume-client`
recovers the original, and its newer attempt and grant supersede a still-attached stale
successor. That covers a successor refused `superseded`, a successor whose client was
detached, a consume interrupted between its marker and the unlink, and a stalled, crashed
or stale holder, before or after Complete.

| Failure | What remains | Recovery |
|---|---|---|
| Refused prepare or launch, hold limit, failed exec | The window, reconnected as a participant; the record when retryable | `yinz update --resume-client ORIGINAL --client CURRENT --session SESSION` with the reconnected window as CURRENT reuses the record with a newer attempt. |
| Successor refused or expired before promotion | An ordinary participant attachment of the recorded session (probed, never created) that keeps launcher ownership of the record; the lease returns to released | The same `--resume-client` recovery, with the fallback window as CURRENT. A missing or dead session shows `yinz terminal -- SESSION` guidance. |
| `superseded` after promotion | The window, still attached; the record and released lease untouched | The epoch is live, so a newer grant and attempt follow through `--resume-client`, before or after Complete. |
| Successor's client detached after promotion | Nothing of the window: the server sends `Exit` before it removes the client, so the successor ends its attachment and exits before any Consume, even if a write of its own fails before it reads the `Exit`. The record stays untouched and recoverable, its input claim ends with the process, and a provisional lease claim returns the lease to released. The `detached` refusal answers only a decision request that the server reads after the removal. | `--resume-client` with another window as CURRENT: the epoch is live, so a newer grant and attempt follow, before or after Complete. |
| Successor killed after its consumption marker, before the unlink | The original, the marker and the backup, recoverable after Complete | `--resume-client` with another window as CURRENT. The newer successor finishes the unlink from the marker, republished under its attempt, without consuming twice. Rerunning the interrupted attempt's own entry is refused `already-consumed-by-attempt`. |
| Approval expires after Consume and before Activate | The original file is gone. The marker, verified backup and attempt remain under the same record name. The provisional publisher claim returns to released for the rest of its grace period. | While the replacement can still issue a grant, open a fresh eligible participant on the same installation and use `yinz update --resume-client ORIGINAL --client CURRENT --session SESSION` with that window as CURRENT. A newer attempt can use the backup. Publisher recovery still requires a valid lease and matching desktop. |
| `retired` after promotion | The window, still attached under the session's new state | No newer native grant can follow for that operation, and `--resume-client` is refused after a rename. The record stays recoverable only by a newer attempt from another destination that can grant, and the released lease by a claimant within its grace, otherwise it retires as an orphan. |
| macOS | Lease-free restart | The running image's identity is its path metadata, which is weaker than Linux's `/proc/self/exe`. |

#### Release updates

Native windows take part in coordinated release updates on both channels (#258). The
Sessions palette's **Update Yinz…** installs the latest stable release and **Update Yinz
including prereleases…** the highest published version, prereleases included. Both
restart every participating window in place through the native restart above, with the
same failures and recovery. Each window keeps its original client: the successor
promotes under it, and the window's pane content and input continue without
reattachment, alongside the session's ordinary terminal clients.

A window participates only when it is an interactive, graphical CLI opening: the
window `yinz terminal` opens, on this host or with `--remote HOST` (#260, see
[Remote windows](#remote-windows)), without `--record` or `--duration-secs`. Its opening advertises the native participant revision, and the
server counts that as update support. It never advertises the terminal client's
in-place exec support. Since #259 it also advertises source-update support, so the
window takes part in updates from local main (see
[Native windows](SOURCE_UPDATES.md#native-windows)). Session switches, failed-restart
reconnects and the promoted successor keep the opening's participation. These windows
do not participate:

- windows embedded in another host, including forwards they own (`run_forwarded`);
- `--record` and `--duration-secs` openings;
- `--headless` attachments, which open no window;
- windows from builds without native restart (before #257);
- `--remote HOST` windows from builds without remote native updates (before #260).
  Their openings never advertise the native participant revision, so they take the
  outcomes below. Reopen such a window with a current build, `yinz terminal --remote
  HOST -- SESSION`, and it takes part.

What a non-participating window does to an update depends on the channel:

| Update | Non-participating native window |
|---|---|
| Stable | Disconnected from the session during preparation, like any client without update support. The rest of the session updates. Reopen the window afterwards; a remote window from before #260 reopened with the updated build takes part in later updates. |
| Prerelease | The update refuses up front, before anything is prepared: `client N does not support prerelease updates; update it manually first`. Close or update that window, then retry. A remote window from before #260 can be reopened with a current build instead. |
| Local source (#259) | A window attached when the operation starts stops it before the build: `client N must be upgraded before a source update`. A window that attaches during the build is refused before preparation: `client N does not support source updates; no installation was published`. Nothing is published either way. Embedded, recording and headless windows never advertise source updates, so reopening them does not help. Detach that window, run the update from a local native window or an ANSI `yinz attach`, and retry. Reopen a local or remote window from an older build (a remote one from before #260) with a current build. See [Native windows](SOURCE_UPDATES.md#native-windows). |

On Linux the restart carries the clipboard publisher lease (see "Publisher lease across
replacement"). On macOS, release updates are enabled and the restart is lease-free. A
copy is written eagerly to the pasteboard, so no publisher has to outlive the window.
Native verification that pasteboard text survives the replacement is tracked as #432.

#### Remote windows

A `yinz terminal --remote HOST` window restarts in place like a local one (#260),
against the session on HOST. The server sees the window as a remote native participant
(`native_remote` in its inventory). The successor's executable must report
`--native-remote-target-support` (`{"remote_target":1}`), probed before the window
replies `NativePrepared`, so an executable that could not reach the host refuses while
the window is still attached. After `Restarting`, the window sends its detach, waits up
to 2 seconds for the session to close the attachment, so the forward carries the reply and
the detach, and then ends its forward before the exec: `ssh`, or the local end of a
[QUIC tunnel](REMOTE_SESSIONS.md#quic-tunnel), which gets up to 1.5 seconds to tell its relay. The
launch limit of 5 seconds covers both, so after a slow start the wait is shorter, but never under 1
second. The coordinator therefore receives `Restarting` without waiting out the server's 30-second
request window.

The successor runs the leased entry on the window's host. It prepares a fresh forward to
the recorded host with the recorded SSH environment and transport, attach-only, within its
24-second budget, and presents its grant and promotes through that forward. It never probes or
connects to a local session, so a same-named session on the window's host is untouched.
The promoted attachment keeps the forward as its own, advertises
`native_remote_participant` again, so a later update still restarts it remotely, and
replaces a lost forward as the launched window does. Signals end the successor as they
end a launched remote window.

The successor prepares that forward before it opens its window, so no window is shown
while it connects: the old window closes at exec, and the successor's window appears
once its forward is ready, or opens into the reconnecting overlay if preparation fails.
On a slow link that gap can last up to the 24-second budget, with nothing to cancel from
but signals. Do not relaunch the window by hand during it. Showing the connecting state
during successor preparation is tracked as Agenda yinz #440.

A lost forward during an update reconnects to the session's name, never to the source's
`.retired-<operation>` name, which commit ends. A loss while the restart is capturing,
preparing or held ends the restart, keeps a prepared record for a newer attempt and
reconnects to the restart target. A restart refused before exec, while the forward is
healthy, keeps the window attached to the source while one reconnect attempt to the
restart target on HOST runs beside it, so the refusal reaches the session and the
coordinator records `Native client N refused restart`. Esc does not cancel that attempt. If
it fails transiently, the window detaches from the source, waits for the session to close
the attachment before ending the forward (as before an exec), and continues through
recovery. A failed exec, or a forward lost during the restart, reconnects to the restart
target on HOST through recovery straight away. Recovery uses the same reconnecting overlay,
backoff, attempt deadline and permanent-failure policy as any lost forward, so an outage
that outlasts one attempt only delays the reconnect. Only an SSH or forward diagnostic can
stop recovery as permanent. The restart's own failure text cannot, so an exec denied with
`Permission denied (os error 13)` still reconnects. Every attempt reattaches to the existing
session as a participant and never creates one. A successor that cannot promote, or cannot
prepare its forward at all, falls back to the session on HOST through recovery too, keeping
the record. Recovery commands for these windows run on the session's host, because run on
the window's host they would address a same-named local session. The remote command is
quoted as one argument, because ssh hands the remote shell its arguments joined by spaces:

| Situation | Guidance shown |
|---|---|
| Failed restart, reconnected | `ssh HOST 'yinz update --resume-client ORIGINAL --client CURRENT --session SESSION'`, where CURRENT is the window's ID in `ssh HOST 'yinz --session SESSION action list-clients'`. |
| Reconnect after a failed restart stopped on a permanent failure | Reopen with `yinz terminal --remote HOST -- SESSION`, then the same `ssh HOST` recovery. |
| Successor fallback | The fallback notice gives the same `ssh HOST` recovery once the reconnect lands; a permanent SSH failure stops with `yinz terminal --remote HOST -- SESSION`. |

A session name that needs quoting is quoted inside the remote command as well, for example
`ssh box 'yinz --session '\''my work'\'' action list-clients'`.

A staged image without remote native resume (from before #260) is refused before
publication on every channel when a remote native window takes part: `the staged
release cannot restart remote native window client N: it predates remote native
updates; no installation was published. Close or detach that remote window, or update
to a release or source that includes remote native updates, then retry`. This happens,
for example, when rolling back or pinning an older release or source; any release or
source from #260 onwards includes remote native updates. The check uses the server's
staged image; the window's installation stages the same release or pinned source on its
own host.
Installations on a different architecture from the server are not validated.

The Docker SSH acceptance (`src/unit/sequential_update_ssh_native.rs`) runs the production
window surface-free from the `native_restart` shim against a session in the SSH container,
beside a same-named local session, and lets the remote server's own coordinator update it:
stable and prerelease restarts in place (each followed by a second update of the promoted
successor), a prerelease one over QUIC (`prerelease_update_restarts_quic_window_in_place`),
the untouched local session, a forward lost before the successor's promotion
(the `before-promotion` hold) and while the source's restart is held (`source-held`), and
a failed exec. The coordinator must record the restart within 20 seconds of the window's
launch, so a `Restarting` reply lost in the forward, which leaves the coordinator waiting
out the server's 30-second request window, fails the case. The source-channel case is not
covered there: its successor is the real `yinz`, which needs a desktop. Its real-process
acceptance, with a desktop and the Docker SSH fixture together, is tracked as Agenda yinz
#439. Until then, remote source updates are covered only by the coordinator's gate and the
window's source-update advertisement in unit tests. Run it with:

```sh
cargo build --example native_restart
cargo x remote-test --build --update-fixtures
cargo x remote-test --test -- --exact live_update::tests::client_update_real::sequential_ssh::native_window::prerelease_update_restarts_remote_window_in_place
```

#### Native restart recovery

After a native restart failed, the coordinator ends in RecoveryRequired with the
original listed in its guidance. A window that refused while still attached is listed
with its refusal, typed code first. Resolve that reason before retrying, because a retry
repeats an unchanged refusal. The successor fallback's notice gives the same recovery
command and says Esc dismisses it. The failed window has reconnected itself as a
participant: list the replacement's clients, then run
`yinz update --resume-client ORIGINAL --client CURRENT --session SESSION` with that
window as CURRENT. The coordinator prepares it with the journal's record, obtains a
fresh grant for the original and launches it. The newer attempt fences any stale
holder of the record, and the newer grant retires any stale provisional successor.
A source update refuses an older native window, one without source-update support,
before it builds or publishes anything. It also refuses before publication when the
pinned source predates native source updates. See
[SOURCE_UPDATES.md](SOURCE_UPDATES.md#native-windows).

The same command recovers a record that Complete kept (see above). Readiness then
requires a resumed client other than the stale successor. Once a successor has retired
the record, `--resume-client` reports success without a launch. A session that was renamed
while its update was staged is found by its current name and by the one it started the
update with. If it is renamed after the update, the command is refused, because the
recorded replacement no longer serves the session.

#### Real-process acceptance

`src/unit/native_restart.rs` (#428) runs the restart with real processes. The real
coordinator and migration run in the coordinator worker, against real source and
replacement servers from this worktree's `yinz`. The production source window really
`execve`s the published installation, and the production leased entry checks the running
image in `open_input`. Admission, provisional attachment, promotion, the destination's
Consume and Activate decisions, consumption, marker reconciliation and retirement are
all production code. The cases are a successful replacement, an injected `exec-failed`
retry, an expired attempt's fallback, an interrupted consume and its recovery, a
consumed attempt's rerun, `retired` after a rename and after a migration preparation, a
detached successor (which exits on the server's `Exit`) and its recovery, a stale holder
superseded by a newer attempt, an entry run from
another image (`binding-mismatch` on the executable), and an image without native
support published in place of the release (`unsupported-executable` at the prepare
probe). `src/unit/native_terminal/restart_desktop.rs` adds the Linux publisher lease on
private headless sway, with real winit windows and the shipped publisher: the same
publisher across a forward replacement on Wayland and Xwayland, a lease reclaimed after
a failed exec, rollback claims after a successor dies past Consume or past Activate, and
another destination's claim after `retired`. Its source update case (#259) runs on rootful
Xwayland. The window's installation starts unprepared, and the coordinator streams it
the stripped, marked real `yinz` (`source_fixture_release`), prepares it and publishes
it. The successor is therefore the real `yinz`, not the shim. The case checks the
journal, the transferred archive, and the installed and running digests (inode and
`/proc/<pid>/exe`). It also checks the server's and the successor's attested digests,
the preserved pane processes and keyboard input typed with XTEST that reaches a pane.
It checks that the pane's echoed output is drawn in the successor's window, read with
X11 GetImage, and that a pane's copy is served afterwards. In the display-free
`native_restart.rs`, the successful replacement also checks that the promoted
successor advertises source updates. The scripted coordinator module
(`client_update_native.rs`) refuses a #257-era window, which participates without
source support, at the source build's pre-build gate and at `execute_release`'s
gate, with no installation or artifact changed.

Two cases run a complete release update of a mixed session, with an ordinary terminal
client and a native window on the same pane: `native_restart_mixed_session_prerelease_update`
and `native_restart_mixed_session_stable_update`. Each one checks the journal's channel and
Complete phase, with both originals restarted and nothing disconnected or left for
recovery. Publish must have installed new inodes. On Linux, the kernel's running image
(`/proc/PID/exe`) of the replacement server, the terminal client and the window must be
the published installation, by identity and by digest. The window must also have
`execve`d in its own process. The replacement must list the terminal original as
resumed, with exactly one successor for the window, which promoted, consumed under an
authorized decision and retired its record. Pane content from before the update must
reappear in both clients. Lines then typed from the terminal client and from the window
must reach the pane and echo in both, with no reattachment. The release images are byte
copies of the installed executables, so digests alone could not tell an updated process
from an unchanged one: identity is the evidence.

The stable case needs a stable label, but this worktree's build reports a prerelease
version, and the coordinator requires the replacement to report exactly the pinned
release. The fixtures therefore label each channel's release from the build's version
(`channel_release`), and the coordinator worker pins the build's version as
`PINNED_BUILD_VERSION`. That thread-local exists only under `cfg(test)`, so the shipped
binary has no argv or environment switch that reaches it. It replaces the label only
where the coordinator compares a participant's or the replacement's actual running or
installed version with the release. Label decisions (the up-front prerelease and
source-update gates, prerelease capability checks, downgrade checks, notices) still read
the label. The prerelease case uses the build's own version as the label, so the real
comparison stays covered.

The failed-exec case has no held copies to deliver, and none can exist there. By the
time the coordinator sends the native restart, it has already transferred the panes to
the replacement and frozen the source, so no session copy reaches the source window while
its lease is prepared. A copy the window makes itself while the lease is prepared is held,
and that held copy refuses the release (`newer_write`, step 4 of the publisher lease), so
the exec never runs: the window cancels the lease, which delivers the held copies in order,
and reconnects. After a successful release, the release, the exec and the reclaim run in
one turn of the window thread, after the window detached. The case therefore proves that
the reclaimed publisher, the same process, keeps serving the copy from before the restart
and publishes the window's later copies. Held-copy delivery on a refused release is
covered by the publisher controller's unit tests (`newer_write`, then cancel) and by the
desktop replacement suite (`clipboard_replacement.rs`).

The display-free successor is a shim installation. The test-only `native_restart`
example (`examples/native_restart/`) is staged as the native window's own installation
and as that installation's prepared release. Participant helpers and Publish then work on
a real installation, Publish installs a new inode of the shim, and the window's `execve`
runs that pinned inode, so the running-image check sees the forward image. The shim runs
the production window and successor (surface-free, or real winit in `desktop` mode), and
answers the support probes in-process with the production reports. Every other invocation
(participant helpers, version queries, the clipboard publisher) is exec-forwarded to the
real `yinz`. The seams are only the surface-free driver, injected exec failures and the
ordering points: a non-blocking consume deferral, holds after Consume and after Activate,
an interruption between the consumption marker and the unlink, and the shim's own
pre-admission hold. The surface-free driver also reports each window's visible text
when it changes, so a case can see a source window's and a successor's pane content. A
headless source or successor with no armed ordering point takes input from the test, one line at
a time: `type:TEXT` goes through the production typed-text path, and `key:enter` and `key:escape`
through the production key path. Those hooks compile only with `attachment-test-support`, and only
test code arms them. The shipped binary has no environment or argv switch that reaches
them. A case that acts after readiness defers the successor at the consume gate and runs
the coordinator to completion first: the worker has exited with the journal Complete
and the original restarted, so its session update lock is free for a later
`--resume-client`.

`src/unit/native_switch.rs` (#1130) drives the same shim, without an update, through the real
session palette: the window moves between this machine and two stub SSH hosts, restores a saved
session on the machine it is on, and stays on its session after a cancelled or failed switch.

The `native_restart_remote_*` cases need no Docker. Their window reaches the session through a stub
`ssh`, a real relay and a real tunnel helper. They check that the helper is gone when the successor
enters, that the successor starts its own, that a second update restarts it again, and that a window
whose helper ends while its restart is held reconnects as a participant.

Both enablements reuse the shim staging (`ShimInstall`), the JSON progress events
(`Proc`), the screen and typed-input hooks and the channel-parameterised `Restart`:
release mode (#258) prepares the window's installation with a release image
(`Stage::Release`), and the source-mode start (#259, `Stage::Source`) installs the shim
without a prepared release.

Platform coverage: these suites have run only on Linux. The headless cases are not
Linux-specific: on macOS the kernel running-image checks are compiled out and the
self-reported identities remain, but no macOS run is recorded. The macOS pasteboard
acceptance is tracked as #432.

```sh
cargo x test -- -p yinz -E 'binary(yinz) & test(/^live_update::tests::client_update_real::native_restart::/)' --no-tests fail
cargo x test -- -p yinz -E 'test(/^live_update::tests::client_update_real::native_switch::/)' --no-tests fail
# Linux with sway, Xwayland and wl-clipboard:
cargo x test -- -p yinz --run-ignored only -j 2 -E 'binary(yinz) & test(/^live_update::tests::client_update_real::restart_desktop::/)' --no-tests fail
```
