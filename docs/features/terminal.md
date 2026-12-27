# Terminal windows and display

[All features](README.md) · [Workspace](workspace.md) · [Configuration](configuration.md)

Your usual terminal and a native Yinz window can both attach to the same
[session](sessions.md). They share running programs. The native window
has its own fonts, zoom and clipboard controls.

## Choose a client

| Where you want to work | How to start |
| --- | --- |
| Your usual terminal | `yinz` to start fresh or `yinz attach work` to return |
| A native window | `yinz terminal` |
| A specific local session in a new window | `yinz terminal work`. Add `--create` to start it if missing. |
| A remote session in a local window | `yinz terminal --remote build-box work` |

With no [remembered SSH hosts](remote.md#find-create-and-switch-sessions),
`yinz terminal` creates a local session if none is running, joins the
only one or opens a picker if several are running. With remembered hosts,
it always opens the picker and adds remote sessions as it finds them.

Type to filter, press `Tab` to complete a name and `Enter` to attach.
Use [numbered bookmarks](sessions.md#bookmark-a-session-in-a-native-window)
to switch sessions in the same window.

To start a maximized window with the compact layout, choose an unused
session name like `review`. Put the layout before `terminal` and window
options after it.

```sh
yinz --layout compact terminal --create review \
  --working-directory "$PWD" --startup-mode maximized
```

Default Linux and macOS builds include the native client. Linux needs
X11 or Wayland, libxkbcommon and an EGL driver with OpenGL ES 3.
For a machine without a display, use your usual terminal or attach
from a desktop. See [native startup and troubleshooting](../native-terminal.md).

## Resize text

Use `+` to enlarge, `-` to shrink and `0` to reset. For example, shrink
just the log pane to fit more lines beside your editor.

| Scope | Linux | macOS |
| --- | --- | --- |
| Whole window | `Ctrl+Shift` with `+`, `-` or `0` | `Command` with `+`, `-` or `0` |
| Focused pane | `Ctrl+Alt+Shift` with `+`, `-` or `0` | `Command+Option` with `+`, `-` or `0` |

Each tiled or floating pane can use 50% to 300% of the window's font size.
Your choice lasts until you reset it, close the pane or detach. A pane
showing an image temporarily uses normal text. With an overlay focused,
the pane shortcuts zoom the whole window. Use `plugin_text_sizes` to set
[plugin defaults](plugins.md#set-plugin-text-sizes).

### Pan a shared shell

Plugins can draw a different view for each client. **A shell has one set
of rows and columns for everyone.** The first window to resize a shell's
text controls its rows and columns until it resets the size, returns to
100%, switches tabs or detaches. Other clients may see blank space or
only part of the shell.

If only part fits, your view follows the cursor. Press `Ctrl+s` for
Scroll mode. The same keys work in Search mode.

| Move your view | Keys |
| --- | --- |
| Left or right | `,` or `.` |
| Up or down | `;` or `'` |
| Follow the cursor again | `v` |

Panning changes only your view. See
[pane sizing and shared views](../native-terminal.md#text-size-of-one-pane).

## Adjust the native window

In the palette, open **Configuration…** and look under **Window text**,
**Window look** and **Window behavior**. In a remote session, the palette
edits the server's files. Set window preferences in `config.kdl` on the
machine displaying the window.

For larger text with more space between rows, try these settings. If you
already have a `terminal` block, edit it in place.

```kdl
terminal {
    font_size 14.0
    line_height 1.1
    padding 6.0
    minimum_contrast 4.5
    cursor_blink false
    smooth_scrolling true
}
```

You can also choose fonts, weights and ligatures, adjust padding and
cursor behavior, or start windows maximized or fullscreen. On supported
desktops, use blur and `opacity` for the background or the whole window.
The session's `background_opacity` controls the palette and translucent
overlays separately. See the [window settings reference](../native-terminal.md#configuration-and-input)
for more options, reload behavior and platform limits.

## Text, links and the clipboard

Hold `Shift` and drag to select text locally, even when a program handles
the mouse. Copy with `Ctrl+Shift+C` and paste with `Ctrl+Shift+V`. On macOS
use `Command+C` and `Command+V`.

On Linux, `Ctrl+Shift+V` always uses the regular clipboard. To copy inside
Yinz and paste from PRIMARY with the middle button, set
`copy_clipboard "primary"` on both the session host and the machine
displaying the window. To turn off middle-click paste, set
`middle_click_paste false` inside the `terminal` block. Yinz ignores it
anywhere else without a warning.

Yinz saves [copies made inside the session](workspace.md#select-text)
in clipboard history. On Linux, the optional
[clipboard publisher](../native-terminal.md#clipboard-publisher) keeps
the window responsive if a clipboard transfer stalls.

In a native window, `Ctrl`-click to open a link. In either client,
right-click and choose **Copy URL** or **Open URL**. Links open on the
client machine, even for a remote pane. Yinz recognizes OSC 8 links and
URLs in visible text. Check the address if a program split it across lines.

## What programs can display

- Shells and fullscreen programs can use scrollback, alternate screens,
  truecolor, styled underlines, cursor styles, mouse reporting and
  synchronized output. Enhanced keyboard reporting depends on the client.
- For inline images, programs can use Kitty graphics or Sixel. A native
  window negotiates support with the server. In a traditional terminal,
  the outer emulator's capabilities matter too.
- Programs in a shared pane see the [session's colors](../TERMINAL_COLORS.md),
  even when a client uses a different light or dark appearance.
- Programs can report progress and reasons they're waiting via
  [OSC 7501](../PROGRAM_STATUS.md). To check whether an agent finished a
  particular request, [track its submission ID](agents.md#coordinate-workers-from-a-shell).

When a native window creates a local session, it looks for `xterm-kitty`
or `xterm-ghostty` in terminfo, falling back to `xterm-256color`.
If an SSH host reports an unknown terminal, see
[pane TERM](../native-terminal.md#pane-term).

## Capture a rendering problem

To record five seconds of the running `review` session without opening a
window, use a headless client. **Choose a new filename.** Recording
overwrites the file after the first repaint and can capture sensitive text.

```sh
yinz terminal review --headless --duration-secs 5 --record review.frames
```

The result is a binary stream for [render diagnostics](../native-terminal.md#diagnostics).
For a text snapshot of one pane, use
[`dump-screen`](automation.md#read-a-snapshot-or-follow-a-stream).
