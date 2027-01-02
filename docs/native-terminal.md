# Native terminal windows

`yinz terminal` opens a GPU-rendered window on Linux or macOS. For the
picker, zoom and shortcuts see [Terminal windows and display](features/terminal.md).
For another machine see [Remote sessions](REMOTE_SESSIONS.md).

Linux needs X11 or Wayland, libxkbcommon and an EGL driver with OpenGL
ES 3. macOS uses an OpenGL core context. Both use embedded fonts with
optional system fallbacks. The default `native-terminal` Cargo feature
enables the window. Use `--no-default-features` for a build without
graphical dependencies.

## Startup

Put root flags such as `--layout` before `terminal`, then the native
flags and name before `options`. Explicit options override the layout,
which overrides the configuration file.

```sh
yinz --layout compact terminal --create demo options --pane-frames false
yinz terminal demo options --help
```

The positional name selects the session. You can use `--session NAME`
before `terminal` instead. To name a session literally `options` and also
pass overrides, use
`yinz --session=options terminal --create options --pane-frames false`.

`yinz terminal --index 0` selects the first responding local session in
`yinz list-sessions` order. `--reverse` only changes the display order.
Omit the name, `--session`, `--create` and `--remote` with an index.

## Graphical apps in a pane

`yinz open COMMAND [ARGS]` starts one Wayland app on a private display.
A terminal window that shows the pane connects to the app, tells it the
pane's size and draws its pictures over the pane's content. Floating panes,
the command palette and messages cover the app as they cover text.

The app has the pointer while its pane has the focus and nothing covers the
app there. It then gets motion, all buttons, the wheel and the held modifier
keys, so `Ctrl` and the wheel do not resize text there. The pointer looks as
the app wants. The rest of the window works as without an app.

- **First click.** A click on an app without the focus only focuses its pane,
  with any button and modifier. If a menu or the palette is open, a click
  beside it closes that instead. The wheel does nothing there.
- **Drags.** The side that gets the press, the app or Yinz, also gets the
  motion and the release, wherever the pointer goes. An app that is hidden
  during a press is told that the pointer left, and nothing gets the rest.
- **Hidden text.** No click or drag over an app selects or copies the text
  behind it or opens a link there. A selection in the window that crosses an
  app has blanks for it. There is no right-click menu over an app.
- **Older apps.** One that an older `yinz open` started is drawn but gets no
  pointer input. Restart it to use the pointer.

The app has the keyboard while its pane has the focus. It gets the keys that a
terminal program in the pane would get, `Ctrl+c` included. Yinz keeps its own
shortcuts and modes. Use Locked mode to give the app those keys too. Where you
cannot see the app, `Ctrl+c` can [end it](#end-an-app-that-you-cannot-see).

- **Characters.** The app gets the character that you typed, from any layout,
  compose sequence or input method. Its own keymap is a US one, and a
  character that is missing there is added.
- **Window shortcuts.** In Locked mode the app also gets the shortcuts of the
  window: paste, copy, zoom, [text size](#text-size-of-one-pane) and
  [bookmarks](features/sessions.md). The window does not read the clipboard
  then. In the other modes it keeps these keys, and what it pastes does not
  reach the app. Use the app's own paste key, such as `Ctrl+v`, for
  [the shared clipboard](#clipboard-of-a-graphical-app). The window also keeps
  its shortcuts while the palette or another popup has the focus, so you can
  paste there, and in panes without an app.
- **Exceptions.** The keys that close or answer a notice of the window stay
  with the window: `Esc`, those of the SSH prompt and the recovery keys.
  Bookmark shortcuts that a notice mentions go to the app in Locked mode. A
  shortcut that you press just as the mode changes can still count for the old
  mode. If the session's server is too old to report the mode, the window keeps
  its shortcuts.
- **Whole keys.** Each key is pressed and released at once. A held key repeats
  as in a terminal, but the app cannot see that you hold it, as games need.
  The app gets no modifier as a key of its own, such as `Alt` for a menu, and
  no media keys.
- **Other keys.** Keys that you type before the app has its window wait for
  it. If no window shows the app in the focused pane within two seconds, as in
  a session that only a terminal is attached to, they are discarded. So is
  everything else that the app did not get, and no shell runs it later.
- **Terminal modes.** `yinz open` turns on raw input, the kitty keyboard
  protocol and bracketed paste in the pane's terminal, and restores the modes
  when it ends. It leaves the terminal alone in the background of a shell, and
  outside a pane or where no window can find the app. `Ctrl+c` still asks the
  app to close there. After `fg` the app gets its keys within a second. If
  `yinz open` is killed, run `reset`.

It needs Linux and the `native-terminal` feature. It works without a
desktop session, but it needs the keymaps in `/usr/share/X11/xkb` from
`xkeyboard-config` (`xkb-data` on Debian and Ubuntu). Set `XKB_CONFIG_ROOT`
if yours are elsewhere. libxkbcommon is part of the `yinz` binary here.
`--remote` is not supported. Run the command in a pane on that host.

Each terminal window checks at its start whether the machine can run such
apps. There is nothing to turn on, and the session it opens first does not
matter. If the check fails, the terminal works as usual and the
[log](#diagnostics) has the reason.

Windows and apps find each other as follows.

- **Connection.** `yinz open` waits at a socket named after its pane, in the
  private directory `.apps` beside the session sockets. Only windows of a
  local session look there. The pane must be detachable, which
  `detachable_panes` allows by default. Without the socket, the app runs
  unseen and the log says why.
- **One window.** When several windows show the pane, the one that you focus
  takes the app and keeps it until you focus another. If it closes or no
  longer shows the pane, a window that still does gets the app.
- **Pace.** The app draws its next picture after the window has drawn a
  frame with the last one. It waits while no window shows the pane.
- **Updates.** A running app keeps the `yinz open` it started with. If an
  updated window no longer understands it, the pane keeps its text and the
  log says to restart the app.

The pane shows its text, which is the app's name, in these cases.

- **Another size.** The app has not drawn the pane's current size yet. Yinz
  never scales or crops a picture. Many apps have a minimum size and stay
  hidden in a smaller pane. Enlarge the pane or make it fullscreen to see
  them. The log has both sizes the first time that an app answers with
  another size. A picture that a graphics card cannot hold stays hidden too,
  and the log says so.
- **Another window.** Another window of the session has the app. Focus this
  one to move it here, as "One window" above describes.
- **Header rows.** The pane has a subtitle or [pane tabs](features/workspace.md#put-several-plugins-in-one-pane)
  above its content.
- **Older session.** The session's server is older than the window and
  cannot say which panes have header rows. [Update](features/sessions.md#update-while-programs-run) it.
- **Windows without apps.** Windows of a remote session do not show the apps
  of `yinz open`, only [their own](#graphical-apps-of-a-window). `--record`,
  `--headless` and `--duration-secs` never show apps.

Where a picture is translucent, the pane's text shows through.

An app runs within these limits.

- **Apps.** The app must support Wayland and draw in shared memory.
  `DISPLAY` is unset, so it cannot fall back to X11. `XDG_SESSION_TYPE` and
  `QT_QPA_PLATFORM` are `wayland`. An app that allows only one copy hands
  over to a copy that already runs, on the desktop or in another pane, and
  the command ends.
- **Windows.** The app's window is asked to fill the pane at scale 1, or to
  be 1280 by 720 until a terminal window shows the pane. A second window is
  closed and popups, such as menus, are dismissed. The log records each.
- **Output.** What the app prints goes to the [Yinz log](#diagnostics), not
  to the pane. If the app fails after it starts, look there for the reason.
- **Exit.** The command exits with the app's status, or 128 plus the signal
  that ended it. Other processes in the app's process group end with it.
- **Close.** A closed pane, `SIGINT`, `SIGQUIT` or `SIGTERM` asks the app's
  window to close. An app without a window gets `SIGTERM`. After 1.5 seconds
  Yinz kills the app's process group.

If the app cannot start, the command exits with status 1 and prints the reason.

### Clipboard of a graphical app

The app shares the regular clipboard with the desktop, such as sway, and so
with desktop programs, terminal panes and other apps. Text, images and every
other type pass both ways unchanged. Copy and paste with the app's own keys,
such as `Ctrl+c` and `Ctrl+v`. In Locked mode the app gets all of those keys.
In other modes it does not get a key that Yinz uses itself. Buttons in the
app's window work too. Its menus, such as Edit or the one of a right click,
[do not open yet](#graphical-apps-in-a-pane).

- **Requirements.** The desktop needs the Wayland protocol
  `ext-data-control-v1` or `wlr-data-control-unstable-v1`. sway and other
  wlroots desktops and KDE Plasma have one of them. Some desktops, such as
  older versions of GNOME, have neither.
- **Which desktop.** `yinz open` connects to the one that `WAYLAND_DISPLAY`
  names in its pane. A pane has the environment that its session's server
  started with. If that started outside the desktop or before the last login,
  set the variable in the shell before you run `yinz open`.
- **Without one.** The app keeps a clipboard of its own, and the
  [log](#diagnostics) says why. The same happens when the desktop goes away
  while the app runs. What others copied there is then gone from the app. The
  app does not connect again, even if the desktop comes back. To share the
  clipboard of the new desktop, save your work and open the app again.
- **Focus.** As on any Wayland desktop, the app sees the clipboard and can copy
  only while it has the keyboard.
- **Order.** The last copy counts, wherever it was made. A program that never
  hands over what it copied holds up only the paste that asked for it, until
  something else is copied.
- **Privacy.** Yinz passes on the list of types and a pipe between the two
  programs. It does not read, keep or log what was copied.

What the app copied is gone when the app exits, unless a clipboard manager
saved it. Text that is only selected, as for a middle click, and drag and
drop stay inside the app.

### End an app that you cannot see

`Ctrl+c` and `Ctrl+\` ask the app to close, as they end other programs in a
terminal, in these cases.

- **Not drawn yet.** No window has drawn the app at the size of its pane. It
  starts slowly or has no window, its pane is too small, or only a terminal or
  a remote window shows the session.
- **Too small now.** A window drew the app before, but for two seconds its
  picture has been too large for the pane.
- **No window left.** A window drew the app before, and none that did is
  open. The app closes two seconds after the key, unless a window shows it by
  then.

Otherwise they are keys for the app. If its pane is hidden in an open window,
they are discarded like other keys. Closing the pane always ends the app.

## Graphical apps of a window

A terminal window can also run an app on its own computer and show it in a
pane of its session, which can be on another host. Each app has the display of
`yinz open`, with the same requirements and limits, in a detached process of
its own. No menu or command starts one yet.

Only the window's own code can start an app. A window shows one only if it
runs on the same computer for the session that the window shows. Nothing that
a session says starts an app or shows one of another session.

### The pane

- **Placeholder.** The session gets a terminal pane without a process. It
  shows the program's name and that the app runs on a client's computer.
  Everyone without the app sees only that: terminals, windows on other
  computers, watchers and the web app. The session discards what you type
  there, and no key or command starts anything in the pane.
- **Messages.** The window tells the session the app's ID and the program's
  name, never a path, a command or arguments. Only the windows that asked for
  an ID learn which pane it has. The session's server must be as new as the
  window's [app pane feature](#app-panes). If it is older, no app starts there.
- **Picture and pointer.** They follow the rules of
  [`yinz open`](#graphical-apps-in-a-pane), in local and in remote sessions.
- **Keys.** The app gets the same keys as one of `yinz open`, but directly from
  the window. The session gets only those that Yinz takes, so its host never
  learns what you type in the app. While panes are synced, the other panes do
  not get it either.
- **Paste.** Use the app's own paste key, such as `Ctrl+v`. While the app has
  the focus, `Ctrl+Shift+V`, `Shift+Insert` and a middle click in another pane
  paste nothing, so that the host does not get your clipboard. They still paste
  where Yinz takes text, as in the palette or a name. In Locked mode the two
  keys are for the app.
- **Fast typing.** After a key or a click that can change the mode or the focus,
  the window holds what you type until the session has handled it. It then goes,
  in order, to the pane that you typed it for. If the connection is lost
  or the window switches to another session first, it is dropped. A key that you
  hold down meanwhile repeats only once for each answer, so on a slow connection
  it repeats slowly and stops when you release it.
- **Silent session.** Bookmark, copy and zoom shortcuts of the window do not wait
  after a click. Where the app could get them in Locked mode, they wait for the
  session for up to 1.5 seconds and then work in the window. A bookmark shortcut
  waits as long for a paste before it, and a copy until that paste is done.
- **Older versions.** The session's server and the app must both have the
  [app keys feature](#app-keys). If one is older, the app gets no keys. The
  session gets all of them and discards what it does not use. An app that
  started before an update stays without keys until you start it again.
- **Return.** A window that comes back after a session switch, a lost
  connection or an update gets the same pane. It opens no second one, nor a
  new one for an app whose pane was closed meanwhile.
- **Close.** When anyone closes the pane, the window asks the app to close,
  and kills it after 1.5 seconds. That needs the session's confirmation that
  none of its tabs has the pane. A hidden pane or a lost connection closes
  nothing. When the app ends, its pane closes.
- **Layouts.** Saved and dumped layouts leave the pane out, and a tab that has
  nothing else. The panes beside it get its space there. A restored session
  has no placeholder, so the next window closes an app that still runs.
  Unsaved work in the app is then lost.
- **Notice.** The window says so when it closes an app although nobody closed
  the pane while the window was there: after such a restore, or if the session
  could not open a pane. `Esc` dismisses the notice.
- **Moves.** The pane moves between tabs as any other. It cannot move to
  another session, nor can its stack or its tab. [Update](features/sessions.md#update-while-programs-run)
  of the session takes it along, unless the new server is too old for it. The
  update is then refused before it changes anything.

### The process

- **Start.** The window starts its own program again, with its environment,
  also after an update has replaced the file. The process tells the window
  that the app runs, or why not. An app that no window could find would be
  lost, so without its socket and its record it does not start.
- **Lifetime.** The detached process does not depend on the window. It goes
  on when the window closes, restarts for an update or loses the session. It
  ends with the app, and the app ends with it, even if it is killed.
- **Record.** The app waits at a socket in the same private directory
  `.apps`, under a random ID such as `app-0123456789abcdef`. Beside it are
  the socket of its display and a record that only you can read. That holds
  the app's ID, the program's name and the session: its name, and the host
  as the window knows it. The app's arguments are not in the record, the log
  or any message to a session.
- **Session.** Each window of the session finds its apps through their
  records, after it starts, reconnects or restarts for an update. Sessions
  with the same name on different hosts stay apart. The record follows a new
  name of the session that a window sees.
- **After the end.** If the app ends while no window shows its session, the
  record stays. The next window of the session on this computer closes the
  pane and then removes the record.
- **Desktop.** The app is also asked to close when the desktop of the window
  that started it ends, as at a logout.
- **Clipboard.** The app shares [the clipboard](#clipboard-of-a-graphical-app)
  of that desktop while a window shows it with the focus, and copies and pastes
  with the same keys. Without [keys](#the-pane), as in an older session, only the
  buttons in its window do. Under X11 it has only a clipboard of its own.

This has some limits.

- If the record is lost, as after a restart of the computer, the placeholder
  stays until you close it.
- An app whose session you never open again runs until you close it or the
  desktop ends. If the window had no desktop, only the former ends it. This
  includes a session that ends while no window shows it. The app then closes
  with the next window of a session with that name.
- The host is the one that the window was given, such as an SSH alias. With
  another alias for the same machine, a window does not find the apps.
- A window that was opened through a forwarded socket and does not know its
  session's host has no such apps.
- If a session gets a new name while no window shows it, its apps stay with
  the old one.
- A command from another terminal acts on the client that typed last. What you
  type in an app does not count for that.
- If the detached process is killed, so is the app's first process. Any others
  that the app started only lose their display.

## Switch to a session on another host

In the command palette, open **Switch session** and choose **Connect to host…**.
Enter an SSH host name or alias and select **List sessions**. Check the host
shown by the native window. Press **Ctrl+Shift+Enter** there to allow SSH or
**Esc** to refuse. You can edit the host and try again.

Choose a running session and press **Enter** to switch. The window remembers
the host after it presents a live frame from that session. Listing sessions
alone leaves the remembered hosts unchanged.

## Startup errors

Invalid arguments exit with status 2. Other startup errors exit with
status 1 and go to stderr and the [client log](#diagnostics). With stderr redirected,
a graphical launch also shows a diagnostic window if the display works.
Press Esc or close it to exit. Unattended captures should use
`--headless` or `--duration-secs`.

| Symptom | Next step |
| --- | --- |
| Several sessions match | Pass a name after `terminal` or use `--session=NAME` before it. |
| Session missing | Add `--create` to start it. |
| Starting or unresponsive | Retry `yinz terminal -- NAME` in the same socket directory. A full macOS listener may refuse connections. |
| Socket unreachable | Check `YINZ_SOCKET_DIR`, path length and permissions. |
| Configuration or layout error | Run `yinz setup --check`. For a layout that needs more room, increase `--rows` or `--cols`. |
| Incompatible server | Update and restart it or use `yinz attach -- NAME`. |

### Restoring an exited session

`yinz terminal NAME` restores a saved local checkpoint. Press Enter in each
held pane to start its command. To run all initial commands immediately,
use `yinz terminal NAME --force-run-commands`. Put the flag before
`options`. It applies only to this restoration.

## Configuration and input

Edit the `terminal` block in `config.kdl` on the window's machine.
**Configuration…** in the palette saves **Window text**, **Window look**
and **Window behavior** on the session host. These machines may differ.
The following example shows available options. Omit any you want to inherit.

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
    background_image "~/Pictures/terminal.png"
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
    scroll_momentum true
    scroll_momentum_friction 2.0
    bookmark_swipe true
    bookmark_swipe_duration 200
    startup_mode "remember"
    macos_option_as_alt "none"
    open_links true
    middle_click_paste true
    remote_transport "ssh"
    quic_keep_alive_ms 5000
    predictive_echo false
}
```

### Saving and reloading

Files in `config.d/*.kdl` override individual fields in filename order.
At startup, Yinz skips invalid drop-ins and rejects an invalid main file.
An open window keeps its current settings until you fix or remove the
invalid file. Within a block, use each key once, including aliases.

Save changes to window settings. An unsaved `action reconfigure` that
changes a file-only setting rejects the whole fragment. For example,
toggle ligatures through the session's `config.d/yinz-managed.kdl`.

```sh
yinz --session work action reconfigure --write --kdl 'terminal { ligatures false; }'
yinz --session work action reconfigure --write --kdl 'terminal { ligatures true; }'
```

Later drop-ins can override the managed file. Each window watches its own
configuration, even when connected to a remote session. Save changes in
the window machine's `config.kdl` or `config.d/*.kdl` to apply them live.
The session also watches its files and can trigger a window reload.

#### Broken theme and layout files

`yinz setup --check` and the log identify broken files. Repair the file
or select another theme or layout.

- A broken theme file is skipped. Startup fails if the selected theme
  is then missing. A builtin of the same name can supply it. A reload
  keeps the working configuration, or applies other settings with a
  valid command-line theme.
- An unusable selected layout, swap layout or pane contents file can
  prevent startup or reload. The watcher retries after repairs.
- A broken layout in a `NewTab` or `OverrideLayout` binding disables that
  action. Using the binding reports the reason and skips later actions
  except `SwitchToMode`. A reconfigure introducing it exits 2 but still
  applies the rest and persists it with `--write`.

### Fonts and spacing

| Setting | Effect |
| --- | --- |
| `font` (alias `font_family`) | Regular family. The default is embedded Iosevka Term at 12 points. |
| `font_bold`, `font_italic`, `font_bold_italic` | Separate style families. An empty value restores the regular family's face. |
| `font_size`, `font_weight` | Size 3–384 points and integer weight 100–900 (default 400). Bold adds 300 up to 900. |
| `system_fonts false` | Only use embedded faces. Missing families and unavailable styles log a fallback. |
| `cell_width`, `line_height` | Multiply natural spacing by 0.5–3 (default 1). Change `font_size` to resize the glyphs. |
| `baseline_offset`, `underline_offset` | Integers from −64 to 64 logical pixels. Positive values move down. |
| `underline_thickness` | Add −64 to 64 whole logical pixels. Strokes stay inside the cell and at least one physical pixel thick. |
| `ligatures` (alias `font_ligatures`) | Programming ligatures, on by default. |

With system fonts enabled, each open window picks up newly installed
terminal, style, button and title families on the next config reload
that names them. If a family was missing, save the config again after
installation, even if the settings are unchanged. Saving again can clear
[temporary CLI overrides](features/configuration.md#try-a-setting-from-the-shell)
in the session. Restart the window to pick up a replacement font file
at the same cached path.

Use four-character OpenType tags, optionally prefixed with `+` to
enable or `-` to disable. Each list replaces the previous list. A bare
`font_features` clears it. Explicit tags override `ligatures` for that
feature. Unsupported tags have no effect.

```kdl
terminal {
    font_features "ss01" "zero" "-calt" "+dlig"
}
```

### Size and appearance

`startup_mode` accepts `"windowed"`, `"maximized"`, `"fullscreen"` and
`"remember"`. The CLI's `--startup-mode` overrides it. For each axis
of a new window, Yinz uses the first available size.

1. `--cols` or `--rows`
2. Cached physical size in `"remember"` mode
3. `initial_columns` or `initial_rows` (2–1000 cells)
4. 120 columns or 40 rows

The compositor may grant a different size. The initial layout must
fit 120×40 unless you override it with `--cols` and `--rows`.

At any window size, Yinz centers the columns inside the configured padding.
If the window leaves less than a cell to spare, the panes' edge colors fill
the sides and the status bar grows to use the remaining height. Without a
status bar, the last row's background fills the space below it.

| Setting | Effect |
| --- | --- |
| `padding` | Set all sides to 0–256 logical pixels (default 0). `padding_top`, `padding_right`, `padding_bottom` and `padding_left` win even over later shorthand. |
| `padding_balance true` | Split extra height between the top and bottom of the grid. By default it all goes to the bottom. |
| `padding_color` | `"background"` (default) uses the window background for configured padding. `"extend"` continues edge-cell backgrounds into that padding too. |
| `minimum_contrast` | Adjust displayed text toward black or white for a target ratio of 1–21 (1 disables adjustment). Stored colors stay unchanged. |
| `opacity` | Window opacity from 0 to 1 (default 1). Session `background_opacity` controls overlays separately. |
| `opacity_mode` | `"background"` (default) fades the default background. `"everything"` fades the whole scene including text and images. |
| `background_image` | PNG or JPEG file to show behind a fullscreen window while `opacity` is below 1. See [background image](#background-image). |
| `remote_background_images` | [Choose a picture by SSH host](#background-image) for remote sessions in this window. |
| `blur true` | Request compositor blur on macOS or Wayland with KDE blur support. X11 and Xwayland lack support. Blur is visible only through transparent areas. |

`notch_mode true` places fullscreen tabs around a known camera notch.
Rows may move closer together and clip accents. `tall_tabs true` gives
other fullscreen displays a similar full-width bar. Both wrap tab titles
over the rows and shorten only what does not fit. `+2` counts projects
that are left out.

On Asahi Linux, `appledrm.show_notch=1` exposes the notch area.
Set `notch_width` on unrecognized models. Both `notch_width` and
`notch_height` accept 0–1024 logical pixels.

#### Background image

Set `background_image` for a default picture or add `remote_background_images`
to pick one for each remote host. Both work in fullscreen with `opacity`
below 1 and either `opacity_mode`, even without a compositor. A lower
opacity makes the picture stronger.

```kdl
terminal {
    opacity 0.8
    background_image "~/Pictures/terminal.png"
    remote_background_images {
        mimir "~/Pictures/mimir.png"
        zeus "~/Pictures/zeus.jpg"
    }
}
```

Use the exact SSH destination you pass to `--remote` or choose in the
session picker, including any `user@` prefix. Quote addresses such as
`"192.0.2.1"` in KDL. With the settings above,
`yinz terminal --remote mimir` uses `mimir.png`. The picture follows the
active session when you switch hosts or return to a bookmark. Running
SSH inside a pane leaves the window's picture alone.

Local sessions and unlisted hosts use `background_image`. Omit it to
show pictures only on the listed hosts. An empty path such as `zeus ""`
turns off the picture for that host. A later `remote_background_images`
block replaces the whole list. Use `remote_background_images {}` to
clear it.

You can also edit **Window look → Remote background images** in the
configuration palette of a local session. Enter one `host=path` per line,
such as `mimir=~/Pictures/mimir.png`. The palette saves on the session
host. For a remote session, edit the file on the window's
machine. Saving a new image path updates the open fullscreen window.

Give a full path or one that starts with `~/`, on the window's machine.
The picture fills the window, keeping its proportions and cutting off
what doesn't fit. The side fills and the extra height of the status bar
show the picture with the same opacity as the cells they extend.
Photos follow the orientation their camera recorded.
Each side can have up to 8192 pixels. A replaced file appears when the
window next reloads its configuration or reopens. Set `background_image ""`
to clear a default picture from an earlier file.

If the picture doesn't appear, check the [log](#diagnostics). Windows
that aren't fullscreen still show the desktop.

### Hidden and minimized windows

Programs can [hear when nobody sees their pane](features/terminal.md#what-programs-can-display).
What counts as a hidden window depends on the platform:

| Platform | Hidden |
|---|---|
| macOS | Fully covered, minimized or on another space |
| X11 | Fully covered or minimized. Compositing window managers may not report a covered window. |
| Wayland | Never. Compositors do not tell Yinz, so the window always counts as visible. |

### Cursor, keyboard and scrolling

- `cursor_style` accepts `"block"`, `"bar"` or `"underline"`. Use
  `cursor_blink` to override program requests. `cursor_unfocused_hollow`
  defaults to a steady outlined block while unfocused. Hidden cursors
  remain hidden. On a wide character, every shape except the bar is as wide
  as the character.
- Set `cursor_trail false` to disable trails on large jumps.
- `macos_option_as_alt` accepts `"none"`, `"left"`, `"right"` or `"both"`.
- A trackpad scrolls by the lines your fingers moved, and a wheel notch by
  three lines. Full-screen programs get as many arrow keys, or one mouse report
  per trackpad line and one per notch. X11 reports trackpads as wheels, so they
  scroll three lines at a time there.
- `smooth_scrolling` animates reported scrollback movements by default.
  `scroll_animation_duration` accepts 1–1000 ms (default 100).
  Panes with their own text size jump instead of animating.
- `scroll_momentum` keeps the scrollback moving after a trackpad flick, and
  slows it to a stop (default true). `scroll_momentum_friction` says how quickly
  it slows down, from 0.5 to 10 (default 2.0). Both work without
  `smooth_scrolling`. A key, a click, another scroll or leaving the pane stops
  the movement. Programs that read the mouse, full-screen programs, plugins and
  apps in panes get none, and neither does a flick with `Ctrl` or `Alt` held.
  On a slow remote connection a short flick can stop at once, because momentum
  starts only after the session has reported movement.

  | Platform | Momentum |
  |---|---|
  | Wayland | Yinz generates it, because compositors leave it to the application. |
  | macOS | The system sends its own. These two settings change nothing. |
  | X11 | None. It does not report when fingers touch or leave the trackpad. |

### Links and clipboard

See [selection and copy shortcuts](features/terminal.md#text-links-and-the-clipboard).
`open_links false` disables Ctrl-click. The **Open URL** context action
still opens on the client.

To route session copies and middle-click paste through Linux PRIMARY,
set `copy_clipboard "primary"` on both the session host and the window's
machine. Set `middle_click_paste false` inside `terminal` to disable it.

On Linux, the window stays responsive while it reads CLIPBOARD or PRIMARY.
Keystrokes and later pastes wait in order. Each system paste read has a
three-second timeout and a **4 MiB** text limit. If the owner stalls or the
text exceeds the limit, Yinz logs a warning, skips that paste and resumes
queued input on the original connection.

The Linux window serves copies itself. A copy may disappear when the
window closes or restarts unless a desktop clipboard manager saves it.

### Session bookmarks and switching

Windows sharing a data directory store [numbered shortcuts](features/sessions.md#bookmark-a-session-in-a-native-window)
in `session-bookmarks.json`. A shortcut identifies a session by name and
local machine or SSH alias. It follows a rename unless the new name
already has a bookmark.

**Ctrl+Shift+1** always opens a session on the window’s own machine.
An existing local bookmark 1 keeps its name. Otherwise the window uses
its current local session. If you press the shortcut from SSH before
visiting a local session, the window chooses the first responding session
in `yinz list-sessions` order, or starts `local` if none is running.
Once assigned, the shortcut restores or creates that session by name
if it stops running.

If bookmark 1 was remote, it moves to 2. Each occupied shortcut in the
way moves one place, stopping at the first gap. If the chosen local
session already has a shortcut, its old number is available for the shift.

If there’s no room to move the remote bookmark, the window leaves the
file unchanged. Shortcuts 2–9 still work at their original numbers.
To make room, remove one in **Manage session bookmarks…** or press
Ctrl+Shift+Alt with its digit (2–9), even offline. For example, clearing
4 moves the old bookmarks 1–3 to 2–4 and leaves 5–9 in place.

Bookmark 1 stays reserved. Automatic removal of other bookmarks requires
two checks at least five seconds apart confirming the session is neither
running nor saved. Local checks also require matching socket and
session-info directories. **Could not verify**
keeps the shortcut.

A visited bookmark holds a background attachment, including the remote
connection. It receives output without constraining the tab size or
taking input. Removing the bookmark releases that connection.

Set `bookmark_swipe false` to skip the slide between live bookmarks.
`bookmark_swipe_duration` accepts 1–1000 ms (default 200). Input goes
to the destination as soon as the slide starts.

For fresh connections, the original session receives input until the
destination's first repaint. Finish pending pastes before switching.
Esc cancels an opening except during a
[QUIC contact warning](REMOTE_SESSIONS.md#when-the-tunnel-goes-silent).
See [switching hosts](REMOTE_SESSIONS.md#configuration-and-session-switching).

### Button font and depth

These settings affect tabs, tab groups, key hints, ribbons, palette
buttons and, with `pane_frame_style "titles"`, pane titles.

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

Positive depth raises a label, negative depth sinks it and 0 or `false`
draws it flat. `true` uses the font's stroke thickness. Label fonts
fit the existing cell layout. A blank title family uses the terminal font.

### Text size of one pane

[Pane shortcuts](features/terminal.md#resize-text) step through 50, 60,
70, 80, 90, 100, 110, 125, 150, 175, 200, 250 and 300% of the window's
font size. Reset restores the [plugin default](PLUGINS.md#default-text-size)
or 100% for a shell. The frame and title keep their sizes.

A plugin draws separately for each client. For a shell, the first window
to choose a size other than 100% controls the shared grid. Returning to
100%, resetting, detaching or leaving the tab passes control to the next
window in selection order. With no remaining choice the shell returns to
normal size. An empty tab keeps the last size.

With `max_agent_width` of 80 or more, the controlling window's measured
cell width determines the agent pane's width for all viewers. When space
allows, the pane widens or narrows to fit the configured columns, rounding
up to whole normal columns. It stops shrinking at 70% of its normal width,
also rounded up. With a limit of 110 and cells half as wide as normal,
the pane spans 77 normal columns and fits 154 agent columns.

[Pan a shared shell](features/terminal.md#pan-a-shared-shell) to see
a clipped area. For custom bindings, `PanPane` accepts `"Left"`, `"Right"`,
`"Up"` and `"Down"` and moves half a view. `FollowPaneCursor` resumes
tracking. These actions work in any mode.

Overlays, visible images, some panes under a cutout and panes too
small for a whole scaled cell use normal text. So do panes beyond the
window's 524,288 scaled-cell limit. The choice returns when the limit
clears. See [scaled panes](#scaled-panes).

### Pane `TERM`

New local native sessions set `COLORTERM=truecolor` and use
`/usr/bin/infocmp` to choose the first installed entry from `xterm-kitty`
and `xterm-ghostty`, falling back to `xterm-256color`. A newly created
remote session checks on its host unless the SSH login supplies a
nonempty `TERM` other than `dumb`.

A remote or Bubblewrap pane falls back to `xterm-256color` if it cannot
load the selected entry. Bubblewrap skips symlinked entries. For SSH
inside a pane, install the missing entry on the destination or set
this override on the session host before creating a new session.

```kdl
env {
    TERM "xterm-256color"
}
```

Programs can query capabilities through XTGETTCAP (`DCS + q`). Use
`TERM` or XTVERSION for the terminal name. Yinz leaves `TN` unanswered.

### Remote transport

New remote windows use `remote_transport "ssh"` by default. For QUIC,
set `remote_transport "quic"` on the window's machine. SSH still handles
startup. See [QUIC setup, fallback and recovery](REMOTE_SESSIONS.md#quic-tunnel).

#### QUIC keep-alive

The window reads `quic_keep_alive_ms` with the transport at launch or
host selection. Reconnection keeps both. See [interval limits](REMOTE_SESSIONS.md#quic-tunnel).

### Remote tab previews

When you use a next or previous tab shortcut or click a tab, a remote
window can show its last confirmed contents and tab bar while waiting
for the server. The window keeps up to three recent views within 96 MiB
of pixel storage. Resizing or reconnecting clears them.

A shortcut preview ends when the server acknowledges the key. A click
preview ends on the next frame or after half a second. The live view
may differ. Selection, copy and input still use the live session.

### Predictive echo

Set `predictive_echo true` locally to preview typing and Backspace on slow
links in interactive remote windows. Turning it off takes effect immediately.
Turning it on takes effect on the next connection. This requires a visible
cursor and a server with input acknowledgements. It stays off for local,
recorded and timed windows.

Prediction starts around a 60 ms round trip and stops below about 40 ms.
Normally it waits until the program echoes a letter after Enter, pointer
input or a control key. Recognized empty Claude or Codex composers can
preview the first letter. **Wait for password prompts before typing.**
A program may still echo while switching to hidden input.

Preview text may disappear or change. A dotted underline marks slow or
unanswered input. Even plain text may still await confirmation. Check
the line after reconnecting. Selection and copy use confirmed text.

## Diagnostics

Check `${TMPDIR:-/tmp}/yinz-$(id -u)/yinz-log/yinz.log` for font
fallbacks, clipboard binding, opacity and blur warnings.

See [recording a rendering problem](features/terminal.md#capture-a-rendering-problem).
`--record` also works in graphical windows. Start any named pipe reader
before the first repaint. A headless session switch exits nonzero.
For pane associations, open a local graphical window without `--record`
or `--duration-secs`.

Each captured frame starts with its little-endian u32 byte length.
Decode its payload with `yinz_types::structured_render::decode`. Inline
and chunked images replay from the capture. A shared image's temporary
file may disappear after acknowledgement or disconnect.

## Structured rendering protocol

See [render negotiation](../yinz-types/src/render_negotiation.rs) for
feature dependencies and [structured rendering](../yinz-types/src/structured_render.rs)
for the wire layout and decoder.

Attachments begin in ANSI mode. The server advertises revision 1 in
`Connected` on the same socket. A probe on a separate socket cannot
authorize negotiation. The server answers the viewer's offer before the
first native repaint. A window handles controls and host queries while
waiting. Input starts only after the repaint. A failed switch keeps the
source available.

When supported, `Connected` includes a 16-byte generation. The viewer
echoes it on its offer. Both sides tag subsequent messages and discard
mismatched generations. Each replacement starts fresh transfers. A late
ACK, resize or exit on the old connection affects only that attachment.

### Frame features and image media

The server writes v4. Native readers accept v2–v4. A revision-1
offer (client tag 45) and result (server tag 36) select features and
media per attachment. Native frames use server tag 35 and cumulative
acknowledgements (ACKs) use client tag 43. The legacy boolean profile
uses v4 with inline images and no shifts or scroll metadata. Changing
profiles requires a fresh attachment.

| Feature | Behavior |
| --- | --- |
| Geometry | Visible rectangles in paint order, clipping and input ownership. |
| Links | Cells reference a per-viewer hyperlink table. |
| Kitty and Sixel | Independently selected. Both require geometry and inline media. |
| Row shifts | Move retained cells before replacing rows in a delta. |
| Scroll metadata | Signed scrollback movement indexed by unchanged geometry for smooth scrolling. |
| Pane associations | Match terminals to supervisors when capturing interactive local windows and to find the apps in panes. |
| Pane headers | List the panes with a subtitle or pane tabs. Windows draw no app in them. |
| App panes | Open, find and close the panes of apps that run on the viewer's computer. |
| Locked mode | Report when the client enters or leaves Locked mode, in which an app gets the window's shortcuts. |
| App keys | Report which keys Yinz takes, so that the window can give the others to an app on its own computer. |
| Display cutout and cutout rows | Reserve columns on one or more rows around a camera notch. |
| Pane grids | Measured cells for individual panes. Enables compact bars, text scales, pane titles and tall tabs. |
| Input ACKs and echo reports | Track handled input and report predictive echo state. |
| Pointer leave | End hover when the pointer leaves the window. Drags continue. |
| Window visibility | Report when the window is hidden or minimized and when it shows again. |
| Wheel lines | Wheel events carry the lines a trackpad moved. An older server gets one plain event per three lines. |

Input ACKs count `Key`, `Text` and `Paste` messages from 1 per
connection, including rejected input. After 250 ms without newer
input, record 16 reports the latest completed count. It confirms
server handling even when a program has yet to respond.

Inline (media bit 1) carries image bytes on the connection and works across a
forward. Shared (bit 2) is an optional addition for Kitty RGBA on a proven local
attachment. A local viewer creates a private file in its canonical temporary
directory with two independent random tokens. It offers the directory, generated
basename and first token. The server checks the file under its own pinned
directory and returns the second token. Both peers validate the proof. A failed
probe selects portable output. A forwarded client always offers portable media.

Shared transfers stage Kitty uploads of at least 256 KiB under a
generated basename. The reader verifies the pinned directory, owner,
private permissions, regular file type and exact RGBA length without
following symlinks. Chunked media (bit 4) splits portable uploads across
ACK-paced frames. Smaller images travel inline when they fit. Readers
without shared or chunked support receive whole images. A failed live
read requires a fresh attachment.

### Pane and overlay composition

The geometry lists tiled panes, floating panes, overlay panes and screen
popups from bottom to top. A popup owns its border. A focused popup
takes input. A toast can cover content without taking input. Pinned
floats can remain visible when the floating layer is hidden.

### Panes with header rows

A subtitle or pane tabs take the first rows of a pane's content rectangle.
A graphical window on Linux offers `PANE_HEADERS` (bit 2097152) with geometry,
frame v4, in local and remote sessions. The server then adds record 18 to each frame that has such panes:
their `u16` indices in this frame's geometry, in ascending order. A frame
without the record has none. Without the feature the window cannot tell, so
it draws no apps.

### App panes

The same windows offer `APP_PANES` (bit 8388608) with geometry, frame v4. They
can then send client tag 60 with one of three requests about
[their apps](#graphical-apps-of-a-window), each named by its ID.

| Request | Effect |
| --- | --- |
| Open | Make the pane of an app, with the program's name. An app that has a pane, or gets one, keeps it. |
| Find | Replace the set of at most 256 apps that the window asks about. It has a number. |
| Close | Close the pane of an app that ended. |

Record 19 has the latest answer in every frame with geometry, and a new answer
causes a frame. It starts with the `u64` number of the last Find. Then each app has 16
bytes, in ascending order of the IDs: the `u64` ID, the kind, a zero byte, the
`u16` index of the pane in this frame's geometry and the `u32` terminal ID.
Kind 0 is a visible pane. Kind 1 is one that the frame does not show, and has
no index. Kind 2 means that no tab has one, and has neither. An app whose pane
the session is still making is left out. Watchers get no answer.

`Exit` says with `session_ended` that the session is over and not only this
attachment. The window then closes the session's apps. Older clients read a
normal exit.

### Locked mode

The same windows offer `LOCKED_MODE` (bit 16777216) with frame v4. Record 20
then says in one byte whether this client is in Locked mode: 1 if it is, 0 if
not. The first frame of an attachment has the record, and so does the next
frame after each change, which the server sends even if nothing else is new. A
frame without the record leaves the mode as it was. A client that gets no
frames for a while hears only the last mode. Each client has its own mode, also
in a mirrored session. Without the feature the window takes the mode as not
locked.

### App keys

The same windows offer `APP_KEYS` (bit 33554432), which needs `APP_PANES`. With
it the server says in record 21 which keys Yinz takes from a client that has an
app's pane in the session, also while another pane has the focus. The window
gives every other key to its app and does not tell the session about it. The
server finds the keys with the same rules as for a key that it gets.

Record 21 is JSON of at most 64 KiB. The first frame after the client gets such
a pane has one, and so does the next frame after each change, even if nothing
else is new. A frame without the record changes nothing.

| Field | Meaning |
| --- | --- |
| `handled` | The number of the last request that is done. The record accounts for all input before it. |
| `quoted` | The number of the last Quote that was in time, or 0. |
| `unsettled` | The focus has just come to an app. Another record with its keys follows at once. |
| `same_keys` | The keys are those of the last record. |
| `keys` | The keys that Yinz takes, see below. Without them, the session gets all keys. |
| `focus` | The ID of the app whose pane has the focus. |
| `plugin` | A plugin has the focus, and can move it after any key. |
| `menu` | A context menu is open. It is `Waiting` for its rows or `Ready`. |
| `hover` | A pane gets the focus when the pointer comes to it. |

In `keys`, `moving` lists the keys that can change the mode or the focus, and
`steady` those that change neither. `others` says what happens to any other key:
it goes to the `Pane`, Yinz takes it as `Text` for a name or a search, or `Yinz`
takes it for something else. `text` says whether Yinz takes text that is not
typed as a key, such as from an input method. `pair` says that a `Ctrl+g` in
Locked mode waits for its `g`.

Client tag 61 has one of three requests. Each has the next number, from 1. The
server handles it after everything that the client sent before, waits up to a
second for plugins that got some of that, and then reports the number.

| Request | Effect |
| --- | --- |
| Settle | None. The window sends it after input that can change the mode or the focus, and holds later keys until the number is reported. |
| Quote | The user typed the `g` after `Ctrl+g`. If it was in time, the app gets one `Ctrl+g`. If not, the window treats it as any other key. |
| Interrupt | The user typed another key, which the request does not name. It ends the `Ctrl+g`, or closes the context menu. |

[Input ACKs](#frame-features-and-image-media) do not replace this, as they come
only 250 ms after the newest input and do not count clicks.

### Scaled panes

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
already has in the same epoch.

With `PANE_TEXT_SCALES`, the window reports metrics for all 13
[text sizes](#text-size-of-one-pane). The server uses the matching
cell dimensions and scale index. Without it only compact and normal
sizes are available. `Tab::sync_pane_grids` reevaluates eligibility
after layout changes on each render.

#### Shared geometry and input

A shell has one grid. Each viewer gets a crop or blank margins. Overlays
take input first. Mouse, selection and links use the displayed cells
plus that viewer's pan offset. Grid events include pane identity,
geometry epoch and metric revision so stale mappings can be rejected.

### Graphics composition

Kitty placements and Sixel slices are clipped to visible content.
Occlusion by a floating pane, overlay or popup can split an image.
Kitty animation is client-driven. Changing the displayed raster
invalidates cached copies. Sixel stays inline and carries no residency.
A full repaint restores all visible images.

### Full snapshots and incremental frames

A new attachment, profile change, resize, presentation change or display
clear starts a baseline. It resets cells, clusters and graphics and
includes every visible row, margin and link mapping. A full repaint
also resets the hyperlink table. Baselines carry no shifts or scroll
metadata.

A delta applies shifts before changed rows. If a moved rectangle
doesn't fit or intersects an overlay, that recipient gets rows instead.
A viewer that falls behind can miss intermediate frames while others
stay current. Its next repaint catches up.

Watchers receive ANSI output. The watcher pass replays the followed
client's view and the changes consumed by the regular pass. When the
regular pass moved rows, watchers need every affected row because their
stream carries no row shifts. See the [screen render loop](../yinz-screen/src/screen/render.rs).

### Unicode cells, clusters and hyperlinks

A cell retains up to 32 code points. Combining marks and joiners attach
to the preceding cell when one exists. Code points with independent
width keep their own cells. Kitty placeholders become styled blanks
with image coordinates handled separately.

Each viewer has up to 255 hyperlink IDs, keyed by OSC 8 ID and URI or
URI alone. URIs longer than 65,535 bytes fall back to plain text.
Full repaints supply every mapping in use. Deltas send changed entries.

### Pacing, budgets and cleanup

| Per viewer | Limit |
| --- | --- |
| Outstanding frames | Four or the bytes acknowledged in 200 ms, clamped to 32–256 KiB. Checked before building a frame, so one frame can exceed the byte allowance. |
| Portable chunked media per frame | Initially 64 KiB. Adapts to 500 ms of acknowledged traffic, clamped to 16 KiB–2 MiB. If an ACK takes longer and the estimated 500 ms budget is below 64 KiB, use 200 ms of traffic for the next allowance. Sixel is excluded. |
| Shared media allowance | 8 MiB per frame. |
| Staged transfers and files | 128 MiB total, up to 100 MiB per image. A viewer with a proven shared directory can retain 256 entries. Chunked transfers use only the first 32 slots. |

When a viewer exhausts the media budget, images wait. If all viewers
are behind, the screen defers rendering that tab. Clipboard messages
and notifications still travel separately. On disconnect the server
releases outstanding transfers. A crash can leave `yinz-native-image-*`
files in the temporary directory.

### Sequence, withdrawal and oversized frames

ACK a frame only after applying it and every earlier frame on the same
attachment. Copy any data needed later before the ACK releases staged
files, even if GPU drawing is still pending.

A transfer receives an increasing ID on its first chunk. Abandoning it
earlier frees its lease immediately. After that, the lease lasts until
the viewer acknowledges the final chunk and residency, a cancellation
or a clear, or disconnects.

Stale and duplicate ACKs release nothing. Future ACKs are rejected.
Withdrawal identifies the last emitted sequence. Apply and acknowledge
that prefix or close the connection to abandon it.

An allocation or encoded envelope over 64 MiB ends native output to
that viewer. The writer drains preceding frames, sends an ordered error
and closes its write side while accepting ACKs. A broken stream or
30 seconds without write or ACK progress during a sealed drain abandons
it. Other viewers continue.

## Native restart

### Release updates

**Update Yinz…** installs the latest stable release. **Update Yinz
including prereleases…** selects the highest version including
prereleases. Interactive graphical `yinz terminal` windows, local and
remote, participate in both and in [source updates](SOURCE_UPDATES.md#native-windows).
The successor takes over the original client.

Embedded, headless, recording and duration-limited windows do not
participate. Neither do older builds without the required restart support.

| Channel | If a window cannot participate |
| --- | --- |
| Stable | Preparation disconnects it. Reopen it after the update. |
| Prerelease | Close or upgrade it before retrying. |
| Local source | Detach it before retrying. No installation is published. |

### Remote windows

The replacement must support remote native restart. Before exec, the
window detaches and closes its SSH forward or QUIC helper. The successor
opens a new connection with the recorded SSH alias, environment and
transport and attaches only to the running remote session. A same-named
local session cannot take its place. If recovery cannot reconnect,
reopen with `yinz terminal --remote HOST -- SESSION`.

### Native restart recovery

If the coordinator reports `RecoveryRequired`, correct the reported
failure first. Run these commands on the **session host**. Replace
ORIGINAL with the client ID in the recovery message and CURRENT with
the reconnected window's client ID from the list.

```sh
yinz --session SESSION action list-clients
yinz update --resume-client ORIGINAL --client CURRENT --session SESSION
```

The coordinator reuses its journal and requests a fresh grant. A new
attempt supersedes a stale holder. A retired record needs no launch.
Renaming the session after the update prevents recovery from that record.

### Verified resume inputs

The launcher stores the window's identity, geometry, zoom, colors and
fonts in a private v4 record. The original and backup bind the update,
client and forward and rollback executables. Each attempt gets a fresh
sequence and grant. Records are single-link 0600 files in a 0700
directory, opened without following symlinks.

The window writes the record before requesting the 30-second grant.
The successor acknowledges its first repaint before promotion. The
destination then authorizes consumption. The consumption marker
reaches disk before the original is unlinked. Rollback uses the pinned
original executable and a new attempt.

### Real-process acceptance

`src/unit/native_restart.rs` drives real server migration and exec with
the `native_restart` example as a display-free window. Test-only hooks
hold the successor before admission or after Consume,
interrupt marker processing or inject an exec failure. The Linux desktop
suite adds real windows and clipboard checks on private Wayland and
Xwayland displays.

```sh
cargo x test -- -p yinz -E 'binary(yinz) & test(/^live_update::tests::client_update_real::native_restart::/)' --no-tests fail
cargo x test -- -p yinz -E 'test(/^live_update::tests::client_update_real::native_switch::/)' --no-tests fail
```

On Linux the example is also the app that `yinz open` runs in these tests.
They show it in such windows through updates, detaches, renames and moves,
and type in it.

```sh
cargo x test -- -p yinz -E 'test(/pane_app_/)' --no-tests fail
```

Apps [of a window](#graphical-apps-of-a-window) have tests of their own. The
example starts them in place of the window's code, and the real `yinz` is
their process. Some use a session behind the test suite's stand-in for SSH.

```sh
cargo x test -- -p yinz -E 'test(/detached_app_|app_pane_/)' --no-tests fail
```

The Linux clipboard and restart suites start private headless desktops.
Install `sway`, `Xwayland`, `wl-clipboard` and `wtype`. Tests that compare
screenshots need `grim`. The source update fixture also uses `strip` from
binutils. The third command runs only the tests of the
[clipboard of apps](#clipboard-of-a-graphical-app), which the second one
includes. The last one runs the tests of `yinz-display`, which try both
protocols against a desktop of their own.

```sh
cargo x test -- -p yinz --test native_terminal --run-ignored only -j 4 -E 'test(/native_clipboard_/)' --no-tests fail
cargo x test -- -p yinz --run-ignored only -j 2 -E 'binary(yinz) & test(/^(live_update::tests::client_update_real::restart_desktop|desktop_fixture)::/)' --no-tests fail
cargo x test -- -p yinz --run-ignored only -j 2 -E 'binary(yinz) & test(/(pane|detached)_app_.*clipboard/)' --no-tests fail
cargo x test -- -p yinz-display --no-tests fail
```

## Upstream source

The rendering, font, input, frame codec, and graphics-consumer code is adapted
from the Zellij checkout at commit
`c8585459c37186fae1321727ad8dd4c96480ef41`. The upstream MIT license and individual
font licenses are retained under `yinz-native-terminal/`. Session startup,
configuration integration, and structured frame production use Yinz's existing
crate boundaries and IPC transport.
