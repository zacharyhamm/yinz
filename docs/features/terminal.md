# Terminal windows and display

[All features](README.md) · [Workspace](workspace.md) · [Configuration](configuration.md)

Use your usual terminal and a native window in the same
[session](sessions.md). They share programs. The window has its own
fonts, zoom and clipboard controls.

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

For a maximized window with the compact layout, choose an unused
session name and put the layout before `terminal`.

```sh
yinz --layout compact terminal --create review \
  --working-directory "$PWD" --startup-mode maximized
```

On a machine without a desktop, use your usual terminal or
[connect remotely](remote.md). See [native requirements and startup errors](../native-terminal.md).

## Start a graphical app in a pane

On Linux, `yinz open` starts a Wayland app on a display of its own.
A `yinz terminal` window on the same machine draws the app in its pane, at
the size of the pane. Until the app has drawn that size, the pane shows only
its name. It also does in a pane with a subtitle or pane tabs and in the
windows of a remote session.

```sh
yinz open gnome-calculator
```

Many apps have a minimum size. If only the name stays, enlarge the pane or
make it fullscreen.

Use the mouse in the app as on the desktop while its pane has the focus. The
first click on an app in another pane only focuses that pane. Yinz opens no
right-click menu over an app. Click the pane's frame or another pane for that.
The app's own menus, drop-down lists and dialogs
[do not open yet](../native-terminal.md#graphical-apps-in-a-pane).

Type in the app while its pane has the focus. Yinz keeps its shortcuts, as
with any program in a pane. In [Locked mode](configuration.md) the app gets
those keys too, and the window's own shortcuts such as `Ctrl+Shift+V`. The app
cannot see that you hold a key down.

The app shares [the clipboard](../native-terminal.md#clipboard-of-a-graphical-app)
with sway and similar desktops, and so with your other programs and panes. Use
the app's own keys, such as `Ctrl+c` and `Ctrl+v`. In modes other than Locked,
`Ctrl+Shift+V` pastes through the window, and that text does not reach the app.

`Ctrl+c` is a key for the app too. To end the app, use its own menu or
shortcut, or close the pane. Until a window has drawn the app, such as during
a slow start, `Ctrl+c` asks it to close.

Everything after the app's name goes to the app. The command ends with
the app and has its exit status. Closing the pane asks the app to close.
The app goes on when you detach, rename the session, move the pane to
another local session or update Yinz. Its output goes to the
[Yinz log](../native-terminal.md#diagnostics). If the app fails, look there
for the reason.
See [requirements and limits](../native-terminal.md#graphical-apps-in-a-pane).

A window can also show an app of its own computer in a pane of a remote
session. The session's host does not get what you type in it. Paste with the
app's own key there, as `Ctrl+Shift+V` pastes nothing outside Locked mode.
Nothing starts such an app yet. See
[how it works](../native-terminal.md#graphical-apps-of-a-window).

## Resize text

In `yinz terminal`, hold `Ctrl` and scroll up to enlarge the focused
pane's text or down to shrink it. The pointer can be over another pane, but
not over a graphical app.

Hold the modifier keys below and press `+` to enlarge, `-` to shrink
or `0` to reset.

| Scope | Linux | macOS |
| --- | --- | --- |
| Whole window | `Ctrl+Shift` | `Command` |
| Focused pane | `Ctrl+Alt+Shift` | `Command+Option` |

Each tiled or floating pane can use 50% to 300% of the window's font size.
Your choice lasts until you reset it, close the pane or detach. A pane
showing an image temporarily uses normal text. With an overlay focused,
the pane keys zoom the whole window and `Ctrl`-scroll does nothing.
Use `plugin_text_sizes` to set
[plugin defaults](plugins.md#set-plugin-text-sizes).

### Pan a shared shell

A shell shares one grid across clients. The first window that resizes
its text controls its rows and columns. Other clients may see blank
space or only part of the shell.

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

Choose **Configuration…** in the palette. For a remote session,
edit `config.kdl` on the machine displaying the window. To enlarge
text and add space between rows, edit or add this block.

```kdl
terminal {
    font_size 14.0
    line_height 1.1
}
```

See [window settings](../native-terminal.md#configuration-and-input) for
fonts, padding, contrast, opacity,
[fullscreen pictures by SSH host](../native-terminal.md#background-image),
startup size and reload behavior.

## Text, links and the clipboard

Hold `Shift` and drag to select text locally, even when a program handles
the mouse. Copy with `Ctrl+Shift+C` and paste with `Ctrl+Shift+V`. On macOS
use `Command+C` and `Command+V`.

Once you release the button, output does not change what you copy. When
other text appears in the highlighted cells, the highlight goes away, but you
can still copy the text you selected. That ends when you press the left button
in the session without `Shift`, type or paste.

On Linux, keyboard paste always reads the regular clipboard. For
middle-click paste from PRIMARY, see [clipboard settings](../native-terminal.md#links-and-clipboard).

Yinz saves [copies made inside the session](workspace.md#select-text)
in clipboard history.

In a native window, `Ctrl`-click to open a link. In either client,
right-click and choose **Copy URL** or **Open URL**. Links open on the
client machine, even for a remote pane. For a remote pane the menu doesn't
open `file:` links, which name files on the other machine. Yinz recognizes
OSC 8 links and URLs in visible text. Check the address if a program split it
across lines.

## What programs can display

- Shells and fullscreen programs can use scrollback, alternate screens,
  truecolor, styled underlines, cursor styles, mouse reporting and
  synchronized output. Enhanced keyboard reporting depends on the client.
- Programs that enable in-band resize (mode 2048) read their pane's new size
  from their input. The pixel size is 0 until Yinz knows the cell size. If a
  program exits without turning the mode off, run `reset` in the pane.
- Programs that enable visibility reports (mode 2033) are told when no
  attached client shows their pane, and when one shows it again, so that
  they can stop drawing meanwhile. Panes in other tabs, collapsed in a
  stack, hidden or behind a fullscreen pane are not shown. Neither are
  those in a hidden or minimized window, if the terminal reports that with
  mode 2033 or, in a [native window](../native-terminal.md#hidden-and-minimized-windows),
  the platform does. Otherwise the window counts as showing them. A pane that
  another floating pane covers still counts as shown. So does an agent's
  pane that is open in the web app's [Term or Split view](web.md#read-a-run-and-respond),
  until shortly after you leave that view or hide the page.
- For inline images, programs can use Kitty graphics or Sixel. A native
  window negotiates support with the server. In a traditional terminal,
  the outer emulator's capabilities matter too.
- Programs in a shared pane see the [session's colors](../TERMINAL_COLORS.md),
  even when a client uses a different light or dark appearance.
- Programs can report progress and reasons they're waiting via
  [OSC 7501](../PROGRAM_STATUS.md). To check whether an agent finished a
  particular request, [track its submission ID](agents.md#coordinate-workers-from-a-shell).

For an unknown terminal error on an SSH host, check
[pane `TERM` and terminfo](../native-terminal.md#pane-term).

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
