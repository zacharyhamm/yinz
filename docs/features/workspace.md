# Panes, tabs and layouts

[All features](README.md) · [Sessions](sessions.md) · [Native windows](terminal.md)

A **pane** holds a shell, a command or a plugin. A **tab** arranges panes
you want to see together. A **tab group** collects related tabs and
remembers which one you last used.

Try a split with the [default shortcuts](../../yinz-config/assets/config/default.kdl).
Press `Ctrl+p` to enter Pane mode, release both keys, then press `r`.
A new shell opens on the right. Press `Alt+Left` to return to the first shell.

The tables below write that split as `Ctrl+p`, `r`. Most actions return
to Normal mode automatically. When cycling focus, moving or resizing,
repeat the second key as needed, then press `Esc` to return to your shell.

The status bar shows shortcuts for the current mode. Hover for more hints
or click **New Pane** or **Floating**. If a program needs a Yinz shortcut,
press `Ctrl+g` to lock the keyboard to the program. Press it again to unlock.
See [keyboard modes and shortcuts](configuration.md#keyboard-modes-and-shortcuts).

## Arrange panes

| Task | Keys from Normal mode |
| --- | --- |
| Let Yinz place a new pane | `Alt+n` |
| Split right or down | `Ctrl+p`, then `r` or `d` |
| Add a pane to a stack | `Ctrl+p`, `s` |
| Focus a neighbor | Hold `Alt` and press an arrow or `h`, `j`, `k`, `l`. Left and right can cross tabs at the edge. |
| Cycle focus | `Ctrl+p`, `p` |
| Return to the last pane | `Ctrl+p`, `;` |
| Move a pane | `Ctrl+h`, then arrows or `h`, `j`, `k`, `l`. Use `Tab` to move forward or `p` to move back. |
| Grow or shrink | `Alt+=` or `Alt+-` |
| Resize one side | `Ctrl+n`, then `h`, `j`, `k`, `l` to grow left, down, up or right. Use uppercase to shrink. |
| Rename | `Ctrl+p`, `c`, type a name, then `Enter`. Press `Esc` to undo. |
| Toggle fullscreen | `Ctrl+p`, `f` to keep the bars or `Ctrl+p`, `Shift+f` to hide them |
| Toggle pane frames | `Ctrl+p`, `z` |
| Close the pane and its program | `Ctrl+p`, `x` |

**Tiled panes** divide the available space. A **stack** lets several panes
share a tile. Focus an entry to expand it below the list. The other programs
keep running. Yinz can also [stack panes when there's too little room to split](../CLI_CAPABILITIES.md#where-a-new-tiled-pane-opens).

**Floating panes** sit above the tiles and work well for a scratch shell.

- `Alt+f` shows or hides the tab's floating panes. It opens one if there are none.
- `Ctrl+p`, `e` switches the focused pane between floating and tiled.
- `Ctrl+p`, `i` pins a floating pane so it stays visible when you hide the
  others. Repeat to unpin it.

### Run a temporary command

From a shell inside Yinz, try either command. The first opens a floating
shell. The second runs `top` in place of your current shell.

```sh
yinz run --floating --width 70% --height 60% --close-on-exit -- sh
yinz run --in-place --close-on-exit -- top
```

Exit the shell or quit `top` to return. Omit `--close-on-exit` to keep
the result on screen. Once the command exits, `Enter` reruns it, `Esc`
opens a shell in its directory and `Ctrl+c` closes the pane.
Add `--start-suspended` to wait for `Enter` before the first run.

Use `--floating --overlay true` to let a pane cover the tab and its bars.
Use `--floating --modal true` to keep focus on the overlay until it closes.

## Work with several panes

Press `Alt+p` to mark or unmark the focused pane. Press `Alt+Shift+p` to
toggle automatic marking as you move focus. With the mouse, `Alt`-click
a pane frame or hold `Alt` and drag across panes.

The **Group actions** overlay shows how many panes you've marked.
Press `Tab` to move the overlay or choose an action.

| Key | Action on the marked panes |
| --- | --- |
| `s` | Stack them |
| `f` or `e` | Float them or return them to the tiled layout |
| `b` | Move them to a new tab |
| `l` or `r` | Move them one tab left or right, creating a tab if needed |
| `c` | Close them |
| `Esc` | Clear the selection |

**Synchronized input applies to the whole tab**, even if you marked only
a few panes. Press `Ctrl+t`, `s` to start or stop sending keystrokes to
all panes, including floating panes and hidden members of stacks. Check
the recipients before typing passwords or running commands. A layout
can exempt a pane with `exclude_from_sync=true`.

## Organize tabs and groups

Try one group per project, with a tab for editing and another for services.
Click a tab or group in the tab bar, or scroll over the bar to switch tabs.
In Tab mode, repeat `Left`, `Right` or `Tab` as needed, then press `Esc`.

| Task | Keys from Normal mode |
| --- | --- |
| New tab | `Ctrl+t`, `n` |
| New group with its own tab | `Ctrl+t`, `g` |
| Rename the tab | `Ctrl+t`, `r`, type a name, then `Enter` |
| Previous or next tab | `Ctrl+t`, then `Left` or `Right` |
| Last-used tab | `Ctrl+t`, `Tab` |
| Jump to a position in the group | `Ctrl+t`, then `1` through `9` |
| Move the tab left or right | `Alt+i` or `Alt+o` |
| Move the pane to its own tab | `Ctrl+t`, `b` |
| Move the pane to an adjacent tab | `Ctrl+t`, then `[` or `]` |
| Switch groups | `Alt+Shift+h` or `Alt+Shift+l` |
| Move the pane to the previous or next group and follow it | `Ctrl+t`, then `{` or `}` |
| Close the tab and its panes | `Ctrl+t`, `x` |

Set `tab_groups false` to see all tabs in one row. Use
[stable group IDs](../CLI_CAPABILITIES.md#tab-groups) in scripts.
You can also [move panes and tabs between sessions](sessions.md#move-running-work).

## Use the mouse and open files

- **Focus.** The first click on an unfocused pane just focuses it. Enable
  `mouse_click_through` to pass that click to the program or
  `focus_follows_mouse` to focus on hover.
- **Move and resize.** Drag a tiled pane edge to resize it. Drag a floating
  frame to move it or `Ctrl`-drag its edge to resize it. `Ctrl`-scroll resizes
  the pane under the pointer. Set `pane_frame_style "full"` for borders
  on all sides.
- **Open the menu.** Right-click to split a pane, move it to a new tab,
  copy a URL or duplicate an agent. If a program takes the click, try
  the frame. By default Yinz keeps the menu available over agents.
- **Follow a path.** `Alt`-click a highlighted path like `./src/main.rs:42`
  to open the file at that line. Directories open in a file browser.
  For a web address, choose **Open URL** to open it on the client machine.

### Find a file

Press `Alt+e` to open the fuzzy file picker (requires `fzf`). In a Git
repository it lists tracked files and untracked files that Git doesn't
ignore. Elsewhere it uses `find`. [Customize the picker](plugins.md#customize-a-file-picker)
to choose a viewer by file extension.

For a sidebar file browser, run `yinz -l strider`. Type to filter, use
`Up` or `Down` to select and `Enter` to open a file or directory. Press
`Left` to go up. `Esc` clears the filter, then the selection. With nothing
selected, `Enter` opens a shell in the current directory.

## Find and copy output

Press `Ctrl+s` for Scroll mode. The default buffer holds up to 10,000 lines
per pane, fewer for unusually long lines. Adjust `scroll_buffer_size` to
change the limit.

| Task | Keys in Scroll mode |
| --- | --- |
| Scroll by line | Mouse wheel, `Up` or `Down` |
| Scroll by half a page | `u` or `d` |
| Scroll by page | `PageUp` or `PageDown` |
| Open the scrollback in your editor | `e`. Exit the editor to return to the pane. |
| Start a search | `s`, type a term, then `Enter` |
| Return to the latest output and Normal mode | `Ctrl+c` |

In Search mode, press `n` or `p` for the next or previous match. Toggle
case sensitivity with `c`, wrapping with `w` and whole words with `o`.
Press `Ctrl+c` to return to the latest output.

If your shell marks commands with OSC 133, use `[` and `]` in Scroll or
Search mode, or hold `Alt` and scroll, to jump between prompts. In either
mode, `m` selects the command at the top of your view and its output.
To copy just the last completed command's output, press `Ctrl+s`, `c`
from Normal mode.

When a shared shell is larger than your view, you can
[pan in Scroll and Search modes](terminal.md#pan-a-shared-shell).
Panning affects only your view. Searching and jumping to a prompt move
the shared scrollback.

### Select text

- **Mouse.** Drag in a focused terminal. Double-click for a word or
  triple-click for a logical line or a shell-marked command and its output.
  Releasing the button copies and clears the selection by default.
  For manual copying, set `copy_on_select false` and use **Copy** in the
  menu or bind the `Copy` action.
- **Keyboard.** Press `Ctrl+p`, `v`. Extend the selection with arrows or
  `h`, `j`, `k`, `l`. Use `o` to adjust the other end, `Enter` to copy or
  `Ctrl+c` to cancel.
- **Native window.** If a program handles mouse input, hold `Shift` while
  dragging to [select locally](terminal.md#text-links-and-the-clipboard).

Yinz normally asks attached terminals to set the clipboard via OSC 52.
Choose `copy_clipboard "primary"` for the primary selection where supported,
or use `copy_command "wl-copy"` to pipe the text to a program on the
session host.

**Yinz saves clipboard history without automatic pruning.** This includes
copies made through Yinz and OSC 52 writes from programs in your panes.
Read about [clipboard storage](../CLI_CAPABILITIES.md#clipboard-history)
before copying sensitive data.

## Save and reuse layouts

Open the palette with `Ctrl+Alt+p`.

- **Layouts…** lets you preview a layout, open it in new tabs or apply
  it to existing tabs. **Overriding a layout can close panes you leave out.**
  Check which panes to keep before applying it.
- **Save session as layout…** captures this tab or the whole session.
- **Import layout…** lets you preview KDL before saving.

Set `default_layout` to choose a [starting layout](../../yinz-config/assets/layouts/).
Try `default` for tab and status bars, `compact` for one bottom bar,
`classic` for a two-line status bar or `strider` for a file browser.
Use `disable-status-bar` to hide the status bar.

Press `Alt+[` and `Alt+]` to cycle through **swap layouts** for running
panes. The [default swaps](../../yinz-config/assets/layouts/default.swap.kdl)
include columns, a grid, stacks and floating arrangements. Set
`auto_layout false` to stop Yinz from rearranging panes as their number
changes.

### A reusable review tab

Save this as `review.kdl` and run `yinz -l ./review.kdl` from a Git
checkout. Inside Yinz it adds a tab. Outside it starts a session.

```kdl
layout {
    default_tab_template {
        pane size=2 borderless=true { plugin location="tab-bar"; }
        children
        pane size=1 borderless=true { plugin location="status-bar"; }
    }
    tab name="Review" {
        pane split_direction="vertical" {
            pane name="Shell" size="60%" focus=true
            pane name="Changes" command="git" start_suspended=true exclude_from_sync=true {
                args "status" "--short"
            }
        }
    }
}
```

The shell on the left gets focus. Press `Alt+Right` to focus **Changes**,
then `Enter` to run `git status --short`. Press `Enter` again to refresh it.

The template puts each tab's contents at `children`. Integer sizes reserve
cells. Percentages divide the space. Vertical splits make columns and
horizontal splits make rows. You can nest splits, use `stacked=true` for a
stack, add a `floating_panes` block or set `cwd` on a layout, tab or pane.
A sibling `review.swap.kdl` can define alternate arrangements.
Review commands and plugins before loading a shared layout.

### Put several plugins in one pane

Give a tiled or floating pane its own tab strip with `tabbed=true`.
Each child needs a name and a plugin. The `selected` index starts at zero,
so this pane opens on **Files**. Children can't be commands, stacks or
nested tab strips.

```kdl
layout {
    pane tabbed=true selected=0 {
        pane name="Files" { plugin location="strider"; }
        pane name="Settings" { plugin location="configuration"; }
    }
}
```

Click a label to load its plugin. For keyboard navigation, bind
`FocusPaneTabs`, `PreviousPaneTab` or `NextPaneTab`. With the strip focused,
use `Left` and `Right` to highlight a label, `Enter` to open it, `Esc` to
return to the content or `r` to retry a failed load. You can also
[group plugin launches in an overlay](../PLUGINS.md#overlay-plugin-tabs)
with `overlay_tab_plugins`.
