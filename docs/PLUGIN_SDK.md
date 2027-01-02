# Rust plugin development

## Rust SDK

Build the standalone pane below or try the [workspace clock](PLUGINS.md#rust-clock).
The CLI bundles the clock files in `yinz plugins docs guide`.
To read this chapter offline, run `yinz plugins docs sdk | jq -r .content`.

### Start outside the workspace

Use stable Rust. In an empty directory, save this as `Cargo.toml`.

```toml
[package]
name = "hello-yinz"
version = "0.1.0"
edition = "2024"

[dependencies]
yinz-plugin-sdk = { git = "https://github.com/zacharyhamm/yinz", rev = "7aa908c1fa5fc98b49c4f8ace2b27bfba0640511" }
```

This revision reports SDK version `0.1.3`. Verify that your Git server
publishes the revision before distributing the package. To use a sibling
checkout instead, replace the dependency with
`yinz-plugin-sdk = { path = "../yinz/yinz-plugin-sdk" }`.
Use the matching checkout for APIs newer than the pin.

Save this as `src/main.rs`. The SDK owns stdin and stdout. Use `host.log`
for diagnostics. Return a complete frame from `render` (empty clears it).

```rust
use yinz_plugin_sdk::{Capabilities, Host, Plugin, run};

struct Hello;
impl Plugin for Hello {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true, ..Capabilities::NONE
    };
    fn render(&mut self, _: usize, _: usize, host: &mut Host<'_>) -> String {
        format!("Hello, client {}", host.actor().id)
    }
}
fn main() -> Result<(), yinz_plugin_sdk::Error> { run(Hello) }
```

Save `plugin.kdl` beside `Cargo.toml`.

```kdl
runner "exec"
command "./target/release/hello-yinz"
pane
```

From that directory in Yinz, build, check and open the pane.

```sh
cargo build --release &&
    yinz plugins check ./plugin.kdl &&
    yinz action launch-or-focus-plugin "file:$PWD/plugin.kdl"
```

Expect `Hello, client` and the client ID. This runner omits discovery,
so skip `--handshake`. Commit `Cargo.lock` and rebuild with `--locked`.
After a successful build, run `yinz plugins reload ./plugin.kdl`.
See [offline builds](../yinz-plugin-sdk/DEPENDENCIES.md) in the repository.

### Transport and upgrades

The standalone pin above uses JSON v1. In this checkout, `run` advertises
`yinz-postcard/1` and `yinz-postcard-messages/1` automatically on stdio.
A matching host normally selects [individual message revisions](PLUGIN_POSTCARD.md#independent-message-selection).
Released hosts check the first capability before the second. Both are required for the upgrade.
Shared plugins with `Capabilities::pipe` and their workers stay
on JSON v1 so they can send named command replies up to 32 MiB.
A JSON-only host can still send Initialize directly. Keep
using the same hooks, commands and typed replies on either path. The SDK
owns negotiation for each parent and named worker. Even raw commands
must satisfy the selected command and reply models.

Test with a real host after upgrading the SDK. The in-process Harness
does not exercise subprocess negotiation. Check `yinz plugins log TARGET`
for each role's codec and generation. Rebuild and reload after changing
a runner. To pin the SDK to JSON, set `YINZ_PLUGIN_FORCE_JSON=1` in its
launch environment before reload. The same setting on the server suppresses
offers to all runners. See the [frame budgets](PLUGIN_POSTCARD.md#frame-budgets)
and [rollback procedure](PLUGIN_POSTCARD.md#diagnostics-and-rollback).

### Hooks and calls

`run` negotiates v1 and initializes one mutable instance. Advertise only
implemented optional hooks (render, pipe, palette, web). Read immutable
initialization data from `host.context()` and the current client and optional
attachment generation from `host.actor()`. Key shared view state by attachment
and release it in `retire_client`. Allow delivery and cleanup before `load`.
Load receives a string map. A normal return marks the plugin loaded even
with work pending. An initial render request survives until the first Tick.
Return true from `update` or `pipe`, or call `host.request_render()` for changes.

`host.command(PluginCommand::GetPluginIds)` selects a `TypedReply`.
`host.get_plugin_ids()?` extracts its model. Choose `call_raw` for a typed
command with opaque success JSON or `raw_json` for JSON both ways. A denial
or malformed success consumes the callback. Report it without resending.
See `yinz plugins docs protocol` for [results](PLUGIN_PROTOCOL.md#typed-synchronous-replies).
For example, the clock subscribes before RunCommand and checks the later
RunCommandResult by context. Acknowledgement alone says nothing about exit.

To change key bindings from a draft the user has been editing, send
`PluginCommand::RebindKeysGuarded` with `ExpectedBindings::from(&mode_info)`, where
`mode_info` is the one the draft was planned from. The reply is a `RebindOutcome`.
A `Conflict` changed nothing, so refresh the draft and let the user try again. An
error leaves the outcome unknown. The command needs the `Reconfigure` permission.
Before offering a chord such as Ctrl+Shift+A, check
`mode_info.capabilities.kitty_keyboard`. Only `Some(true)` means the client can send it.

### Context menu entries

Grant `permissions "PublishContextMenuEntries"` in the manifest. In
`load`, subscribe and register a row with the builtin right-click menu.

```rust,ignore
use yinz_plugin_sdk::{ContextMenuEntry, MenuPaneType, StatusAudience};

host.subscribe_context_menu_activations()?;
host.put_context_menu_entry(ContextMenuEntry {
    id: "share".into(),
    label: "Share".into(),
    audience: StatusAudience::Actor,
    priority: 5,
    pane_type: Some(MenuPaneType::Terminal),
    has_selection: Some(true),
})?;
```

In `update`, match `Event::ContextMenuEntryActivated(id)`. The callback
runs under the client that chose the row and supplies only the local ID.
Use `None` for either condition to match all values. Publish the same ID to
replace the row or call `host.remove_context_menu_entry("share")` to withdraw it.
See [limits and delivery rules](PLUGIN_PROTOCOL.md#context-menu-entries).

### Status segments

With the matching checkout and the `PublishStatusSegments` manifest grant,
a parent plugin can publish a single line during Load.

```rust
use yinz_plugin_sdk::{Error, Host, StatusAudience, StatusSegment, StatusStyle, StatusTarget};

fn publish(host: &mut Host<'_>) -> Result<(), Error> {
    host.subscribe_status_activations()?;
    host.put_status_segment(StatusSegment {
        id: "jobs".into(),
        audience: StatusAudience::Actor,
        target: StatusTarget::Session,
        priority: 10,
        text: "3 jobs".into(),
        style: StatusStyle::Emphasis,
        actionable: true,
    })
}
```

Handle `Event::StatusSegmentActivated(id)` in `update`. The host sets
`host.actor()` to the client that activated the segment. Put the same
ID again to replace it or call `host.remove_status_segment("jobs")`.

A renderer with `ViewStatusSegments` calls `host.subscribe_status_segments()`.
On each `Event::StatusSegments(rows)`, replace the displayed rows for
the current actor, including when the list is empty. With the additional
`ActivateStatusSegments` grant, pass the selected row's handle to
`host.activate_status_segment(handle)`. Keep handles with their attachment
and use the latest snapshot even when only a handle changed.

See the [publisher](../example-plugins/rust-plugin-examples/src/bin/status-publisher.rs)
and [renderer](../example-plugins/rust-plugin-examples/src/bin/status-renderer.rs)
for complete examples. Run the publisher with `shared true` and open the
renderer as a pane. Press `s` to subscribe. Press `a` to activate the
indicated button. After a replacement or withdrawal, press `p` to retry
the previous handle and see how the host responds. Use unmodified keys.

### Rust command palette

The [standalone greeting example](../yinz-plugin-sdk/src/unit/consumer/examples/palette.rs)
uses default features. Grant the parent plugin `ReadApplicationState` and
set `palette: true` in `Plugin::CAPABILITIES`.

#### Managed providers

Call `palette::register(host, id, title, root)` from a parent hook. The first
successful registration routes all palette messages through the SDK for
the driver's lifetime. Use `Root::Static` with reusable `Choice::new` actions
or `Root::Dynamic(Source::new(...))` for discovery. Return `Outcome::Actions`
from a source. Read `request.query` and `request.context.viewport` on refresh.
Use `Source::on_close` to release resources. A choice can return a
`Page::Actions` with columns, cells and a nested source, a `Page::Form`
with a submit closure, or a `Page::Text` inside `Outcome::View`. Form actions
and submissions receive `request.values`. Return `Outcome::Complete` for a
notification with an optional page.

The pinned SDK (0.1.3) supports `Outcome::Complete` and columns with
`header`, `width` and `max_lines`. This checkout also supports the following.

- `Outcome::Return` closes pages above `to` (an open page's
  `request.scope().view`) and refreshes it with search and selection intact.
  Optionally set `notification` or open a `view` on top. For a new query
  after Return, the palette asks twice and displays the second answer.
  Refresh cached rows when the same query repeats.
- Set `explains` on the last `Column` to move the highlighted row's description
  below a narrow table. Tables with rows omit empty columns.

`Err` keeps the view open. Start a form error with a field label to focus
that field. Use `Error::Message(text)` for user-facing text or
`map_err(Error::into_user)` to strip SDK and host prefixes. The SDK removes
terminal controls and caps errors at 2,048 characters.

Move the request into a command, sleep or other deferred callback and
return `Outcome::Pending(task_id)` with its fresh ID. In the callback call
`request.finish(host, result)` to settle or chain another pending task.
The SDK restores the initiating actor. At most 4,096 operations can wait
across all providers, including suspended picks. Replacing an identical
actor and scope cancels the previous operation. Use `request.cancelled()`,
`on_cancel` and `remove_hook` for local cleanup. Already dispatched commands
may continue after cancellation. Execute callbacks can suspend and resume
with `request.suspend(host, bool)` or close early with `request.close(host)`.
Settlement resumes a suspended execution before replying. Early close
preserves feedback after dismissal and suppresses the returned page. In this
checkout a shared plugin's closed request also survives a detach. Its callbacks
keep the departed actor and its notification goes to the history if nobody is
attached. Close before starting work that must finish.

Handles belong to the registration, opening and full client attachment.
Release forgets named handles. Dismiss clears one opening and disconnect
revokes that attachment's handles and work, except closed requests. Keep
the registration token to call `registration.unregister(host)` while live. BeforeClose and unload clear
local providers and work. A skipped lifecycle delivery discards matching
state without running guest cleanup hooks.

Grant `MessageAndLaunchOtherPlugins` for **Browse…** on managed file and
directory fields. The SDK preserves drafts on cancellation and passes
through picker errors. See the managed example in the crate docs.

In tests, script the host commands with `testing::Harness::expect` and use
`register_provider`, `discover`, `execute`, `choose` and `submit`. The last
two take the index of a recorded reply in `commands()`.

#### Raw providers

Register with `host.palette_register(id, title, registration, static_actions)`.
Manage handles and release messages yourself. Call
`host.palette_unregister(registration)` to withdraw before unload. During
unload the host rejects palette commands and removes providers itself.

In `Plugin::palette` decode each JSON delivery once with
`palette::decode(message, host)`. Return on `None` (already logged).
Answer `Discover` and `Execute` with `host.palette_reply(scope, Ok(reply))`
or `host.palette_reply(scope, Err(reason))`. In this checkout,
`Reply::Return { to, notification, view }` works like `Outcome::Return`.

Only pending `Execute` supports `host.palette_suspend(scope, suspended)`
or `host.palette_close(scope.clone())`. After closing early, reply on the
original scope for completion feedback. The host ignores any returned view.
All five calls acknowledge receipt with `Result<(), Error>`. The host may
still release invalid handles. Report failures once without resending.

Pass an ID, label and `palette::Input` settings to `text`, `directory`,
`multiline`, `number`, `file` or `key`. Even an empty help or error string
selects an input for text and directory. Use `choice` with a list of options
and an optional default (otherwise the first option). Each constructor
validates one field. The host checks the complete form for unique IDs,
at most 16 fields and the 256 KiB reply limit.

The raw `file` and `directory` constructors provide text entry. For browsing, add
your own form action and grant `MessageAndLaunchOtherPlugins`.

**`Reply::Fields` replaces all text values.** Omitting a field clears its
text, so returning just the selected path can erase an unrelated draft.

1. Save the scope and the complete `values` map from the Browse action's
   `Message::Execute`. Call `host.palette_suspend(scope.clone(), true)`
   before starting `host.pick`.
2. On `Ok(Some(path))`, replace only the value for the browsed field in the
   saved map. On `Ok(None)` (cancellation), leave the map unchanged.
3. Resume with `host.palette_suspend(scope.clone(), false)` before calling
   `host.palette_reply(scope, Ok(Reply::Fields { values }))` with the full
   map. If the picker fails to start or returns an error, resume first
   and reply with `Err(reason)` on the same scope.

Use `palette::sanitize` to expand tabs and remove terminal escapes and controls
while preserving newlines. Apply `palette::escape_literal` to protect literal
content in Markdown. Neither helper requires the optional renderer.

### Deferred work and workers

Move owned data into one-shot callbacks. Share mutable state with
`Rc<RefCell<_>>` and release borrows before callbacks run. `host.defer`
queues work on this turn. The SDK snapshots matching waits before ordinary
delivery and drains live callbacks afterwards in queue order with a fresh
Host for each original actor. Nothing runs between calls. Reserve context
key `yinz.sdk.request` and ID prefix `yinz.sdk:`. Only private permission
completions resolve permission waits. Parent callback errors surface once
on the next call if it arrives, skipping its hook. `host.cancel(id)` revokes
a callback and cancels an open picker. Other external work can continue.
In `unload` use `await_unload` for command, web or timer tasks that must
delay cleanup. Interruption can cut cleanup short.

#### When cleanup runs

On reload, unload or detach, save state in `Event::BeforeClose` (if
subscribed) or `unload`. They run once in that order. Shared instances
survive detach. An active call gets three more seconds, as does
`BeforeClose` on detach. `unload` gets two seconds including awaited
work. Workers stay available through cleanup. Crashes, failed loads,
timeouts or shutdown can skip hooks.

#### Newer hosts

The current SDK substitutes `Action::NoOp` for unknown actions, preserving
the rest of the event. It skips unreadable events and logs once per event
name. Malformed calls still terminate the plugin. For older SDK versions,
the host substitutes `NoOp` itself.

#### Timers

Use `host.sleep_with_result` when an accepted wait needs a terminal outcome
for a later host timer refusal. A `WaitSetupError` returns immediately without
invoking the callback. Its variant identifies whether preparation (including
subscription) or the initial `SetTimeout` exchange failed. A wake or a recoverable
rearm error reaches the callback under the original actor. An accepted wake
at or before the deadline keeps the wait pending after a recoverable refusal.
Canceling the handle revokes either queued outcome.
Transport failure still ends the exchange.

#### Named workers

Register factories in `Plugin::register_workers` before Ready, for example
`workers.register("echo", || Echo)`. Match the manifest names. A nonempty
roster enables `workers`, `describe` and `describe-names` in each process.
`Plugin::pane` defaults to the render capability. Override it for a
conditional pane. Without workers the SDK omits discovery, so skip
`--handshake` and use a static check and live launch.

Subscribe to `CustomMessage` before calling `Host::post_worker`. Reply with
`Host::post_plugin` under the job's actor. Return `Job::Complete` or bind
one fresh task with `Job::Pending(id)`. The next job waits for that task
to finish or be revoked. Independent waits can outlive the job.
`Worker::event` runs before matched callbacks, which retain their original
actors. Hook and callback errors are logged in the same turn. See the
[compiled example](../yinz-plugin-sdk/src/lib.rs) and
[worker lifecycle](PLUGIN_RUNNERS.md#worker-role-operations).

### Frames and helper equivalents

Enable the [`ui` feature](../yinz-plugin-sdk/DEPENDENCIES.md) for
[widgets](../yinz-plugin-sdk/src/ui.rs) or `markdown` for widgets and
CommonMark. Both default off. `render` receives rows then columns.
A viewport takes columns then rows. Shared viewers can have different
[pane sizes](PLUGINS.md#default-text-size). Cache layouts and hit regions
by full actor and clear them in `retire_client`. `GetCellPixelSize` reports
the client's frame cell even in a scaled pane.

Text without a color uses the session theme's foreground and background, and
ANSI 0–15 use its [terminal palette](TERMINAL_COLORS.md). A theme change recolors
these in the last frame without another render. Components and explicit colors
keep the colors they were drawn with. If you use them, subscribe to `ModeUpdate`
and return `true` from `update` when `style.colors` changes.

- Use `serialize_text`, `serialize_table`, `serialize_ribbon`,
  `serialize_nested_list` or their `_with_coordinates` variants. Buttons
  and labels have `serialize` methods.
- Draw forms with `Form::render_buffer_in_viewport` and dialogs with
  `Dialog::render_buffer`. Call `ui::finish_frame(host, buffer)` once on the
  final buffer. It keeps the cursor for `None` or sends `ShowCursor` with
  `null` for `Some(None)` and `[x, y]` for `Some(Some((x, y)))`. Handle
  errors without retrying.
- Use `ui::markdown::render` or cache `parse` results and `wrap` on resize.
  Apply `style_text` to visible lines before serialization. For plain text
  use `ui::text::sanitize` and `wrap`. Width and truncation respect graphemes.
- For each image send `png_transmit_sequence` then `place_image_sequence`
  once per client, including after reconnect. Include `image_row` on every
  render for each row, with a cursor move for explicit placement.

#### Widget input

Keep the form or dialog in plugin state. Subscribe to `EventType::Key`
and `EventType::Mouse` in `load`. Forward the full gesture, including
holds, release, hover and wheel events, to `form_event` or `dialog_event`.
Use `FormEvent::should_render()` to redraw. Rendering records hit regions.
Give `Select` and `Combo` at least two rows for a visible choice.

Redraw when `set_options` or `set_suggestions` changes a list. Until then,
clicks on old choices are ignored and Enter requests redraw with
`FocusMoved`. Press Enter again to confirm or Esc to dismiss.

For an editor, pass `input_event` the prompt and one-row `Rect` used to
draw its `viewport`. A missed click returns `InputAction::NoAction`.
Moving the caret by click starts a new undo group.

#### Deferred frames

Override `Plugin::render_frame`. Return `Frame::Ready` for a fallback or
bind a fresh task with `Frame::Pending` and call `Host::finish_frame` in
its callback. The SDK returns a same-call completion immediately. Later
completion requests redraw. Independent callbacks can request another
redraw in the same call. Until completion the host sees the published
fallback for that attachment and size or `Unchanged`.

Resize cancels size-bound work but keeps fallbacks. An open picker
retains its original actor and callback. After a resize the SDK runs
that callback once, discards its frame text and requests a new render.
Save the selection in plugin state. To draw status while browsing,
start the picker on user input independently of the frame.

### Guard a pane against closing

`SetPaneCloseGuard` refuses requests to close a terminal pane, for example
while an agent in it is still working. It needs `ChangeApplicationState`.

```rust
h.command(C::SetPaneCloseGuard {
    pane_id,
    reason: Some("Agent is still working".into()),
})?;
```

Update the reason or pass `None` or blank text to withdraw. Yinz strips
line breaks and controls. Set the guard after `PaneUpdate` shows the pane.
The host ignores missing panes. A stale guard can block a close and a
late guard can miss one.

A refusal shows the lowest guarding plugin ID and its reason. Every guard
must clear before close. A CLI close fails. Plugin close commands can
reply `null` even on refusal. Subscribe to `PaneClosed` for confirmation.
In-place replacement and layout overrides can also trigger it. Hidden or
retained panes stay open, except hidden tabs of a discarded pane unless
the layout retains their kind.

Guards block key, CLI, web, agent and plugin closes, including indirect
closes through a sibling or editor. A hidden guarded terminal blocks
closing its tab or group. Exceptions include loading tabs, held panes,
process exit, signals, session shutdown, layout overrides, replacement,
transfer and `--max-panes` eviction.

A plugin's `CloseSelf` still unloads it. In a multipane its guarded neighbor
stays open. A plugin standing in for a guarded pane restores that pane.

Reload, crash or unload removes guards. Use a shared background plugin
to keep them across client disconnects.

### Key layers

`SetInputLayer` needs `InterceptInput` and `RunActionsAsUser`. It binds
keys for `host.actor()` without changing user settings. Each binding maps
a key sequence to actions. An empty action list consumes the sequence.

This plugin switches layers on a `command` or `insert` pipe. In command
mode, press Ctrl+x then b to return to the last focused pane.

```rust
use yinz_plugin_sdk::{json, Capabilities, Error, Host, Json, PipeMessage, Plugin};

struct Modal;
impl Modal {
    fn enter(&self, mode: &str, host: &mut Host<'_>) -> Result<(), Error> {
        let id = host.get_plugin_ids()?.plugin_id;
        let key = |bare: Json| json!({"bare_key": bare, "key_modifiers": []});
        let ctrl_x = json!({"bare_key": {"Char": "x"}, "key_modifiers": ["Ctrl"]});
        let bind = |keys: &[Json], actions: Json| json!({"keys": keys, "actions": actions});
        // Sends `name` to `pipe` below for the client that pressed the key.
        let call = |name: &str| {
            json!([{"KeybindPipe": {
                "name": name, "plugin_id": id, "launch_new": false, "skip_cache": false
            }}])
        };
        let layer = match mode {
            "command" => json!({"swallow_unmatched": true, "bindings": [
                bind(&[key(json!({"Char": "h"}))], json!([{"MoveFocus": {"direction": "Left"}}])),
                bind(&[key(json!({"Char": "l"}))], json!([{"MoveFocus": {"direction": "Right"}}])),
                bind(&[ctrl_x, key(json!({"Char": "b"}))], json!(["FocusLastPane"])),
                bind(&[key(json!({"Char": "i"}))], call("insert")),
                bind(&[key(json!({"Char": "q"}))], call("off")),
            ]}),
            "insert" => json!({"bindings": [bind(&[key(json!("Esc"))], call("command"))]}),
            _ => Json::Null,
        };
        host.raw_json(json!({"SetInputLayer": {"layer": layer}}))?;
        Ok(())
    }
}
impl Plugin for Modal {
    const CAPABILITIES: Capabilities = Capabilities { pipe: true, ..Capabilities::NONE };
    fn pipe(&mut self, message: PipeMessage, host: &mut Host<'_>) -> bool {
        if let Err(error) = self.enter(&message.name, host) {
            host.log(&format!("key layer: {error}"));
        }
        false
    }
}
```

Use `get_plugin_ids` to address `KeybindPipe` to this instance. The server
waits up to one second for the handler before reading the next key.

**Resolution.** Layers apply in Normal mode only. Nested sessions, pasted
text and input method commits bypass them. Configured bindings, including
empty ones, win on the first key. Menus, the palette, interceptors and a
focused overlay, floating plugin or in-place replacement take precedence
over layers. A normal tiled plugin receives only keys that pass through.
With `default_mode "locked"`, layers apply after unlock and plugins cannot
intercept unbound keys there.

Search layers newest first. The first match wins. A layer with
`swallow_unmatched` also blocks older layers and drops unmatched keys.
Otherwise unhandled keys follow normal routing. On legacy keyboards
Ctrl+J may arrive as Enter unless the user bound Ctrl+J.

**Sequences.** A prefix consumes the key and waits indefinitely. An
unmatched continuation is dropped and cancels the sequence. Continuations
bypass user bindings. Menus, the palette and interceptors leave pending
sequences intact. A focused dialog, nested session, mode change or removal
of the last layer cancels them. Each step uses the current layers. Several
plugins can share a prefix unless a newer layer binds it outright or
swallows unmatched keys.

Provide an exit from a swallowing layer. With default bindings Ctrl+g
switches to Locked mode. During a sequence it may take a second press.

**Lifetime.** Each instance and its workers share one layer per client.
Replacing it preserves its priority. Setting `null` removes it, even if
already absent. The layer ends on disconnect, reload, unload or crash.
After a restart, install it again.

Yinz refuses the whole change for missing permissions, a detached client,
an empty key sequence, duplicate bindings (including `A` and `Shift a`),
or a sequence that is another's prefix in the same layer. A null reply
confirms application. A timeout leaves the outcome unknown.

### Porting Scheme plugins

Move initialization to `Plugin::load` and event handling to `Plugin::update`.
Declare host permissions in the manifest and test the port with the Harness
before launching it. See the [clock staging steps](PLUGINS.md#rust-clock).

| Retired Steel API | Rust SDK |
|---|---|
| `yinz-declare-pane` | Manifest `pane` plus `render: true` in `CAPABILITIES` |
| `yinz-command` | `Host::command` or `Host::raw_json` |
| `yinz-request-render`, `yinz-log` | `Host::request_render`, `Host::log` |
| `yinz-sleep`, `yinz-wait-for-permissions` | `Host::sleep` with a Duration, `Host::wait_for_permissions` |
| `yinz-palette-register`, `yinz-palette-unregister` | `palette::register`, `Registration::unregister` |
| Steel palette callbacks | `palette::{Choice, Source, Form, Request, Outcome}` |
| Steel palette form fields | `palette::{text, directory, multiline, number, file, key, choice}`. Managed forms include **Browse…**. |
| `yinz-markdown-escape`, `yinz-text-sanitize` | `palette::escape_literal`, `palette::sanitize` |
| `yinz-ui-fuzzy-filter`, `yinz-ui-list-window` | `ui::fuzzy_filter`, `ui::list_window` with the `ui` feature |
| `yinz-register-workers` | `Plugin::register_workers` |
| `yinz-post-worker`, `yinz-post-plugin` | `Host::post_worker`, `Host::post_plugin` |
| `yinz-wait-for-event` | No general wait helper. Subscribe and match in `update`. |

### Test without a session

In a standalone package, enable `test-support` on the same SDK dependency
for `testing::Harness`. Use the following in `Cargo.toml` for the Git pin.

```toml
[dev-dependencies]
yinz-plugin-sdk = { git = "https://github.com/zacharyhamm/yinz", rev = "7aa908c1fa5fc98b49c4f8ace2b27bfba0640511", features = ["test-support"] }
```

For a checkout, replace `git` and `rev` with the same `path` as the normal
dependency. Keep `test-support`. Add the test below to `src/main.rs` and
run `cargo test`. No runner or Yinz session is needed.

```rust
#[test]
fn delivers_input() -> Result<(), yinz_plugin_sdk::Error> {
    use yinz_plugin_sdk::{*, testing::{Harness, parent}};
    struct Keys;
    impl Plugin for Keys {
        fn update(&mut self, _: Event, host: &mut Host<'_>) -> bool {
            host.command(PluginCommand::Write(vec![255])).unwrap();
            true
        }
    }
    let mut h = Harness::start(Keys, parent())?;
    h.expect(PluginCommand::Write(vec![255]), TypedReply::Unit(()))?;
    let actor = Actor { id: 4, generation: None };
    let result = h.update(actor.clone(), Event::InputReceived)?;
    assert!(result.render_requested);
    assert_eq!(h.commands()[0].call.actor, Some(Some(actor)));
    h.verify()?;
    Ok(())
}
```

Script replies in order. Drive ticks and deliveries explicitly. For sleep,
advance the frozen clock and deliver Timer. `verify` checks results and
script consumption. For expected failure inspect `Finished.value` and use
`verify_script`. This mock does not prove live permission grants. In the
checkout use `cargo x test -p rust-clock` for the Harness.

See [plugin tests](PLUGIN_TESTING.md) for session coverage.

## Adding a section

Use the SDK from this checkout. The introductory Git pin lacks
`yinz_plugin_sdk::web`. This example adds `#/s/lab` to the builtin
`yinz:web` app. Put the built `lab` executable alongside this `plugin.kdl`.

```kdl
name "lab"
version "0.1.0"
runner "exec"
command "./lab"
permissions "RunCommands"
```

Load one shared instance in `config.kdl` so the section survives detach.

```kdl
load_plugins {
    "file:/absolute/path/lab/plugin.kdl" { shared true; }
}
```

In `src/main.rs`, register in `load` and answer requests in `web`.

```rust
use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    json, web::{Request, Response, Section}, Capabilities, Host, Json, Plugin,
};

struct Lab;
impl Plugin for Lab {
    const CAPABILITIES: Capabilities = Capabilities { web: true, ..Capabilities::NONE };
    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        if let Err(error) = host.register_web_section(Section {
            id: "lab".into(),
            label: "Lab".into(),
            module: "main.js".into(),
            directory: "web".into(),
        }) {
            host.log(&error.to_string());
        }
    }
    fn web(&mut self, request: Json, host: &mut Host<'_>) {
        let sent = Request::parse(&request).and_then(|request| {
            let response = match request.section() {
                Some(("lab", [path])) if path == "status" => {
                    Response::json(200, &json!({"ready": true}))
                },
                _ => Response::json(404, &json!({"error": {"code": "not_found"}})),
            };
            host.respond_web(request.id, response)
        });
        if let Err(error) = sent {
            host.log(&error.to_string());
        }
    }
}
fn main() -> Result<(), yinz_plugin_sdk::Error> { yinz_plugin_sdk::run(Lab) }
```

Create `web/main.js` beside the manifest. The app calls `mount` when
the user opens the section.

```js
export function mount(element, ctx) {
  ctx.api.get(`/api/plugins/${ctx.section.id}/status`).then((reply) => {
    element.textContent = reply.ok ? "Ready" : "Unavailable";
  });
}
```

- **`/static/plugins/lab/` is public.** Keep secrets out of `directory`.
  Yinz reads files at registration under the [asset limits](PLUGIN_PROTOCOL.md#authenticated-http-transport).
  Register again or reload to publish changes.
- `/api/plugins/lab` and its subpaths require sign-in. `request.section()`
  returns the ID and decoded segments. To reply later, keep `request.id`
  and call `respond_web` before `deadline_ms`.

The app allows eight sections total. IDs start with a letter and use
1–32 lowercase letters, digits or hyphens. Labels allow 1–32 characters,
no controls and no blank labels. The module must be a `.js` file inside
`directory` with a URL of at most 256 characters. Agents refreshes the
section list automatically. Reload an open section page to see changes.

The first plugin to claim an ID can replace its section. A failed
registration changes nothing. Reload withdraws files and answers pending
requests with `503`. The ID stays reserved with `503` and `Retry-After: 5`
until re-registered in `load`. Completing load frees unused IDs. Crashes
and failed reloads keep them until reload or stop.

Without the builtin app, valid registrations succeed silently. Older
hosts can refuse the command. Log the error and continue.

### Linking an agent card to a section

To show a link for a pane with metadata
`{"swamp.issue":{"id":3618,"status":"triaged"}}`, add
`"ReadApplicationState"` to the manifest's `permissions` line alongside
`"RunCommands"`. In the example above, call this after successfully
registering `lab` in `load`.

```rust
use yinz_plugin_sdk::web::{AgentCard, AgentCardField, AgentCardLink, AgentTimeline, CardAction, EventAction};

if let Err(error) = host.register_web_agent_card(AgentCard {
    id: "issue".into(),
    section: "lab".into(),
    key: "swamp.issue".into(),
    label: vec![
        AgentCardField { prefix: "#".into(), field: "id".into() },
        AgentCardField { prefix: " · ".into(), field: "status".into() },
    ],
    badge: true,
    link: Some(AgentCardLink { page: "issues".into(), field: "id".into() }),
    inspector_label: Some("Lab".into()),
    action: Some(CardAction { id: "inspect".into(), label: "Check issue".into() }),
    timeline: Some(AgentTimeline {
        run_link: true,
        event_field: Some("note".into()),
        action: Some(EventAction {
            id: "comment".into(), label: "Draft comment".into(), assistant_reply: true,
        }),
    }),
}) {
    host.log(&error.to_string());
}
```

Yinz shows **#3618 · triaged** separately from the agent's state. Following
the link opens `#/s/lab/issues/3618`. The section receives `issues/3618` in
`ctx.route.path`. The card itself still opens the agent. Set `link: None`
with `inspector_label: None` and `run_link: false` for a label without
navigation. Use `badge: false` for plain text.

Use `timeline: None` to omit Timeline links and notes. To show the link in the Timeline
toolbar and **Reviewed** beside event 42, include the exact live run ID
and event revision in the same pane metadata object.

```json
{"swamp.issue":{"id":3618,"status":"triaged","run":"codex:abc",
  "events":[{"revision":42,"note":"Reviewed"}]}}
```

The [Timeline rules](PLUGIN_PROTOCOL.md#timeline-links-and-notes) exclude
unverified runs and grouped tools. Set either `action` to `None` for display only.

Choose only fields that signed-in users may see. The host applies the
[mapping and size limits](PLUGIN_PROTOCOL.md#agent-card-mappings) to the
live list. The [external fixture](../yinz-plugin-sdk/src/unit/sections.rs)
uses this mapping without any per-agent plugin calls.

### Adding an Inspector tab

Set `inspector_label` on a linked card to show a tab beside **Info**.
The card ID identifies the tab within your plugin. Keep the ID stable
across agents and reloads. Use `None` to keep just the existing placements.
The host checks the live section, permissions and conversation. Include
the exact `run` in your annotation when the agent has a recorded run.
For an agent without a run, omit `run` or set it to null.

Export `mountInspector` alongside `mount` in the registered module.
The example below uses the [fixture's discussion endpoint](../yinz-plugin-sdk/src/unit/sections.rs).
Your plugin supplies both the pane association and the response.

```js
export async function mountInspector(element, ctx) {
  const reply = await ctx.api.get(`/api/plugins/${ctx.section.id}/${ctx.route.path}`);
  if (ctx.signal.aborted) return;
  if (!reply.ok) throw new Error("Discussion unavailable");
  for (const text of [reply.data.description, ...reply.data.comments]) {
    const paragraph = document.createElement("p");
    paragraph.textContent = text;
    element.append(paragraph);
  }
  return () => element.replaceChildren();
}
```

`ctx.route.path` is the card's path. `ctx.inspector` contains `card` (the
local mapping ID), `agent` (`id`, `kind`, `session_id`) and `run` (ID or null).
These are display context. Check authorization independently on any
plugin endpoint. Render into the supplied element and keep it usable at
280 px. Leave focus where the user put it.

Yinz mounts the selected view on demand and keeps it across routine polls.
A changed selection, link or registration gets a new mount. Hiding the view
aborts `ctx.signal` and requests through `ctx.api`. Check the signal after
awaiting work. Return a cleanup function or an object with `unmount()`
to remove listeners, timers and subscriptions. A mount that finishes after
dismissal gets its cleanup called immediately. See the
[fixture module](../yinz-integration-tests/tests/fixtures/web-sections/main.js).

### Handling agent actions

In `Plugin::web`, parse the request with `web::Request::parse`. Check
`request.agent_action` before handling ordinary section routes. The host
supplies the card and action IDs, agent ID, provider kind and conversation
(`session_id`). Use `request.section()` for the section and the usual
`auth` and `client` for the caller. A card action has no `event`.

For example, handle the first click on **Draft comment** like this inside
a handler returning `Result<(), Error>`.

```rust
if let Some(action) = &request.agent_action {
    if action.card == "issue" && action.id == "comment" && action.comment.is_none() {
        if let Some(reply) = action.event.as_ref().and_then(|event| event.reply.as_deref()) {
            return host.respond_web(request.id, Response::comment_draft(reply));
        }
    }
}
```

An event action receives the selected run, revision and event kind.
`assistant_reply: true` restricts it to assistant messages and results.
Only the initial invocation includes that exact retained reply. With
`false`, other eligible events can offer the action and no text is supplied.

**Post comment** sends a second invocation with the edited `action.comment`.
Check your own permissions and destination, then save only on this explicit
submission. Answer with a JSON success or an HTTP error with
`{"error":{"message":"…"}}`. The app renders the message as text and keeps
the draft on failure. Cancel sends nothing. See the
[fixture handler](../yinz-plugin-sdk/src/unit/sections.rs) and
[wire contract](PLUGIN_PROTOCOL.md#agent-actions).

### Sections in a custom app

A custom web app (`web { plugin … }`) supplies its own sections, and plugins
cannot add to them. Serve the frontend at `/static/` and each section's files
below `/static/plugins/<folder>/` with `HttpAssets`. List the sections in the
page configuration:

```json
{"sections": [{"id": "lab", "label": "Lab", "module": "/static/plugins/lab/main.js"}]}
```

Serialize the complete configuration into
`<script type="application/json" id="yinz-config">…</script>` before the module
script on both `/` and `/login`. Escape literal `<` in the JSON as `\u003c` so
a value cannot end the script. Publish each HTML page with `HttpPublish` as in
[the Rust site fixture](../yinz-plugin-sdk/src/unit/site.rs). The app receives
every authenticated request, including those below `/api/plugins/`. The limits on
the ID, label, URL and number of sections are the same.

See [web navigation](WEB.md#what-the-app-offers) for how users reach a section.

## Pane metadata

Each terminal or plugin pane carries a shared map of string keys to JSON
values. Choose a qualified key such as `swamp.issue`. With
`ReadApplicationState`, read `metadata` through `GetPaneInfo` or `PaneUpdate`.
Plugins with `ChangeApplicationState` can set or remove entries. A managed
agent launch can supply initial entries. Metadata follows the pane across
moves and session restore.

The whole map, including keys and punctuation, must fit in **64 KiB** of
compact JSON per pane. Each entry value can be **32 levels** deep. Its
outermost value counts as level one and each array element or object value
adds a level. The session budget is **4 MiB** across panes. A write that
exceeds a limit fails and leaves the previous entries intact.
