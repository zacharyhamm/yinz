# Plugin SDKs

## Rust SDK

For a working pane, open `yinz plugins docs guide` at [Rust clock](PLUGINS.md#rust-clock).
The installed guide ends with its manifest, Cargo package, main and unit test.
The clock is a workspace member. Its build writes to the workspace target,
so stage the executable beside the manifest after every build. The manifest
uses `exec` and grants `RunCommands` for the probe. For your own binary,
see [standalone exec](PLUGIN_RUNNERS.md#exec-with-build-example) in
`yinz plugins docs runners`. External programs run as the server user.

### Start outside the workspace

Use stable Rust. In a new package with `src/main.rs`, pin the whole Yinz
checkout so the SDK and its path dependencies agree.

```toml
[package]
name = "hello-yinz"
version = "0.1.0"
edition = "2024"

[dependencies]
yinz-plugin-sdk = { git = "https://github.com/zacharyhamm/yinz", rev = "7aa908c1fa5fc98b49c4f8ace2b27bfba0640511" }
```

This revision reports SDK version `0.1.3`. It identifies local source. Confirm your chosen revision is
published before distributing a Git dependency. Commit the consumer's
`Cargo.lock` and build with `cargo build --locked` after initial resolution.
For offline use with a sibling checkout at the same revision replace the
dependency with `yinz-plugin-sdk = { path = "../yinz/yinz-plugin-sdk" }`.
Resolve the path lockfile separately with cached dependencies. The matching
[standalone consumer](../yinz-plugin-sdk/src/unit/consumer) already has one.
From the Yinz root run
`cargo build --locked --offline --manifest-path yinz-plugin-sdk/src/unit/consumer/Cargo.toml`.
See [offline checks](../yinz-plugin-sdk/DEPENDENCIES.md) for optional features.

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

Pair this with the standalone manifest, changing the binary name in both
command and build to `hello-yinz`, removing the mode arguments and omitting
permissions. Keep `pane`. The SDK owns stdin and stdout. Use `host.log` for
diagnostics and return a complete frame from `render` (empty clears it).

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

The pinned SDK (0.1.3) has no `Outcome::Return`, `Reply::Return` or
`Column::explains`. With that pin, use `Outcome::Complete` after a form
and specify only `header`, `width` and `max_lines` for each column.

With the SDK and host in this checkout, return `Outcome::Return` to go back to an open
page after a form. Set `to` to the `view` of that page's `request.scope()`. The pages above
it close, and it refreshes with its search and selection kept. Add a `notification`, or
a `view` to open on top of it. A source can answer a new query from rows that it read
earlier, but must read again when it gets the same query again. After `Outcome::Return`
the palette asks twice for a new query and shows only the second answer.

With this checkout, set `explains` on the last `Column` of a table if it describes the rows. A narrow palette then
leaves that column out and shows the highlighted row's text below the rows. Every table with rows
leaves out the columns that have no text in any of them.

A callback that returns `Err` shows the error in the palette and keeps the
view open. If the error of a form starts with the label of a field, typing goes on in that
field. Return `Error::Message(text)` for wording meant for the user. The
other variants add a prefix such as `SDK:` or `host:`. Use
`map_err(Error::into_user)` to show refusals and host errors as written. The SDK
removes terminal controls and limits every error to 2,048 characters.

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
preserves feedback after dismissal and suppresses the returned page.

Handles belong to the registration, opening and full client attachment.
Release forgets named handles. Dismiss clears one opening and disconnect
revokes all work for that attachment. Keep the registration token to call
`registration.unregister(host)` while live. BeforeClose and unload clear
local providers and work. A skipped lifecycle delivery discards matching
state without running guest cleanup hooks.

Managed forms add **Browse…** for file and directory fields. In a form with other fields to type
in, the button names its field, as in **Browse… (Folder)**. Grant
`MessageAndLaunchOtherPlugins` for the picker. The SDK preserves drafts,
including on cancellation, and shows picker errors as the host wrote them.
See the managed example in the crate docs.
In tests, script the host commands with `testing::Harness::expect` and use
`register_provider`, `discover`, `execute`, `choose` and `submit`. The last
two take the index of a recorded reply in `commands()`.

#### Raw providers

Call `host.palette_register(id, title, registration, static_actions)` with
your own registration token. Use `host.palette_unregister(registration)`
to withdraw the provider while the plugin is live. By `unload`, the host
rejects palette commands and handles provider removal itself.
Raw providers manage their own callback handles and process release messages.
The raw `Plugin::palette` hook still receives bare JSON. Call
`palette::decode(message, host)` once per delivery. On malformed input it
logs one diagnostic and returns `None`. Return from the hook in that case.

Answer `Discover` and `Execute` with `host.palette_reply(scope, Ok(reply))` or
`host.palette_reply(scope, Err(reason))` using the delivered scope.
Only a pending `Execute` supports `host.palette_suspend(scope, suspended)`
and `host.palette_close(scope)`. During discovery these calls can succeed
without affecting the palette. In this checkout, `Reply::Return { to, notification, view }` closes the
pages above the open view `to` and refreshes it. To close early, call `host.palette_close(scope.clone())`.
When work finishes, send the final reply with the original scope. The host
uses it for completion or failure feedback and ignores any returned view.

All five calls return `Result<(), Error>`. Success acknowledges receipt.
The host validates replies and can release invalid views' handles. Report
failures once without resending.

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

`Event::BeforeClose` (if subscribed) and then `unload` run once when the plugin is
unloaded or reloaded, and when the client of an instance detaches. Save state
there. The hooks act for the client that owned the instance. After a detach that
client gets no events or frames. A plugin with `shared true` has one instance for
the session, which a detach does not end.

A call that is running when the cleanup is due may take three more seconds. After
a detach `BeforeClose` has three seconds as well. `unload`, with everything it
awaits, has two. A call that takes longer is interrupted, and the remaining hooks
are skipped. Workers stop after the hooks, so the parent can still save through
them. A worker's running call is then interrupted at once.

Neither hook runs after a crash or a failed load, and neither is guaranteed once
the session's shutdown deadline has passed. Plugins share threads. One that loops
when its client detaches delays the loads and events of the other plugins on its
thread until it is interrupted, also for a client that attaches meanwhile. The
session itself does not wait.

#### Newer hosts

A host can be newer than the SDK in the plugin. An SDK that has this section reads
an action it does not know as `Action::NoOp` and keeps the rest of the event. An
event that it cannot read is skipped without a call to `update`, and logged once
for each event name. A malformed call still ends the plugin. For an older SDK the
host itself sends `NoOp` for the actions that the SDK does not know. See
`"NoOp"` in `yinz plugins docs protocol`.

Use `host.sleep_with_result` when an accepted wait needs a terminal outcome
for a later host timer refusal. A `WaitSetupError` returns immediately without
invoking the callback. Its variant identifies whether preparation (including
subscription) or the initial `SetTimeout` exchange failed. A wake or a recoverable
rearm error reaches the callback under the original actor. An accepted wake
at or before the deadline keeps the wait pending after a recoverable refusal.
Canceling the handle revokes either queued outcome.
Transport failure still ends the exchange.

Register inert factories in `Plugin::register_workers` before Ready, e.g.
`workers.register("echo", || Echo)` for an `Echo` implementing `Worker`.
Match the manifest roster exactly. A nonempty roster enables `workers`, `describe` and `describe-names`.
Without workers the SDK omits discovery, so use static checks and a live
launch for the clock. An optional `--handshake` probe requires `describe`. Override `Plugin::pane` for conditional panes. Each child owns
persistent state in a separate process without load or unload. In
`Worker::message` return `Job::Complete` or `Job::Pending(id)` with a fresh
task. Only that task holds the serial queue until completion or cancellation.
A rejected job logs on this turn and later jobs can run. Subscribe in the
parent to `CustomMessage` to receive posts back.

### Frames and helper equivalents

Add `features = ["ui"]` to the dependency for `yinz_plugin_sdk::ui`
(`Text` and `serialize_text_with_coordinates` in the clock). Use
`features = ["markdown"]` for `ui::markdown` and UI together. Both default
off. For deferred output override `render_frame`, return `Frame::Ready`
for a fallback or bind a fresh task with `Frame::Pending` and call
`finish_frame` in its callback. Until completion the host sees a published
fallback for that attachment and size or `Unchanged`. Resize supersedes
pending work except an open picker. Save its selection for a fresh render.

`render` receives the size of the pane for `host.actor()`. Viewers of a shared plugin
can have different sizes, because a window can show the pane with
[smaller or larger text](PLUGINS.md#default-text-size). Key layout caches by actor, as the
tab bar does with its hit regions, and drop them in `retire_client`.
`GetCellPixelSize` reports the cell of the client's frame, not the pane's scaled
cell.

### Guard a pane against closing

`SetPaneCloseGuard` refuses requests to close a terminal pane, for example
while an agent in it is still working. It needs `ChangeApplicationState`.

```rust
h.command(C::SetPaneCloseGuard {
    pane_id,
    reason: Some("Agent is still working".into()),
})?;
```

A later call replaces the reason. `None` or a blank reason withdraws the
guard. Control characters and line breaks are removed. A pane that is not in
the session is ignored, so set the guard after `PaneUpdate` shows the pane.

A refused request closes nothing. The pane's frame shows the reason and the
plugin, such as `Agent is still working (plugin_7)`, and a CLI request fails
with the same text. When no title is visible for the pane, such as in no-UI
fullscreen, with `pane_frame_style "none"` or in a tab that no client is viewing,
a corner notification shows the text instead. Closing a tab group also shows the
notification when the client that asked is viewing another tab, even if a
different client sees the title. If several plugins guard a pane, each must
withdraw. The message names the one with the lowest ID.

A guard covers these requests, including one from the guarding plugin itself:

- the close-pane key and CLI closes by pane ID or pane ref
- closing an agent from the web app or through agent control
- `CloseTerminalPane`, `ClosePluginPane` and `CloseMultiplePanes`
- closing pane tabs
- closing another pane that would take the guarded one with it, such as a
  multipane sibling or the scrollback editor over it
- closing the pane's tab or tab group. Any guarded terminal in the tab counts,
  including a hidden one. A refused group keeps every tab

`CloseTerminalPane` and the other close commands reply `null` even when
refused. Subscribe to `PaneClosed` to learn that a pane has closed. The event arrives
once per pane. It also covers a pane that an in-place replacement closes and a pane
that a layout override leaves out. Panes that the override retains, and hidden
panes, stay open and send no event. The exception is the hidden pane tabs of a pane
that the override closes: they close too, unless the override retains their kind.

A guard does not cover:

- closing a tab that is still loading
- quitting or killing the session
- a layout override, replacing the pane in place, or moving it to another session
- the `--max-panes` limit, which closes older panes to make room
- signals, the process exiting, and a held pane, which runs no process

`CloseSelf` from a plugin beside a guarded pane in a multipane shows the
refusal, but the plugin is still unloaded and leaves. The guarded pane stays.
`CloseSelf` from a plugin that stands in for a guarded pane restores that pane
and is not refused.

The guard follows the last state your plugin sent. A close that the host
handles before the guard arrives succeeds, and an outdated guard refuses until
you withdraw it. Update it from the events that change your answer.

Guards end with the plugin instance: on reload, crash or unload. An instance
that belongs to one client ends when that client disconnects. Use one shared
background plugin so guards do not depend on who is attached.

### Key layers

`SetInputLayer` gives your plugin its own key bindings for one client, without
touching the user's configuration. It needs both `InterceptInput` and
`RunActionsAsUser`. It acts for the client in `host.actor()`, so call it once for
each client that should have the layer.

An `InputLayer` holds `bindings` and `swallow_unmatched`, which is false when
omitted. Each binding has `keys` and `actions`. `keys` holds one or more keys,
pressed in order. Empty `actions` make the binding do nothing. This plugin switches
between two layers when it receives a pipe message named `command` or `insert`. In
the `command` layer, Ctrl+x and then b returns to the last focused pane:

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

Get the plugin's own ID from `get_plugin_ids`. A `KeybindPipe` with that
`plugin_id` reaches this instance, whatever its URL or configuration.

A key resolves in this order:

1. An open menu or the command palette takes it.
2. The user's Normal-mode bindings apply, including ones the user left empty. In the
   middle of a key sequence this step is skipped.
3. A plugin that called `InterceptKeyPresses` for this client gets the key as
   `InterceptedKeyPress`, and no layer sees it. `yinz:multiple-select` does this
   while it is open. For these keys it also comes before an open menu, as it does
   without layers. With `default_mode "locked"` this step does not apply after the
   user unlocks into Normal mode: plugins cannot intercept unbound keys there, and
   layers get them.
4. A focused overlay pane or floating plugin pane gets the key as it does without
   layers, and no layer sees it. So does a focused plugin pane that hides the pane it
   was opened in place of, tiled or not. Dialogs and pickers such as the quit
   confirmation, the file finder and the configuration open in such panes, and so does
   the `yinz:agent-exit` prompt over an exited agent, so the keys they show keep
   working. Any other focused tiled plugin pane does not come first: it receives no
   key that a layer binds or swallows.
5. Layers are searched from newest to oldest. The first match runs. Below a layer
   with `swallow_unmatched`, no older layer is searched and an unmatched key is
   dropped. In the middle of a sequence, an unmatched key is always dropped.
6. The key does what it does without layers, usually reaching the terminal.

A binding with several keys is a sequence:

- The keys before the last are consumed. They never reach the terminal, even if the
  sequence is not finished.
- A key that does not continue any sequence is dropped and cancels the sequence. It
  is not looked up on its own, and the key after it is handled normally.
- There is no timeout. Yinz waits for the next key as long as it takes.
- A user binding wins only for the first key. After a prefix, the next key belongs to
  the sequence even if the user has bound it, so Ctrl+x and then Ctrl+s works
  although the user has bound Ctrl+s.
- Bindings and plugins can share a prefix. If one plugin binds Ctrl+x a and another
  binds Ctrl+x b, both work. For the same sequence the newest layer wins. A newer
  layer that binds Ctrl+x alone, or a newer one with `swallow_unmatched`, hides the
  older layer's Ctrl+x sequences.
- A key that a menu, the palette or an intercepting plugin takes does not affect the
  sequence. Interception does not get keys the user has bound, so in the middle of a
  sequence such a key still goes to the sequence.
- A key handled by a focused dialog, a nested session or a mode other than Normal
  cancels the sequence. So does removing the client's last layer. If a layer changes
  during a sequence, the next key is compared with the layers there are then.

Each plugin instance has one layer per client. Setting it again replaces it and
keeps its position. `None` (`null`) removes it, and removing a missing layer
succeeds.

Layers apply only in Normal mode. With `default_mode "locked"` they work only
after the user unlocks into Normal mode. In the default configuration Ctrl+g is
bound in Normal mode, so it wins over any layer and switches to Locked mode, where
keys reach the terminal again. In the middle of a sequence Ctrl+g only cancels the
sequence, so it takes a second press to leave a swallowing layer. That way out
depends on the user's binding. If the user removed it, bind a key that removes a
swallowing layer.

Keys sent to a nested session, pasted text and text committed by an input method
bypass layers. On a legacy keyboard Ctrl+J and Enter can be the same byte. A layer
sees that byte as Enter, unless the user bound Ctrl+J in Normal mode, even to
nothing.

The whole command is refused, and nothing changes, if a binding has no key, if two
bindings have the same keys (`A` and `Shift a` are the same key), if all the keys of
one binding start another, such as `g` and `g g`, if a permission is missing, or if
the client is no longer attached. A timeout error leaves the outcome unknown.

The reply is `null` and arrives once the change applies. The server waits up to one
second for a `KeybindPipe` handler before it reads the next key. A layer set inside
the handler therefore applies to the next key, unless the handler takes longer.

A layer ends when its plugin instance reloads, crashes or unloads, and when its
client disconnects. If the plugin's process dies while idle, the host notices and
removes the layer, usually within about 250 ms. Layers are not saved, so set them
again after a restart. A worker shares its parent's layer.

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

Use `cargo test` in a standalone package. This test needs no installed
runner, terminal or Yinz server.

The pinned SDK and this checkout both require `test-support` to import
`testing::Harness` in a consumer test. Add the same SDK source to
`[dev-dependencies]` and enable that feature.

```toml
[dev-dependencies]
yinz-plugin-sdk = { git = "https://github.com/zacharyhamm/yinz", rev = "7aa908c1fa5fc98b49c4f8ace2b27bfba0640511", features = ["test-support"] }
```

For a local dependency, replace `git` and `rev` with the same `path` as
your normal dependency and keep `features = ["test-support"]`.

For the form example in the `yinz_plugin_sdk::ui` rustdoc, enable `ui` on
the normal SDK dependency and `test-support` on the SDK dev-dependency.
Copy the rendered example into a `#[test]` function that returns
`Result<(), yinz_plugin_sdk::Error>` and ends with `Ok(())`. The SDK's
doctest hides its own feature guard so the copied assertions run with
the dependency features alone.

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

A loaded plugin can add a page at `#/s/lab` to the builtin web app, with its
own files and authenticated requests. Agents stays first. The app must be the
default `yinz:web`. Declare a v1 manifest with `RunCommands`:

```kdl
name "lab"
version "0.1.0"
runner "exec"
command "./lab"
permissions "RunCommands"
```

Load it once for the session. A section needs `shared true`, so that it stays
when a terminal detaches:

```kdl
load_plugins {
    "file:/absolute/path/lab/plugin.kdl" { shared true; }
}
```

Register the section in `load` and answer its requests in `web`:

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
```

Create `web/main.js` in the plugin's directory. The app calls its `mount`
export when the user opens the section:

```js
export function mount(element, ctx) {
  ctx.api.get(`/api/plugins/${ctx.section.id}/status`).then((reply) => {
    element.textContent = reply.ok ? "Ready" : "Unavailable";
  });
}
```

The ID decides both addresses:

- `/static/plugins/lab/` serves the files in `directory`. **They are public**,
  even to a browser that is not signed in. Never put secrets in them. The host
  reads them when you register, with the limits of
  [`HttpAssets`](PLUGIN_PROTOCOL.md#authenticated-http-transport). Register
  again, or reload the plugin, to publish changed files.
- `/api/plugins/lab` and every path below it reach your `web` callback.
  The host checks the browser's sign-in first. `request.section()` returns the
  ID and the decoded segments after it. You can answer later: keep `request.id`
  and call `respond_web` from another callback before `deadline_ms`.

Registering the same ID again replaces your section. A failed registration
returns an error and changes nothing. The rules are:

- The ID is 1 to 32 lowercase letters, digits and hyphens, and starts with a
  letter. The label is 1 to 32 characters, not blank and without control
  characters. The module is a `.js` file inside `directory`, and its whole URL
  has at most 256 characters.
- The first plugin to register an ID keeps it. Another plugin gets an error for
  that ID, and its other sections still work.
- The app has room for eight sections from all plugins together.

Pages list a change within about a second. A browser that is already open shows
it after a page reload.

A reload withdraws the section's files and answers its open requests with `503`.
The ID stays yours: requests get `503` with `Retry-After: 5` until the new
instance registers it in `load`. A crash or a failed reload also keeps the ID,
until you reload or stop the plugin. Meanwhile the app still lists the section
with its last label, and its page says that it cannot be shown. IDs that the
new instance does not register are free when its load finishes. Stopping the
plugin frees all its IDs.

If the session has no web app, or uses a custom one, a valid registration
succeeds and has no effect. An older Yinz refuses the command, so log the error
and continue.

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
