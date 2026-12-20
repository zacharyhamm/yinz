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
yinz-plugin-sdk = { git = "https://github.com/zacharyhamm/yinz", rev = "6445399148ef190892bba6d52a8123bdb9129a84" }
```

This revision identifies local source. Confirm your chosen revision is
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

The Git pin above predates the palette helpers. Use a checkout containing
`yinz_plugin_sdk::palette`. The [standalone greeting example](../yinz-plugin-sdk/src/unit/consumer/examples/palette.rs)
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

A callback that returns `Err` shows the error in the palette and keeps the
view open. Return `Error::Message(text)` for wording meant for the user. The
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

Managed forms add **Browse…** for file and directory fields. Grant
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
without affecting the palette. To close early, call `host.palette_close(scope.clone())`.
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

| Steel | Rust |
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
| Steel `require`, Scheme test macros | No SDK equivalents. Use Rust modules and Cargo tests. |

### Test without a session

Use `cargo test` in a standalone package. This test needs no installed
runner, terminal or Yinz server.

On SDK revisions with a feature-gated Harness, add the same SDK source to
`[dev-dependencies]` with `features = ["test-support"]`. This example uses a local checkout.

```toml
[dev-dependencies]
yinz-plugin-sdk = { path = "../yinz/yinz-plugin-sdk", features = ["test-support"] }
```

For a Git dependency, use the same Git URL and revision as your normal
dependency. The historical revision above exports the Harness by default.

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
checkout use `cargo x test -p rust-clock` for the Harness and
`cargo x integration-test -E 'test(rust_clock_manifest_session)' -j 16`
for the [real session](PLUGIN_TESTING.md#testing-non-steel-plugins).

## Steel plugin SDK

The remainder of this reference describes Steel Scheme.

Yinz loads `.scm`, `.ss`, and `.sld` entrypoints in a confined Steel interpreter.
The functions below are available without an import. Use `require` and `provide`
for your own modules inside the entrypoint directory or Git repository root.

## Tab groups

`TabUpdate` continues to contain every tab in the session. Each tab's optional
`group` object contains the group's stable session-local `id` and `name`. Sort
groups by ID for display order and use the active tab's group to filter a tab bar.
Older hosts omit this field; treat those tabs as one Default group.

Each tab also has an optional `incarnation` string. It stays the same while the
tab is open, and a later tab that reuses the `tab_id` has a different one. Compare
it only with the same session's live tabs. Do not store it as a durable ID.

Use `RunAction` with `NewTabGroup`, `GoToPreviousTabGroup`, `GoToNextTabGroup`,
`SwitchTabGroup {id}`, `RenameTabGroup {id, name}`, or `CloseTabGroup {id}`.
These commands require the existing `RunActionsAsUser` permission. Direct close
actions close the contents immediately; the built-in palette adds confirmation.
`GoToTabInGroup {index}` uses a one-based index within the acting client's group.
Existing tab ID and positional commands keep their session-wide meaning.
`MovePaneToPreviousTabGroup` and `MovePaneToNextTabGroup` move the focused pane
to the adjacent group's last-used loaded tab. Focus follows the pane after a successful move.
These actions wrap around and skip groups without a loaded tab.

## Scheme language and text

The sandbox uses Steel's raw engine without its macro kernel or full standard library.
It includes `assoc` (`equal?`), `assq` (`eq?`), `cdddr`, `vector->list` with optional
start/end indices, `list-index`, and multi-list `map`. `map` stops at the shortest list.
`any` aliases `ormap`. `ormap` and `andmap` short-circuit and preserve predicate result values.

Available forms include `case`, `do`, `letrec`, quasiquote with unquote/splicing,
and `cond` clauses with `=>`. `do` evaluates steps before assigning the next iteration's values.
`values` and `call-with-values` use Steel's list convention for multiple values.
`let-values` evaluates producers before binding their results. `define-values` binds
results once. Both forms reject an incorrect number of results.

`(struct point (x y))` defines `point`, `point?`, `point-x`, and `point-y`.
Fields are immutable. Types with the same fields remain distinct.
Unsupported struct options produce an error. Struct reflection is unavailable.
String literals accept `\f` for form feed.

| Function | Behavior |
|---|---|
| `(char-upper-case? character)` | Unicode uppercase property |
| `(char-alphabetic? character)` | Unicode alphabetic property |
| `(char-foldcase character)` | Unicode simple case folding of one character |
| `(string-contains text needle [start])` | Character index of the first match, or `#f` |
| `(string-search-forward text needle [start])` | Alias of `string-contains` |
| `(string-index text character-or-predicate [start])` | First matching character index, or `#f` |
| `(string-split text [separator])` | Unicode whitespace splitting, or literal splitting with empty fields retained |
| `(string-trim text)` | Alias of `trim` |
| `(string-trim-left text)` | Alias of `trim-start` |
| `(string-trim-right text)` | Alias of `trim-end` |
| `(string-copy text [start [end]])` | Copy a character range with an exclusive end |
| `(string-pad-left text width [fill])` | Pad to a character count. Default fill is a space. Longer text remains intact |
| `(string-builder)` | Create an empty mutable builder |
| `(string-builder-append! builder text)` | Append within the 16 MiB builder limit |
| `(string-builder->string builder)` | Return the accumulated text |

Indices count Unicode scalar values, not UTF-8 bytes or grapheme clusters.
Start indices may equal the string length. Negative indices and indices past the end are errors.
An empty substring matches at the requested start. Literal splitting uses an exact
separator, including adjacent and trailing empty fields.

`(regex pattern [flags])` compiles Rust regex syntax. Flags are a string containing
`i` (Unicode case-insensitive), `m` (multiline), or `s` (dot matches newlines).
Invalid patterns and unsupported flags produce errors. Backreferences and lookaround are unavailable.

| Function | Result |
|---|---|
| `(regex? value)` | Whether the value is a compiled regex |
| `(regex-match? pattern text)` | Whether any match exists |
| `(regex-find pattern text)` | First match hash, or `#f` |
| `(regex-find-all pattern text)` | List of match hashes, including progressing empty matches |
| `(regex-replace-all pattern text replacement)` | Text with all matches replaced |
| `(regex-escape text)` | Escaped literal regex text |

Match hashes contain `"start"`, `"end"`, and `"groups"`.
The end index is exclusive. Group zero is the full match. Unmatched groups are `#f`.
Replacement strings accept `$1`, `${name}`, and `$$` for a literal dollar sign.
Patterns are limited to 64 KiB. Compiled regex size, input, aggregate match data,
and replacement output are bounded to 16 MiB. At most 100,000 matches are returned.

Unicode case-insensitive matching uses simple folding, so indices remain valid.
It matches `s` with `ſ`, `K` with `K`, and the sigma variants.
It does not equate `ß` with `ss` or remove accents.
For smart case that tests the exact uppercase letter category, use `\\p{Lu}`
in a Scheme regex string. The Unicode uppercase property and category `Lu` differ.

## Values and host commands

`(yinz-command command)` executes a permission-checked host command. A command
without arguments is a string. A command with arguments is a hash with one key:

```scheme
(yinz-command "GetPluginIds")
(yinz-command (hash "Subscribe" '("Key" "Timer")))
(yinz-command (hash "SetSelectable" #f))
(yinz-command (hash "OpenTerminal" (hash "path" "/work")))
(yinz-command (hash "SetTimeout" 1.0))
```

The bridge preserves the host's serialized command and event shapes. Use
string-keyed hashes for objects, lists for ordinary arrays and tuples, booleans for JSON
booleans, and `json-null` for null. `json-null?` tests for null. Integers retain
64-bit values without floating-point rounding. Enum variants without fields are
strings; variants with fields are hashes such as `(hash "Terminal" 7)`.

Synchronous queries return decoded values. Host errors raise Scheme errors.
Commands with later replies deliver events; register the waiter before sending
the command. `(yinz-request command event-name predicate)` does both and returns
a deferred result. The predicate receives the event payload.

See [command and event shapes](PLUGIN_PROTOCOL.md), also available through
`yinz plugins docs protocol`, for every command payload and synchronous reply.

## Resolve a directory's project

`(yinz-project-resolve directory)` returns a deferred reply containing a hash with
`"identity"`, `"name"`, and `"root"`, or `json-null` when the directory belongs to no
project. It requires `ReadApplicationState`. Relative directories use the plugin's
working directory; absolute paths refer to the local host filesystem. Missing or
invalid directories and host failures reject the deferred.

```scheme
(yinz-then (yinz-wait-for-permissions '("ReadApplicationState"))
  (lambda (_)
    (yinz-then (yinz-project-resolve "/work/project/.worktrees/topic")
      (lambda (project)
        (unless (json-null? project)
          (yinz-log (hash-ref project "identity")))))))
```

This uses the shared project registry and published locations for remembered and
discovered projects, subdirectories, linked worktrees and repositories inside a
remembered parent project. Use `"identity"` as your persisted project key, and
`"name"` for display. Registered identities are `project:<registered-root>` and
survive display renames and branch changes. Moving or merging roots can change
them. Unregistered checkouts use repository identities until registered; that
registration can change their key. `"root"` is the configuration root, which is
not sufficient to identify a multi-repository project. Custom providers use the
service's published matches; this query does not invoke a fresh provider scan.
See [the protocol contract](PLUGIN_PROTOCOL.md#directory-project-resolution).

The raw synchronous command is
`(yinz-command (hash "ResolveProject" (hash "directory" directory)))`.

## Per-project configuration

`ProjectConfigRead {directory}` reads the primary Git checkout's
`.yinz/agent-exit.kdl`. It returns a hash with `"root"`, `"source"`, `"config"`,
and `"error"`. Check `"error"` before using the configuration. Reading settings
does not execute configured commands or grant permissions.

```kdl
agent_exit { default_branch "main"; }
merge_queue {
    ci_command "cargo x ci check"
    review_prompt "Review this branch against main"
    merge "ff"
    push false
}
```

The `"config"` hash contains `"default_branch"` and `"sections"`. Each top-level
node other than `agent_exit` is available under its name in `"sections"`:

```scheme
(define snapshot
  (yinz-command (hash "ProjectConfigRead" (hash "directory" "/work/project"))))
(unless (json-null? (hash-ref snapshot "error"))
  (error (hash-ref snapshot "error")))
(define sections (hash-ref (hash-ref snapshot "config") "sections"))
(define queue (hash-ref sections "merge_queue"))
(define settings (hash-ref queue "children"))
```

Each `ConfigurationNode` has `"name"`, `"arguments"` (a list), `"properties"`
(a hash), and `"children"` (an ordered list of nodes). String, number, boolean,
and null values retain their types; null becomes `json-null`. Non-finite numbers
are rejected because the JSON transport cannot represent them. Repeated child
names are preserved. As with the configuration editor's node model, comments,
formatting, and KDL type annotations are not included; `"source"` retains the
original text. Repeated property names use the last value.

Plugins own the meaning and validation of their sections. Yinz does not interpret
`ci_command`, `review_prompt`, `merge`, or `push`; any execution still needs the
normal command permissions. Duplicate top-level names are errors, including
duplicate `agent_exit` blocks. Inside `agent_exit`, only one `default_branch`
string is allowed. A sections-only file is valid. Missing or empty files, an
omitted `agent_exit`, and an empty `agent_exit` retain the existing `main` default.
Current replies include an empty `"sections"` hash when there are no plugin
sections. Rust clients using `yinz_types::project_config::Snapshot` also accept
older replies that omit it.

`ProjectConfigWrite {directory, source, expected}` validates and replaces the
whole file, then returns the same snapshot shape. Preserve other plugins'
sections and use the previously read `"source"` as `expected` (`json-null` for
a missing file). Read and write require `ReadFiles` and `WriteFiles`, respectively;
access outside the plugin directory also requires `FullHdAccess`.
The historical filename remains unchanged for compatibility.

## Plugin identity and client geometry

`(yinz-plugin-location)` returns the immutable entrypoint location supplied by the host.
`(yinz-plugin-resolve relative-path)` resolves an existing Scheme target relative to the entrypoint without executing it.
Both are available before `load`, including in named workers and mocked plugins.
File locations are canonical file URLs. Git locations retain their repository and resolved revision.
Steel builtin locations resolve only to installed sources in `<data-dir>/plugins/builtins/`.
Root escapes, symlinks, special files,
and unsupported extensions are rejected. These functions do not grant filesystem access.

Pass a Scheme file or manifest path to inspect its offline hook declarations.

`(yinz-key-name bare-key)` returns names such as `"PageDown"`, `"Esc"`, `"F1"`, or a Unicode character.
Pass the `"bare_key"` field of a key event. Malformed keys are rejected.

`(yinz-cell-pixel-size)` queries the acting client's cell geometry through `GetCellPixelSize`.
It returns a hash with `"width"` and `"height"`, or `json-null` when unknown.
Subscribe to `CellPixelSizeChanged` for the current geometry and subsequent changes.
Terminal reports, including reports after resizes, can change the value.
A resize alone retains the last measured cell size. Reconnecting clears previous measurements.
Own-client geometry does not require `ReadApplicationState`.
Shared plugins must keep geometry-dependent state per client and accept unknown geometry.

## Lifecycle

| Callback | Arguments | Result |
|---|---|---|
| `load` | configuration hash with string values | ignored, or deferred initialization |
| `update` | event string or single-key hash | `#t` to render, `#f` otherwise, or deferred result |
| `pipe` | pipe message hash | same as `update` |
| `render` | row count, column count | text, output written with `display`, or deferred text |
| `unload` | none | ignored, or deferred cleanup |

Only a plugin that declares a pane receives `render`, `Resize`, `PluginTick`, and
an initial render. See [Pane declaration](#pane-declaration).

Rendered text has a 16 MiB limit, including printed and returned text together.
Formatted evaluation results have a separate aggregate 16 MiB limit.
Outside rendering, printed output has a separate 16 MiB budget. The 4 MiB
diagnostic budget includes the newline added by each `yinz-log`. Operations
within one callback share these write budgets.

All callbacks are optional. Use `(yinz-request-render)` after a state change that
needs a new render. Outside `render`, output goes to the plugin log. `yinz-log`
always writes to the log, including during rendering. During `render`, `display`, `write`, `newline`, and `displayln`
write to the frame for the attachment that started the render. A deferred callback
can print while another viewer is rendering. Its printed text, return value and
cursor stay with the original frame.

Each attachment has at most one pending deferred render. A new attachment starts
with an empty frame and cursor cache, even if it uses the same public client
number. During a resize or state change, the last accepted frame stays visible until a current render completes.
Results for obsolete dimensions or state are discarded and another render is
requested.

During `render` and its deferred continuations, `ShowCursor` commands are held
with the frame. The last cursor command is sent through the permission-checked
bridge when the accepted text is returned, including cached frames. `json-null`
hides the cursor. A frame without a cursor command leaves the cursor unchanged.
Failed or obsolete renders discard their cursor commands. Outside rendering,
cursor commands execute immediately.

`unload` runs once during normal close, reload, or session shutdown. Existing
permissions remain available during cleanup. Cleanup has a two-second limit;
errors are logged and the host then tears down the instance. Pending operations
are cancelled. Cleanup is best effort after process interruption or a crash.
Workers do not run the parent plugin's unload hook.

Enable diagnostic tracing with `(yinz-trace)` or a `trace "true"` plugin
configuration value. `(yinz-trace #f)` disables it. Traces record lifecycle,
command names, acting clients, and asynchronous task outcomes. They omit command
arguments, replies, and error payloads and never enter rendered output.

## Pane declaration

A plugin has a pane only when its entrypoint declares one. On an ordinary
open, a plugin without a declaration runs headless, with no pane record or
rendering. A configured floating overlay slot requires a declaration. If it
is absent, the host retires the slot and unloads the plugin. The
[overlay guide](PLUGINS.md#overlay-plugin-tabs) explains when the reply is
bare null and when it can carry an early ID that later becomes unusable.

| Form | Pane |
|---|---|
| `(yinz-declare-pane)` | Always |
| `(yinz-declare-pane-unless key value)` | Unless the load configuration maps `key` to exactly `value` |

```scheme
(yinz-declare-pane-unless "duplicate_focused" "true")

(define (load configuration) ...)
```

Write the form literally at the top level of the entrypoint, not inside `begin`,
`when`, a function, a macro, or an imported module. The `-unless` arguments must be
string literals. Declare once. The host reads the declaration from the source
before it evaluates the plugin, then checks the evaluated module. A mismatch fails
the load with `(yinz-declare-pane) must appear literally at the top level of the
entry file`. A client that attaches to a running plugin gets an instance read
from the file as it is then; if its declaration changed since the plugin loaded,
that instance fails with `the entry file's pane declaration changed since the
plugin was loaded`, and a reload applies the change. A file that does not parse
declares nothing, and the load reports the parse error. `yinz plugins format`
formats a file whose declaration is malformed and prints the mistake as a
warning. The declaration is sealed before `load`; a later call raises an error.
Workers evaluate the module too, and their declaration is ignored.

A headless plugin still receives subscribed events, pipes, plugin requests,
permission results, and hooks. Events tied to its own pane never arrive, even when
subscribed: `Key`, `Mouse`, and `PastedText` go to a focused pane, and `Visible` to a
pane that is shown or hidden. Use `InterceptKeyPresses` to receive keys as
`InterceptedKeyPress`. It can open other panes and plugins. These commands need its
own pane and fail with `'HideSelf' needs the plugin's own pane, but … declares no
pane`:

- `HideSelf`, `ShowSelf`, `SetSelectable`, `ShowCursor`, and `SetSelfMouseSelectionSupport`.
- `OpenTerminalInPlaceOfPlugin`, `OpenFileInPlaceOfPlugin`, and `OpenCommandPaneInPlaceOfPlugin`.
- `RenamePluginPane`, `FocusPluginPane`, `HidePaneWithId`, `ShowPaneWithId`,
  `SetFloatingPanePinned`, `ChangeFloatingPanesCoordinates`, `ChangeOverlayCoordinates`,
  `BreakPanesToNewTab`, `BreakPanesToTabWithIndex`, `BreakPanesToTabWithId`,
  `SetPaneTitlePrefix`, `SetPaneSubtitle`, and `HighlightAndUnhighlightPanes`, when
  they target the plugin's own ID.

`CloseSelf`, `ClosePluginPane` with its own ID, `InterceptKeyPresses`, and
notifications work headless. `CloseSelf` unloads the plugin.

A `LaunchOrFocusPlugin` that finds a headless plugin running has nothing to focus. It
sends the plugin a private pipe message named `launch_or_focus` from the launching
client instead, so the plugin can bring back what it shows:

```scheme
(define (pipe message)
  (when (and (hash-ref message "is_private") (equal? (hash-ref message "name") "launch_or_focus"))
    (yinz-command (hash "FocusTerminalPane" (list my-terminal #t #f))))
  #f)
```

A headless plugin whose load failed or that crashed is not reused: the next
`LaunchOrFocusPlugin` unloads it and starts a new instance.
`GetPluginInfo` reports `pane`. `yinz plugins check` prints the declaration, warns
about `render` and own-pane commands in an undeclared plugin, and warns about nested
declarations.

## Permissions and asynchronous work

```scheme
(define (load configuration)
  (yinz-then
    (yinz-wait-for-permissions '("RunCommands"))
    (lambda (_)
      (yinz-then
        (yinz-run-command (hash "command" '("/usr/bin/printf" "hello")))
        (lambda (result)
          (yinz-log (yinz-decode-utf8 (hash-ref result "stdout"))))))))
```

`yinz-wait-for-permissions` rejects when permission is denied. Host commands
still enforce their own permissions; requesting a grant does not bypass them.

| Function | Behavior |
|---|---|
| `(yinz-then value callback)` | Run the callback after success; returns a chained deferred value |
| `(yinz-catch value callback)` | Handle failure; the callback receives a message string |
| `(yinz-cancel! deferred)` | Reject an unsettled result and release its waiter |
| `(yinz-deferred)` | Create an unsettled result |
| `(yinz-resolve! deferred value)` | Resolve it; deferred values are adopted |
| `(yinz-reject! deferred message)` | Reject it |
| `(yinz-deferred? value)` | Test whether the value is deferred |
| `(yinz-pending? value)` | Test whether it is unsettled |
| `(yinz-sleep milliseconds)` | Resolve after a monotonic timer |
| `(yinz-wait-for-event type [predicate])` | Resolve on the next matching payload |
| `(yinz-wait-for-pipe name [predicate])` | Resolve on the next matching pipe message |
| `(yinz-on-event type callback)` | Register a payload callback; returns an unsubscribe procedure |

A continuation keeps the acting client that started its operation. Reload and
client disconnection invalidate obsolete work. A callback can return a deferred
value; do not block the interpreter waiting for a host response.

`yinz-run-command` accepts `"command"` (argument list), `"env"` (string hash),
`"cwd"` (default `/host`), `"context"` (string hash), `"max-bytes"`, and an
`"on-output"` callback for streamed output.
Its result has `"exit-code"`, `"stdout"`, `"stderr"`, and `"context"`.
Output is a bytevector. The context key `"__yinz_async"` is reserved.
The host captures at most 8 MiB each for stdout and stderr. `"max-bytes"` can
reduce this limit. Truncated captures include a `\n[truncated]` marker, shortened
if the limit cannot hold it.
The host continues to drain both streams. `"on-output"` receives all output,
including bytes beyond the capture limit.

`(yinz-web-request options)` returns a deferred hash with `"status"`, `"headers"`,
`"body"` (bytevector), and `"context"`. Options are `"url"`, `"verb"` (`"Get"`,
`"Post"`, `"Put"`, `"Delete"`, or `"Patch"`), `"headers"`, `"body"` (text or bytes),
`"context"`, `"stream-id"`, and `"proxy"`. Cancelling a command or web request
releases its SDK listeners; it does not terminate the host operation.

`(yinz-after milliseconds callback)` and `(yinz-every milliseconds callback)`
return cancellable deferred handles. Repeated callbacks run sequentially,
including deferred work. Return `#t` to request a render.

## Plugin requests

`(yinz-rpc-handle name handler)` registers a handler taking `(payload context)`.
Return a JSON-compatible value or a deferred result. The context contains
`"callId"`, `"name"`, `"source"`, and a `"progress"` procedure.

```scheme
(yinz-rpc-handle "echo" (lambda (payload context) payload))
(define request
  (yinz-rpc-call (hash "pluginId" 7 "name" "echo"
                       "payload" (hash "text" "hello") "timeoutMs" 5000)))
```

Specify exactly one destination: `"pluginId"` or `"pluginUrl"`. URL requests can
include `"pluginConfig"`, a string hash. An optional `"onProgress"` callback
receives progress values. Replies correlate by request ID and plugin source;
the SDK releases local waiters on completion, timeout, or cancellation. Each
encoded RPC envelope has a 1 MiB limit. Cancellation does not stop the remote
handler. There is no default RPC timeout.

`(yinz-complete options)` asks the current session's agent service for an LLM
completion. Options are `"messages"`, `"system"`, `"model"`, `"tools"`,
`"toolChoice"`, `"temperature"`, `"maxTokens"`, and `"timeoutMs"` (default 60000).
The request allows 200 messages, 64 tools, and 64000 encoded bytes. The result
contains `"content"`, `"toolCalls"`, `"finishReason"`, `"usage"`, and `"model"`.
Tool arguments remain strings for the caller to validate before execution.

`(yinz-pick options)` opens the builtin Strider file or directory browser and returns a deferred path,
or `json-null` if dismissed. Options are `"kind"` (`"file"` or `"directory"`),
`"roots"`, `"extensions"`, `"hidden"`, and `"timeoutMs"`.
`roots`, when supplied, must contain exactly one starting directory; relative paths
resolve against the caller cwd. Browsing can leave that starting directory.
Multiple roots and the former `recursive` option are rejected. Search filters the
current directory. File extensions are case-insensitive suffixes without leading dots;
directories remain visible for navigation. Enter browses a highlighted directory or
selects a file; Ctrl+Enter selects the current directory in directory mode. Escape
dismisses the browser. Ctrl+E toggles hidden entries.
`(yinz-cancel! request)` asks the host to close the picker. The result stays pending
until the host replies, preserving a selection that wins the cancellation race.
There is no default deadline.

`(yinz-test-plugin name [options])` runs an installed plugin's tests and returns
their report. Cancellation sends a host cancellation request. See
[plugin testing](PLUGIN_TESTING.md) for options and report fields.

## Pane metadata

Terminal and plugin panes each carry a shared string-keyed hash of JSON values.
Read the `"metadata"` field of a pane from `GetPaneInfo` or `PaneUpdate` with
`ReadApplicationState`. A newly created pane has an empty hash, unless a
managed agent launch tags it (below). Its entries follow it across moves and
session restore.

Plugins with `ChangeApplicationState` can set or remove any entry. Choose a
qualified key so multiple plugins can annotate the same pane independently.
A pane can retain 64 KiB of compact JSON, with values nested up to 32 levels
from the metadata map. A session can retain 4 MiB across its panes. A write
that exceeds a limit returns an error and preserves the previous entries.
For a pane-tab group, the displayed pane carries the saved descriptors for
unloaded slots. A `PaneTabs` command reply includes descriptor metadata only
when the calling plugin has `ReadApplicationState`. Each loaded member exposes
its own entries in `metadata`.

```scheme
(define pane (hash "Terminal" 7))
(yinz-set-pane-metadata! pane "swamp.issue" (hash "id" "SW-42" "project" "infra"))
(define info (yinz-command (hash "GetPaneInfo" pane)))
(hash-ref (hash-ref info "metadata") "swamp.issue")
(yinz-remove-pane-metadata! pane "swamp.issue")
```

The configured web app can request individual qualified entries for its
[private render hooks](#pane-annotations-in-web-hooks).

Both operations return `#t` when the entry changes and `#f` when it already
has the requested value or the removed key was absent. A missing pane raises
an error. Setting `json-null` keeps the key with a null value.

A managed agent launch can also write entries as it places the pane
(`yinz agent spawn --metadata KEY=JSON`; see [the agent CLI](AGENT_CLI.md)).
A plugin agent `Launch` request that carries metadata needs `ChangeApplicationState`
as well as `RunCommands`. The [issue lifecycle](ISSUE_LIFECYCLE.md#pane-tasks) tags each worker it
launches under `yinz.lifecycle.worker`:

```json
{"controller": {"session": "dev", "paneId": "terminal_3"},
 "issue": {"workspace": "yinz", "itemId": 42, "name": "issue-lifecycle-yinz-42"},
 "role": "implement", "taskId": "…", "behavior": "issue-agent-…"}
```

`controller` is the lifecycle's control identity: the pane that ran `drive`, or
the `control` pane a caller supplied. `role`, `taskId` and `behavior`
identify the lifecycle assignment and its `@yinz/agent` behavior. The entry
describes the launch: it is not updated when the task finishes or the
controller closes.

## Panes and agents

`(yinz-wait-for-pane-exit pane)` observes a terminal pane and returns a deferred
hash with `"paneId"`, `"exitCode"`, and `"closed"`. Pane arguments accept a terminal
ID or `(hash "Terminal" id)`. `(yinz-run-in-pane pane step)` reruns a command in
that pane and waits for its correlated exit. A step uses command fields such as
`"path"`, `"args"`, `"cwd"`, and `"target"`, plus optional `"stdin"` and
`"timeoutMs"`. These two helpers observe completion; cancellation only stops
observation.

`(yinz-open-plugin-in-place-of pane url [options])` loads the plugin at `url` in
place of `pane` and returns a deferred result with the new Plugin identity, for example
`(hash "Plugin" 12)`. The function requires `OpenTerminalsOrPlugins`. Its `pane`
argument accepts a terminal ID, `(hash "Terminal" id)`, or `(hash "Plugin" id)`.
The `"configuration"` option is a string hash passed to the new plugin, and
`"context"` is reserved. A fresh Git load that needs repository resolution can
return its identity before the new pane is placed, and a later failure can
prevent placement. Once a pane is placed, the covered pane stays suppressed
until the new pane closes, including through an explicit close by the user.
The deferred result rejects when `pane` is suppressed or missing. It also rejects
when an instance with the same URL and configuration exists. Nothing loads in
either case. A plugin that declares no pane runs headless instead: `pane` stays
in place, and the result is the plugin's ID.

```scheme
;; A background coordinator reopens a merge-queue job's UI over its agent pane.
(yinz-catch
  (yinz-open-plugin-in-place-of 7 "file:/plugins/merge-queue.scm" (hash "configuration" (hash "job" "42")))
  (lambda (message) (displayln message)))
```

Commands that open a pane in place of the calling plugin, or of another pane by
ID, lend that slot too when `close_replaced_pane` is `#f`. If the user presses
Ctrl-C on a held command that a hook opened with `OpenCommandPaneInPlaceOfPlugin`,
the hook returns, and the pane behind the hook stays suppressed. These commands
reject a target that is suppressed or missing. See
[pane slots](PLUGIN_PROTOCOL.md#pane-slots).

`(yinz-pane-sequence options)` runs a nonempty `"steps"` list in one reusable pane.
Options include `"name"`, `"floating"`, `"stopOnFailure"`, `"closeOnSuccess"`,
`"keepScrollback"`, `"killGraceMs"`, `"onCancel"` (`"keep"` or `"close"`),
`"onStep"`, and `"onDone"`. The returned hash contains a `"done"` deferred result,
`"paneId"` and `"status"` getter procedures, a `"push"` procedure to append a
step, and a `"cancel"` procedure. Call the handle's `"cancel"` procedure to stop
the command. Cancellation and step deadlines send SIGINT, then SIGKILL after
the grace period if the command remains active.

| Function | Behavior |
|---|---|
| `(yinz-agent-info pane)` | Cached agent metadata, or `json-null` |
| `(yinz-agent-all)` | Cached agents indexed by terminal ID strings |
| `(yinz-agent-on callback)` | Observe agent events; returns an unsubscribe procedure |
| `(yinz-agent-wait-for-state pane states [options])` | Wait for a matching state; `"after"` requires a preceding state |
| `(yinz-agent-wait-for-event pane [hooks])` | Wait for an agent event, optionally filtered by hook names |
| `(yinz-agent-wait-for-turn pane [options])` | Wait for Stop, StopFailure, or Interrupt; `"fallback"` can be `"idle"` |
| `(yinz-agent-send pane text [options])` | Send bracketed paste and Enter; `"enter"` can be false |
| `(yinz-agent-prompt pane text [options])` | Register a turn waiter, then send text |
| `(yinz-agent-restart pane options)` | Restart an exited, held agent in its own pane; returns a deferred host reply |
| `(yinz-agent-control request)` | Send a host agent-control request and await its correlated response |
| `(yinz-agent-register-provider definition)` | Register a provider |
| `(yinz-agent-providers)` | Query provider definitions |
| `(yinz-agent-spawn options)` | Spawn an agent and return its pane ID |
| `(yinz-agent-spawn-details options)` | Spawn an agent and return the full host result |

Agent waits and prompts have no default deadline. Cancel their deferred result
to release listeners. Agent control uses the host protocol; sending text uses
terminal input.

`yinz-agent-control` also accepts `(hash "CreateProject" (hash "name" name
"destination" path))` with `RunCommands` permission. It creates a new Git
repository on `main`, without a commit, and registers it. Relative destinations
resolve from the plugin's host folder; absolute destinations are host paths.
The parent must exist, and existing destinations or conflicting registrations
are rejected before creation. To bind the request to a parent you have already
checked, add `"parent" (hash "device" device "inode" inode)` with that directory's
numbers. If the path names another directory by then, the request fails and nothing
is created. Success returns `"outcome": "ok"` and a `"project"`
object containing the registered `"name"` and canonical `"root"`. Failure messages
identify directories retained after partial creation. To launch afterwards, send
`Spawn` with that project name, its explicit root as `cwd`, and
`"allow_outside_worktree": true` in the spec.

`yinz-agent-restart` requires `RunCommands` and an explicit `"session"` option:
`"resume"` uses the pane's remembered session id, and `"fresh"` starts a new
conversation. Optional `"prompt"` is a string or `json-null`. `"context"` is a
string hash echoed in `CommandPaneExited` to this plugin. Original launch flags,
cwd and target come from the held command. The deferred rejects on refusal,
including a missing resume id or a provider that cannot resume with a prompt.
Its result has `"pane_id"` (for example `(hash "Terminal" 7)`), `"session_id"` (null for
fresh), and `"command"` (executable and argv). Acceptance does not wait for the
provider to start.

```scheme
(yinz-then
  (yinz-agent-restart 7 (hash "session" "resume" "prompt" "Resolve the rebase conflicts"))
  (lambda (reply) (yinz-command "CloseSelf")))
```

This works while pane 7 is suppressed behind the hook plugin. Closing the
plugin reveals the running agent. Its next exit fires `agent_exit` again.
If the hook plugin remains loaded, subscribe to `Hook` to receive each later exit:

```scheme
(define (load config)
  (yinz-on-event "Hook"
    (lambda (event)
      (when (equal? (hash-ref event "point") "agent_exit")
        (define payload (hash-ref event "payload"))
        ;; The pane ID and exit code are strings, as in the initial config.
        (yinz-log (hash-ref payload "agent_pane_id")))
      #f)))
```

`yinz-on-event` subscribes automatically. A raw `update` handler must subscribe
with `(yinz-command (hash "Subscribe" (list "Hook")))`.
The callback receives a hash with `"point"` and `"payload"`. Identical firings also arrive.
Delivery needs no extra permission and goes only to the bound hook instance.

For `agent_exit`, the payload has the same keys and string values that a new
instance receives from this firing. Optional keys, such as `"agent_exit_code"`,
can be absent. The existing instance keeps its initial configuration. Read the
event payload for new values. Closing the instance lets the next firing open a
new hook pane. Other points carry [typed payloads](#headless-hooks).

The hook configuration includes `"agent_session_id"` when known, and later
`PaneUpdate` observations expose `"last_agent_session_id"` even when `"agent"`
is null after `SessionEnd`. Fresh restart clears the old id until the new
conversation reports itself.
`RunCommandInPane` clears the previous session id even for an identical command.
Use `yinz-agent-restart` with `"session" "resume"` to retain the selected session.
A different provider cannot inherit the previous provider's id. Reusing the pane
for a non-agent command removes the remembered id and disarms `agent_exit`.

### Headless hooks

The [Rust waiting hook](../example-plugins/rust-plugin-examples/src/bin/agent-waiting.rs) subscribes in load and uses a fixed ChangeApplicationState grant. The Scheme example below exercises interactive approval.

A plugin bound to `agent_start`, `agent_waiting`, `agent_idle`, `pane_exit` or
`session_start` shows no pane and needs no pane declaration. It receives every
firing, including the first, as a `Hook` event. Payload values are typed JSON:

| Point | Payload |
|---|---|
| `agent_start`, `agent_waiting`, `agent_idle` | `"pane_id"` (number), `"agent"` (nested record), `"previous_state"` and `"command"` (each a string or null) |
| `pane_exit` | `"pane_id"` (number), `"exit_code"` (number or null), `"cwd"` and `"command"` (each a string or null), `"held"` (boolean) |
| `session_start` | `"session_name"` (string), `"client_id"` (number) |

See `HookPayload` and `AgentInfo` in [the protocol reference](PLUGIN_PROTOCOL.md)
for the full types. The `context_menu` and `notification` points deliver
`ContextMenuRequested` and `NotificationRequested` instead of `Hook`.

Receiving hooks needs no permission, but many host commands in the handler do.
This example requests `ChangeApplicationState` for `Notify`, so Yinz asks the user
when the plugin loads, unless they have already allowed it. It subscribes before
the answer arrives: a handler registered only after approval misses the firing
that loaded the plugin. After a denial, notifications stay off until the plugin
is reloaded and the user allows them.

```scheme
;; Bind with: hooks { agent_waiting "file:/path/to/agent-waiting.scm"; }
(define (load config)
  ;; Notify needs this permission. The first firing can arrive while the user decides.
  (define allowed (yinz-wait-for-permissions '("ChangeApplicationState")))
  (yinz-on-event "Hook"
    (lambda (event)
      (when (equal? (hash-ref event "point") "agent_waiting")
        (define payload (hash-ref event "payload"))
        ;; pane_id is a number. agent is a nested record whose detail can be null.
        (define pane (hash-ref payload "pane_id"))
        (define agent (hash-ref payload "agent"))
        (define detail (hash-ref agent "detail"))
        (yinz-then allowed
          (lambda (_)
            (yinz-command (hash "Notify" (list
              (string-append (hash-ref agent "kind") " in pane " (number->string pane) ": "
                (if (string? detail) detail "is waiting for you"))
              (hash "Terminal" pane)
              json-null))))))
      #f))
  allowed)
```

## Workers

`(yinz-register-workers (hash name callback ...))` declares named workers. Each
callback takes message name and string payload. Workers have separate persistent
state and process messages in order. A deferred callback completes before the
next message starts.

Use `(yinz-post-worker worker name payload)` to send a message and
`(yinz-post-plugin name payload)` to reply as a `CustomMessage` event.
`(yinz-worker-name)` returns the current worker name, or false in the parent.
`(yinz-register-worker-events callback)` sets the worker's host-event callback.
Reload cancels and joins the old workers before starting replacements.

## Binary data

File reads, pane output, command output, web response bodies, and plugin-data
`Blob` values use Steel bytevectors.
Use `(bytevector? value)`, `(bytes-length value)`, and `(bytes-ref value index)` to
inspect them. `(yinz-decode-utf8 value)` converts bytes to text with replacement
characters for invalid UTF-8. Bytevectors can be passed directly to file writes,
pane writes, and web request bodies; these commands also accept byte lists.

The worker accepts up to 64 MiB of binary data per event, including the combined
stdout and stderr of a command result. Buffered web responses retain their 64 MiB
limit, and file reads retain their 8 MiB limit. Use streamed output or bounded
reads for larger data.

## JSON, text, and time

| Function | Result |
|---|---|
| `(yinz-json-parse text)` | Parsed JSON; input is limited to 64 MiB |
| `(yinz-json-string value)` | JSON with recursively sorted object keys |
| `(yinz-decode-utf8 bytes)` | Text, replacing invalid sequences; bytevector input is limited to 64 MiB |
| `(yinz-text-width text)` | Terminal column width |
| `(yinz-text-truncate text columns)` | Text clipped by column width |
| `(yinz-text-sanitize text)` | Text without escape sequences and unsafe controls |
| `(yinz-now-ms)` | Monotonic milliseconds |
| `(yinz-wall-clock-ms)` | Unix epoch milliseconds |
| `(yinz-utc-date milliseconds)` | Hash of year, month, day, weekday, hour, minute, second |
| `(yinz-random-integer upper)` | Random integer from zero through `upper - 1` |
| `(yinz-instance-id)` | Unique ID for this plugin instance |
| `(yinz-server-binary)` | Host executable path, or false outside a server |
| `(yinz-server-session)` | Host session name, or false outside a server |
| `(yinz-server-incarnation)` | Host session incarnation, or false outside a server |

## Data

The following helpers preserve the ordinary host permissions and transaction
errors: `yinz-data-define`, `yinz-data-define-all`, `yinz-data-fetch`,
`yinz-data-count`, `yinz-data-apply`, `yinz-data-watch`, and `yinz-data-fetch-all`.
Each takes the namespace first, followed by the definition, request, or mutation
list. `yinz-data-watch` also takes the watch mode. `yinz-data-fetch-all` follows
cursors and rejects missing or nonadvancing cursors.

`(yinz-data-watch-callback namespace request callback [mode])` registers a watch
and calls `(callback rows event)` for each update. It returns `"watch-id"`,
`"initial"` rows, and a `"dispose"` procedure that unregisters the watch.

Data watches include commits from other local Yinz servers that use the same
`plugin-data.db`. The host checks for external commits every 250 ms while watches
exist. Query execution and event delivery can add latency. Plugins do not need
their own polling timer.

Each event contains the latest result of the watched query, with its original
filters, selection, ordering, and limit. Writes between refreshes can coalesce
into one event per watch. Intermediate states can be omitted, including changes
that revert before the next refresh. Unchanged results produce no event, and
local commits do not produce duplicate polling events. Events for each watch
follow refresh order, rather than a global transaction order across servers.

Use the revision read by the value's author as `expect_rev` for read-modify-write
operations. A conflict rolls back the batch. Shared session-owned data must use
both the host ID and session name to distinguish owners.

The following builders are pure. Pass their results to the existing permission-checked commands.

| Function | Result |
|---|---|
| `(yinz-data-eq attribute value)` | Equality predicate |
| `(yinz-data-put entity values [options])` | Put mutation. Values may be an attribute hash or a list of name/value pairs |
| `(yinz-data-attr name kind [options])` | Attribute definition. Kind accepts a symbol or string |
| `(yinz-data-query entity [options])` | Fetch request with the ordinary wire defaults |
| `(yinz-data-row columns-or-response values)` | Hash that pairs columns with decoded row values, including `rev` |

Put options include `"uid"` and `"expect_rev"`. Attribute options include `"indexed"`,
`"full_text"`, `"unique"`, `"required"`, and `"default"`. Query options use wire field names.
Plain strings, numbers, booleans, bytevectors, and `json-null` become tagged data values.
Explicit tags such as `(hash "Int" 7)` are preserved. Row decoding preserves binary bytes.
Column/value count mismatches and malformed builder options produce errors.
These helpers do not fetch a fresh revision before writing.

## Terminal UI

`yinz-ui-text`, `yinz-ui-ribbon`, `yinz-ui-table`, and `yinz-ui-nested-list` return
renderable text. Strings are plain text; `(yinz-ui-styled text options)` adds style
options. Optional coordinates come from
`(yinz-ui-coordinates x y width height [scroll])`.

Build forms with `yinz-ui-form` or `yinz-ui-dialog`. Fields come from
`yinz-ui-input`, `yinz-ui-checkbox`, `yinz-ui-radio`, `yinz-ui-select`,
`yinz-ui-combo`, and `yinz-ui-button`. Use `yinz-ui-handle-key`,
`yinz-ui-handle-mouse`, and `yinz-ui-paste!` to deliver input; read values with
`yinz-ui-value` or `yinz-ui-values`. `yinz-ui-render` returns text and issues a
`ShowCursor` command, using the frame timing described above. `yinz-ui-render-buffer`
returns text and cursor metadata without a host call.

Pass `(hash "wrap" #t "message" "…" "help" "…")` as the dialog options to
wrap title, message, status, and help in terminal display columns. Wrapped dialogs
prioritize the focused control in short viewports and shorten field labels to
leave space for editable values. The default remains single-line chrome.
`(yinz-ui-height dialog width)` measures the unscrolled wrapped height;
`(yinz-ui-height dialog)` retains the single-line height estimate.

Add folder/file browsing to any ordinary text field with
`(yinz-ui-path-field form field-id "directory")` (or `"file"`). Route events to
`(yinz-ui-path-handle-event path-field event)` before your normal form handler.
It returns `#f` for unrelated events, otherwise a form-style action with
`"kind"`, `"id"`, and `"shouldRender"`. `"fieldChanged"` means a selected path
was applied; `"error"` includes `"message"` for your status line.

While that field is focused, **Ctrl-f** opens the builtin Strider picker
with the matching file/directory filter. The current directory value (or a file
value's parent) supplies its search root; an empty value uses the picker's
default root. An optional fourth argument supplies a base directory for relative
roots and empty values, for example `(yinz-ui-path-field form "path" "directory" initial-cwd)`.
Absolute roots are preserved, and browsing leaves the draft unchanged until a path is selected.
Values beginning with `~/` and the value `~` expand using the session's `HOME`
before resolving the picker root. This requires `ReadSessionEnvironmentVariables`;
a missing or empty `HOME` or a denied lookup returns a field error without opening
the picker. Named-user forms such as `~someone` remain literal.
Cancellation preserves the draft and restores field focus. Picker
errors also preserve the draft. Keep routing `PickResult` events; the helper
subscribes when browsing starts. Subscribe to `Key`, `Mouse`, and `PastedText`
for ordinary editing. Call `(yinz-ui-path-cancel! path-field)` when leaving the
form and from `unload` to retire a pending picker. Include the shortcut in your
form's help text. As with `yinz-pick`, browsing uses the normal host permissions.

`(yinz-ui-text-input label [text])` creates a standalone input.
It uses the same key, mouse, paste, render, and cursor operations as forms.
`(yinz-ui-text-input-op input operation [arguments])` supports `"Text"`, `"SetText"`,
`"CursorPosition"`, `"SetCursorPosition"`, `"ReplaceText"`, `"History"`, `"SetHistory"`,
`"DrainText"`, `"Key"`, `"InsertText"`, `"Undo"`, and `"Redo"`.
Cursor positions count Unicode characters. `"ReplaceText"` takes a list of text and cursor position.
Rendering a buffer is pure. Cursor delivery from `yinz-ui-render` uses normal host permissions.

`yinz-ui-markdown` creates a document. `yinz-ui-lines` renders it at a width.
Text helpers include `yinz-ui-wrap`, `yinz-ui-truncate`, `yinz-ui-truncate-ansi`,
`yinz-ui-pad`, `yinz-ui-pad-left`, `yinz-ui-center`, and `yinz-ui-fuzzy-filter`.

`(yinz-ui-image-png id bytes)`, `(yinz-ui-image-place id columns rows)`, and
`(yinz-ui-image-row id row columns)` produce Kitty image output. Check
`ModeUpdate`'s `capabilities.kitty_graphics` before using images.
PNG input is limited to 8 MiB before encoding. Encoding uses the shared Kitty encoder.
Exported constants are `yinz-ui-image-max-id` (the shared encoder's ID limit),
`yinz-ui-image-max-dimension` (the placeholder dimension limit), and
`yinz-ui-image-max-bytes` (8 MiB). Widget, table, and coordinate limits are unchanged.
Large PNG, base64, transport, and decoded buffers can coexist within the worker's existing memory limit.

## Command palette

`(yinz-palette-register id title actions)` registers a provider and returns an
unregister procedure. `actions` is a list or a procedure taking `(query context)`.
Each action is a hash with `"id"`, `"label"`, and `"run"`; optional fields are
`"description"`, `"aliases"` and `"status"`. Action callbacks take `(values context)`.
Providers, actions, and form submissions can return deferred results. Context
procedures include `"onCancel"` (register a callback and return its removal
procedure), `"close"`, `"suspend"` (boolean argument), and `"cancelled"` (query).
Use cancellation callbacks to release obsolete searches when the query changes.

Nested action source callbacks receive `context.viewport` with `visibleIds`
(display order, without duplicates for wrapped rows) and nullable `selectedId`.
These are the provider's original action IDs, not callback handles. Root discovery
and execution omit this field; older hosts omit it everywhere. Before the first
render, `visibleIds` can be empty. The visible source is polled every second, so
keyboard and wheel scrolling are reflected in the next poll. A source can use
these IDs to fetch adjacent pages and return a bounded window of rows.

`selectedId` names the row that the palette must keep: the one the user moved to,
or the automatic highlight once it was drawn with the results of the current query.
Include that action's ID in the replacement window. If it is missing, the palette
highlights no row and Enter does nothing until the user selects one or edits the
query. `selectedId` is null when the highlight may move, such as before the first
render or after a query edit. If the user moves to another row while a request is
in flight and the reply lacks that row, the palette drops the reply and asks again.

Mark a row that reports a state and is not a destination, such as a machine that is
still loading. In Scheme, give the action `"status" #t`. In the Rust SDK, set
`Choice::status`. The palette highlights the first other row instead. A loading row
without the mark is an ordinary choice, so when results replace it, the palette asks
the user to select again. Choosing a status row shows its description, or its label
without one, and does not run its callback, which is still required. When
destinations replace a highlighted status row, Enter waits until the palette has
drawn the new highlight. On the wire this is the action's `"status"` flag, omitted
when false. Hosts older than the flag reject a reply that sets it.

An error from a choice stays in the palette until the next choice or query edit. If
the source later finds that the error is out of date, such as "Still loading" for a
row that is now ready, set `Choice::resolves` in the Rust SDK on any row of its
reply. The palette removes the error only if it still shows exactly `error`, and
shows `replacement` instead if there is one. Repeat it in later replies, because the
palette can discard one. On the wire this is the action's optional `"resolves"`
object with `"error"` and an optional `"replacement"`. Older hosts reject it. The
text of a status row goes away by itself when the row changes or is removed.

Replies still have the 100-action and 256 KiB limits; fetching is cancellable in
the usual way when the query or view changes.

`GetSessionInventory` takes a request ID and requires `ReadApplicationState`.
Reuse the ID while the picker is open. A new ID starts discovery on the acting
client's machine. The reply contains `current_machine` and `entries`. Each entry
contains `destination`, nullable `name`, `status`, `current`, and `saved`.
Destinations are `"CurrentServer"`, `"Local"`, or `(hash "Remote" host)`.
Only current-server entries include saved sessions. A null name identifies a
host status row. `GetSessionList` keeps its server-local behavior.
The stock client sends `current_server_only` as `#f` and the host preserves the
flag when merging a successful client's entries. Rust readers of
`yinz_types::session_destination::Inventory` default an omitted flag to false.
When the acting client predates session requests, the reply arrives at once
with `current_server_only` set to `#t`, `current_machine` set to
`"CurrentServer"`, and only current-server entries. Switch to those entries with
`SwitchSession`; `SwitchSessionDestination` preparation fails for such a client
with a message asking the user to reattach with a current build, and
cancellation succeeds.

To switch to a tab or pane of another session on the server, include
`"tab_incarnation"` in `SwitchSession` with the `"incarnation"` from that tab's
`GetSessionList` entry. A later tab can reuse a closed tab's `"tab_id"`, and the
listed position can be out of date. The host then confirms the choice with the
live session first. It raises an error and leaves the client attached when the
tab or pane is gone or the session cannot confirm it. Servers that predate
incarnations omit the value, and their tabs and panes cannot be confirmed.

`SwitchSessionDestination` requires `ChangeApplicationState`. Send
`(hash "Prepare" (hash "id" id "target" (hash "destination" destination
"name" name "saved" #f)))`. Poll with `(hash "Status" id)` until the reply is
`"Ready"`. Send `(hash "Commit" id)` to hand off, or `(hash "Cancel" id)` to stop.
Cancellation also accepts an inventory ID. Preparation returns `"Pending"` and
keeps the source attached. Errors leave the source attached and release the
destination. Remote targets must be remembered hosts or the current connection.
Use `"saved" #t` only for a saved session on `"CurrentServer"`.
Stock clients reply with `"Pending"`, `"Ready"` and `"Complete"`. If a correlated
successful client reply carries an inventory, the host forwards it as
`(hash "Inventory" inventory)`. The Rust type
`yinz_types::session_destination::ClientReply` covers these tagged replies.

Return a view hash with `"type"` equal to `"text"`, `"actions"`, or `"form"`.
Action views with a `"source"` can supply an `"onClose"` procedure. The SDK calls
it with the original acting client when the view is released or dismissed.
Use it to cancel inventory work that belongs to the view.

Action and form views accept an optional `"description"` string. The palette
wraps this text below the title or search field. Omit it for no description.
Display text uses Markdown by default for native and plugin providers. This includes
result labels and descriptions, provider headings, view titles, form labels,
help and errors, submit labels, and secondary action labels. Text views and view
descriptions support block Markdown, including headings, lists, code blocks, and
tables. Result rows keep their two-line limit. Labels use a single logical line.
Links show their destination but do not open it.

Action views also accept optional ordered `"columns"`; actions accept optional
ordered string `"cells"`. For example:

```scheme
(hash "type" "actions" "title" "Issues"
  "columns" (list (hash "header" "Issue number" "width" 12)
                  (hash "header" "Type" "width" 10)
                  (hash "header" "Subject" "maxLines" 3)
                  (hash "header" "Submitter" "width" 14)
                  (hash "header" "Updated (UTC)" "width" 16))
  "actions" (list (hash "id" "42" "label" "Issue 42: Unicode rendering"
    "cells" '("42" "Feature" "A long subject with Unicode 雪" "Zoë" "2026-10-29 12:00")
    "run" (lambda (values context)
      (hash "type" "text" "title" "Issue 42" "text" "Opened issue 42")))))
```

Each column has a nonempty plain-text `"header"`, optional preferred `"width"`
(1–512 terminal cells), and `"maxLines"` (1–3, default 1). At most one column may
omit width; it fills remaining space. Preferred widths shrink in narrow terminals,
and columns may disappear at extreme widths. Up to 16 columns are supported.
Cells and headers are literal text, including Markdown punctuation. Cells wrap
up to maxLines, with an ellipsis on truncation; metadata with maxLines 1 truncates.
Permitted newlines and tabs in cells display as spaces. Headers stay visible
while scrolling whenever space permits a header and an action.

Every action with cells must supply exactly one string per column, including in
`"source"` refresh results. Omit cells for ordinary full-width actions in the same
view. Cells require columns on the containing action view; root provider results
and form actions cannot use them. Omit both fields for the existing appearance
and two-line label limit. Labels, descriptions, aliases, IDs and callbacks keep
their existing roles; search uses labels and aliases, so include searchable cell
content there as needed. A wrapped row remains one keyboard/mouse selection and
executes its original callback. Display data, including cells and headers, shares
the existing 256 KiB reply limit and terminal-control validation.

The display wire API uses the same `columns`/`cells` keys and column object shape
(`header`, optional `width`, `maxLines` defaulting to 1). The SDK replaces `run`
with the private `handle` as usual. Absent cells and empty columns are omitted on
wire serialization. See [the runnable generic table plugin](../example-plugins/rust-plugin-examples/src/bin/palette-table.rs).

Search matches displayed labels and aliases. Editable values, choice values,
queries, IDs, and callback handles remain literal. Escape Markdown punctuation
with a backslash when you need literal display text. In Scheme strings, write
`"\\*literal\\*"` to display `*literal*`. Use `(yinz-markdown-escape value)` for dynamic names and paths before
inserting them into display text.

For example, an action can open a form and then show a Markdown text view:

```scheme
(yinz-palette-register "example" "**Example**"
  (list (hash "id" "write" "label" "**Write** a message"
    "description" "Enter a message in the `text` field."
    "run" (lambda (values context)
      (hash "type" "form" "title" "**Message**"
        "description" "## Instructions\n\nEnter the message below."
        "fields" (list (hash "type" "text" "id" "text" "label" "**Text**"))
        "submitLabel" "**Continue**"
        "onSubmit" (lambda (values context)
          (hash "type" "text" "title" "**Done**"
            "text" "# Message received\n\nThe form was submitted.")))))))
```

A form has `"title"`, `"fields"`, and an `"onSubmit"` callback. Set
`"confirmation"` to true for a confirmation form. Directory and file fields add
a picker action. Completion can return
`(hash "type" "complete" "notification" "Saved" "view" view)`.
Errors retain the current form and show its inline error. The SDK scopes callback
handles to the provider, opening, and acting client, and removes them on teardown.

## Default keybindings

`(yinz-register-default-keybindings bindings)` registers a list of hashes with
`"mode"`, `"key"`, and either `"actions"` or `"handler"`. Action entries are names
or hashes with `"name"`, `"args"`, `"props"`, and `"children"`. A handler receives
the keybinding pipe message and can return `#t` or a deferred result. Only messages
from a host keybinding invoke these handlers. Registering again replaces the
previous defaults and handlers.

## Local project identification providers

A shared Scheme plugin can identify projects without Git:

```scheme
(yinz-project-register-provider (hash "id" "marker" "priority" 100)
  (lambda (cwd)
    ;; Return json-null (or #f) for no match, or a deferred result.
    (hash "identity" "stable-work-id" "root" "/work/example" "name" "Example")))
```

The helper installs a `project-identify:<provider-id>` RPC handler before registration.
A plugin can register multiple IDs with separate callbacks; registering an ID again
replaces only that callback. The callback receives a local absolute working directory.
Return an object with `identity`, `root`, `name`, and optionally `branch`. The host checks that the root
is an existing absolute directory and canonically contains the requested directory.
Identity and name must be nonempty and have no control characters. Unknown fields
are rejected; a provider cannot set host identity or another provider's namespace.

Provider IDs use 1–32 lowercase letters, digits, underscores, or hyphens. IDs must
be unique; `git` is reserved. Higher integer priorities run first, with ties sorted
by ID. Custom providers precede Git. A location's complete provider chain has five
seconds; errors, invalid results, and timeouts are logged and fall through to the
next provider or Git. Registration belongs to the plugin generation and is removed
on unload or crash. Reload and registration changes invalidate cached local results.

Choose an identity that stays stable across renames and checkouts. Two roots that
return the same identity from the same provider share one project. Identical IDs
from different providers remain distinct. Do not use a branch as project identity.
Explicit project registrations and tab assignments remain overrides. Agent
checkouts can create saved projects; ordinary shells receive labels without
creating registry entries. Remote panes continue to use Git; SSH paths are never
sent to these providers.

Registration and reading providers (`yinz-project-providers`) require
`RunCommands`. RPC requires `MessageAndLaunchOtherPlugins`. Filesystem commands
and subprocesses require their usual permissions; registration grants no additional
authority. The host commands are `RegisterProjectProvider`, `GetProjectProviders`,
and the subscription event is `ProjectProvidersChanged`. Returned descriptors
include host-owned `plugin_id` and `generation` fields.

Stage the [Rust marker provider](../example-plugins/rust-plugin-examples/src/bin/marker-project.rs) as described in [Rust manifest examples](PLUGINS.md#rust-manifest-examples).
Create `.yinz-project/identity` and `.yinz-project/name` text files in a project
root, then load the example as a shared background plugin:

```kdl
load_plugins {
    "file:/absolute/path/to/marker-project/plugin.kdl" { shared true; }
}
```

For example, put `my-workspace` in `identity` and `My workspace` in `name`.
Copy those marker files to another checkout to group both roots together. The
example searches upward for the nearest marker directory and has no Git dependency.
The executable reads local marker files directly under the invoking user’s account.

## Session release updates

`(yinz-command "UpdateYinz")` starts a coordinated stable update of the acting
client's session. `(yinz-command "UpdateYinzPrerelease")` opts that operation into
the highest published SemVer release, including stable releases and prereleases.
Both require `RunCommands`. The session protocol commands are `Start` and
`StartPrerelease`, respectively. `UpdateYinzFromSource` / `StartSource` still
select the registered repository's local main build.

`YinzUpdateStatus` reports the channel, pinned version, and progress.
Preparation waits up to 60 seconds for pending session work to drain; failures
restore the session through the existing recovery process. Retrying an
interrupted update preserves its channel and selected version, including when a
different update action is used. Missing channel fields in older journals mean
stable. Participants without prerelease support fail with instructions to update
manually. This opt-in never changes the installation's future default channel.

## Client timezones

`(yinz-client-timezone [client-id])` returns the selected client's validated
reusable rule string, or `json-null` when unavailable. With no argument it queries
the acting client, including shared callbacks, deferred continuations and workers.
Reports may be IANA names (`"America/Chicago"`), POSIX rules, fixed offsets
(`"+05:30"`), or anonymous historical rules encoded as `tzif:` plus base64 TZif.

`(yinz-client-utc-offset epoch-ms [client-id])` explicitly selects that client and
returns seconds east of UTC at that epoch, including DST, or `json-null`. Raw
`GetLocalUtcOffset` also accepts a `"timezone"` selector for any supported report.
The `"client_id"` and `"timezone"` selectors are mutually exclusive. Unavailable
selected rules and out-of-range instants return null. Omitting both selectors in
the raw command retains its server-local behavior, as does `GetLocalTime`.
Timezone queries and `ClientTimezoneChanged` require no permission.

`json-null` means the selected client is attached but has no usable report. With
no argument, `yinz-client-timezone` also returns `json-null` after the acting
client detaches. An explicit client ID that no current attachment holds, such as
one retained after its client disconnected, raises the Scheme error
`timezone client has disconnected` instead. `yinz-client-utc-offset` always
selects a client, so it raises in both cases. Catch the error where a retained
ID may be stale; this handler treats every failure as an unknown zone:

```scheme
(define (zone-or-unknown client-id)
  (with-handler (lambda (_) json-null)
    (yinz-client-timezone client-id)))
```

Subscribe to `ClientTimezoneChanged` for an attachment snapshot and live changes:
`(hash "ClientTimezoneChanged" (hash "client_id" 2 "timezone" "Asia/Kolkata"))`.
Null denotes an unknown zone or disconnect, and the payload does not say which.
Events describe every subject client, including clients other than the instance
owner. The subject does not become the callback actor: pass its ID explicitly to
query its offset. Cache presentation per client, invalidate on events, and accept
duplicate subscription snapshots. On null, clear the subject's cached zone and
offset and show it as unknown; do not query the subject in response, because the
query raises after a disconnect.
Each new attachment publishes even if its report matches an earlier attachment.
Long-running and headless plugins receive the same subscription snapshots.

`ListClients` entries and palette callback contexts contain nullable `timezone`
fields. Listing requires `ReadApplicationState`; palette contexts reflect the
requesting client's current report at discovery, refresh and execution.

The native HTTP transport is available to a configured Steel web plugin via
`yinz-web-dispatch` and the raw `HttpRespond`, `HttpAssets` and `HttpPublish`
commands. See [the protocol](PLUGIN_PROTOCOL.md#authenticated-http-transport)
for request hashes, permission gates, limits and generation ownership. Assets
are frozen at publication; edits require republication or reload. Allowlisted
static files below a relative `static` component are retained with builtin
Scheme generations across installation exchange. The safe HTML/routing SDK,
the deferred agent-view helper and the standard agent app are documented below.

## Safe HTML and web SDK

The embedded SDK is available in every worker. The configured web plugin needs
`RunCommands` for publication, replies and native agent views. Register routes
at initialization; call publication functions from `load` after permission is
granted. Helpers compose the existing host commands and cannot bypass host
identity, source confinement, generation ownership or permissions.

```scheme
(define (load configuration)
  (yinz-then (yinz-wait-for-permissions '("RunCommands")) (lambda (_)
    (yinz-web-assets "/static/" "static")
    (yinz-web-page "/" "text/html; charset=utf-8"
      (lambda () (yinz-html-document
        (yinz-h "title" (hash) "Status")
        (yinz-h "main" (hash) "Ready")))))))
(yinz-web-route "GET" "/api/greeting/:name"
  (lambda (request) (yinz-web-json
    (hash "hello" (yinz-web-param request "name")))))
(yinz-web-route "GET" "/api/later"
  (lambda (_) (yinz-then (yinz-sleep 10)
    (lambda (_) (yinz-web-text "Ready")))))
```

### Markup and trust

| API | Contract |
| --- | --- |
| `(yinz-h tag attrs child ...)` | Immutable opaque native node; lowercase supported tag and string-keyed attribute hash. |
| `(yinz-html value ...)` | Render text, native nodes or list fragments to a string. Strings/numbers escape `& < > " '`. False and `json-null` disappear. Hashes, true, vectors and arbitrary custom values fail. |
| `(yinz-html-document head body [attrs])` | Trusted document with doctype, head/body and default `lang="en"`; optional attributes replace the default hash. |
| `(yinz-html-escape string)` | Escape text; the returned string remains ordinary text, so inserting it as a child escapes it again. |
| `(yinz-html-raw string)` | Explicit trusted markup, for plugin-authored constants only. Never pass agent output, hashes, request data or Markdown to this escape hatch. |
| `(yinz-html-json-script id value)` | Trusted inert `application/json` script. JSON escapes `< > &` and U+2028/U+2029, including closing-script text. Read with `JSON.parse(element.textContent)`. |
| `(yinz-markdown->html string)` | Trusted safe Markdown HTML (CommonMark plus GFM strikethrough and tables); input at most 1 MiB. Raw HTML becomes escaped text, images become alt text, links retain only HTTP/HTTPS/mailto, relative paths and fragments with `rel="noopener noreferrer"`, and table alignment uses CSS classes without inline styles. |
| `(yinz-html-form attrs child ...)` | Fetch-driven semantic form with fixed `method="post"` and required root-relative action. Submission overrides are refused. |

Construction and emission enforce depth 64 (including fragments and reused
native nodes) and 4 MiB UTF-8 output. JSON input has an additional conservative
structural budget before copying. Raw HTML can bypass the element policy and
therefore belongs exclusively to trusted plugin authors.

Supported elements: `html head body title meta link script noscript div span p a
img br hr main header footer nav section article aside h1 h2 h3 h4 h5 h6 ul ol li
dl dt dd pre code kbd samp blockquote strong em b i s small sub sup mark table
caption thead tbody tfoot tr th td button input label select option textarea
fieldset legend details summary time progress meter`. `form` requires the
separate constructor. SVG, MathML, custom tags, namespaces, raw style, iframe,
object, embed and base are outside this safe subset.

All ordinary elements allow `id class title lang dir role tabindex hidden` and
lowercase `data-*`/`aria-*`. Additional attributes are:

| Element | Attributes |
| --- | --- |
| a | href, rel, target |
| img | src, alt, width, height, loading |
| link | href, rel, type; rel must be stylesheet, icon or manifest |
| meta | charset, name, content; never http-equiv |
| script | src, type only; nonempty same-origin root-relative src required; type absent, module or text/javascript; no children |
| form | action, method (post), autocomplete, novalidate |
| input | type, name, value, placeholder, autocomplete, disabled, checked, required, readonly, min, max, step, minlength, maxlength, multiple, autofocus |
| button | type, name, value, disabled |
| label | for |
| select | name, disabled, required, multiple |
| option | value, selected, disabled |
| textarea | name, rows, cols, placeholder, required, readonly, disabled, maxlength |
| th, td | colspan, rowspan, scope, headers |
| ol | start, reversed |
| time | datetime |
| details | open |
| progress, meter | value, min, max |
| fieldset | disabled |

Attribute strings/numbers are quoted and escaped. True is allowed only for
supported boolean attributes; false/null omit an attribute. `on*`, `style`,
`srcdoc`, `srcset`, `ping`, background URLs and submission overrides are refused.
Void elements refuse content. General `a` URLs accept root-relative paths,
fragments, HTTPS and mailto; resources/forms/scripts accept only root-relative
paths. Controls, whitespace, backslashes, authority-relative URLs, encoded
slash/control redirects and entity-looking scheme prefixes fail closed. Scheme
matching ignores case. This conservative API rejects ambiguous URLs instead of
trying to repair them. Markdown additionally allows HTTP and relative links.

The native CSP stays `form-action 'none'` with external same-origin scripts only.
A login form must include labels, an accessible status area and a visible or
`noscript` explanation that JavaScript is required. Its external script must
`preventDefault()` and POST JSON to `/api/login` with `fetch`; update the status
on both success and failure. No-JavaScript submission is blocked by CSP. Never
put passwords in a GET URL or bootstrap data. Inert JSON scripts are a dedicated
constructor; ordinary scripts cannot accept inline code or `application/json`.

### Routes, responses and request lifetime

`(yinz-web-route method pattern handler)` accepts GET, HEAD, POST or `*` and
returns an unregister thunk. Patterns contain literal segments, `:name` and a
final `*rest`. Names must be unique identifiers; rest is slash-joined and can be
empty. Requests already contain decoded segments: the SDK never decodes again.
Trailing slash variants match identically. Specificity compares the first
differing segment: literal > parameter > rest, then exact ending > rest. Method
rank follows path specificity: exact > `*`, or HEAD > GET fallback > `*` for
HEAD requests. A literal GET fallback thus beats a parameter HEAD route. The
handler still sees `method="HEAD"`; the native listener alone strips the body
and sets representation content-length. GET/POST never match HEAD-only routes.
Equivalent ties keep earliest registration; identical method/pattern replaces
in place, and an old unregister thunk cannot remove the replacement.

Handlers receive a fresh hash with `params`, preserving the complete native
request (auth, nullable client/body, query_pairs, server.session and deadline).
`yinz-web-param request name`, `yinz-web-query request key [default]` and
`yinz-web-header request name` return false if absent (or the query default).
Header lookup ignores name case. `yinz-web-body-json request` requires
application/json (parameters permitted) and valid nonempty JSON; valid null is
`json-null`. Missing/wrong media type or bad JSON yields typed 400 `bad_json`.

Responses are hashes with `status`, `headers` and string `body`. Constructors:
`yinz-web-json value [status]`, `yinz-web-html value [status]`,
`yinz-web-text string [status]`, `yinz-web-error status code [message]`,
`yinz-web-redirect root-relative-path` (303) and `yinz-web-not-modified` (304).
HTML responses escape ordinary strings; explicit trusted values insert markup.
Status is an integer 200–599; 304 has an empty body; nonempty bodies need
content-type; body limit is 4 MiB. Only content-type, etag, cache-control, vary,
retry-after, safe 3xx location and nonempty `x-yinz-*` headers are supported.
The native listener still enforces security headers and API no-store policy.

Sync/deferred handlers run through the existing async lifecycle. Unmatched
routes return 404. Raised/rejected or invalid responses return generic 500
`internal`; details stay in local logs. Each dispatch has a private one-response
token, with 64 active slots and 1,024 recent IDs. Old native reply ownership is
the final duplicate fence. Send failures are logged without a second reply.

A callback failure in a handler-created `yinz-after` or `yinz-every` (including
fire-and-forget timers and rejected deferred callback results) fails only its
request. Timer delivery succeeds, and other requests and published pages stay
available. Timers created outside a request keep their existing plugin-wide
failure behavior. Local web diagnostics retain the original failing source file
and line for synchronous and deferred exceptions, including imported helpers.
Plain-string rejections have no invented source location. Diagnostics keep at most
64 records, 2 KiB of message and the primary source span per record, and 16 KiB
per formatted record within the existing 4 MiB log budget. Optional call stacks
are omitted; truncation/dropped records are marked. Logging saturation does not
fail a handled request. These diagnostics never enter HTTP responses or frames.

Handler-created deferreds, chains, event listeners, waits, timers and RPCs belong
to a private request scope, including work created in resumed continuations.
Completion/deadline/unload closes that scope, detaches observations and retires
owned operations even when custom cancellation never acknowledges. Closed-scope
callbacks cannot run late. The native timeout owns 504: SDK deadline cleanup
sends no competing response. Pre-existing operations are borrowed, survive for
other consumers, and lose only the request's observers. Create long-lived work
outside handlers (normally in load). Local cleanup cannot roll back native
commands already sent or stop remote effects through a new cancellation protocol.
Outside request scopes, existing async cancellation and string-error semantics
remain unchanged.

### Agent views, pages and override hooks

`(yinz-agent-view request)` sends the existing 64 KiB native AgentView request
and returns a correlated deferred. A listener and 40-second monotonic timer are
installed before sending. Success resolves `reply.ok`, including false/null.
Errors reject a bounded versioned JSON string; `(yinz-agent-view-error string)`
decodes only this envelope to `{yinz_agent_view_error,code,message,op,origin}`
or false. The origin distinguishes native, timeout, cancel and SDK failures.
Malformed correlated replies reject; unrelated/duplicate/late replies do nothing.
All exits release listener/timer/correlation state. Host timers themselves
cannot be unarmed; later events are harmless.

```scheme
(yinz-web-route "GET" "/api/agents" (lambda (_)
  (yinz-catch
    (yinz-then (yinz-agent-view (hash "op" "list")) yinz-web-json)
    (lambda (failure)
      (define detail (yinz-agent-view-error failure))
      (yinz-web-error (yinz-web-agent-error->status detail)
        (if detail (hash-ref detail "code") "failed"))))))
```

`yinz-web-agent-error->status` accepts the decoded hash or encoded error:
invalid=400, not_found=404, target_changed/launch_conflict/launch_rejected/destination_closed=409, paused/unavailable/launch_unknown=503,
failed/unknown=502. Native unavailable for focus=409; SDK timeout for focus=503.
An uncaught rejection still returns generic 500; explicit catches opt into
expected-error mapping without exposing arbitrary exception text.

`yinz-web-assets prefix directory` freezes plugin-relative or approved builtin
assets through HttpAssets (four prefixes). For plugins installed under
`plugins/builtins/`, keep web assets under a `static` directory to retain them
across installation exchanges. `yinz-web-page path mime thunk`
retains a render thunk and immediately publishes; replacement uses the same
slot (16 pages, 512 KiB each). Public canonical paths cannot claim `/api`.
HTML MIME `text/html; charset=utf-8` renders safe values; plain text
`text/plain; charset=utf-8` requires a string; `application/manifest+json`
serializes JSON. Native source/path ownership and freezing remain authoritative.

`yinz-web-hook-define name default`, `yinz-web-hook-wrap! name wrapper`,
`yinz-web-hook name arg ...` and `yinz-web-hook-names` provide sorted named
extension points. Latest wrapper is outermost and receives `(next . args)`;
call `(next replacement-arg ...)` to pass explicit arguments. Replacing a
default preserves wrappers. Defining/wrapping republishes every retained page;
all render results/sizes are checked before the first send. Recursive mutation
or publication fails. Publication is per page, so a later host failure can
leave generations mixed; that page keeps its previous native snapshot and the
failure remains observable. There is no multi-page transaction guarantee.

### Standard agent app

`(yinz-web-agent-app configuration)` installs the mobile agent app that the
builtin `web` plugin serves (see [WEB.md](WEB.md#builtin-mobile-app)). It
registers the routes below and the default hooks, freezes
`builtin:web/static` under `/static/`, and publishes `/` and `/login` through
the `document` hook. It returns `json-null`.

Evaluating the SDK only defines the app; no host commands are sent until the
call. The call sends `HttpAssets` and `HttpPublish`, so make it from `load`
once `RunCommands` is granted. It installs once per runtime: after a
successful call, later calls do nothing and ignore their configuration. A
failed call raises; each step replaces its own registration, so calling again
reinstalls everything. Only `title` is read from the configuration (1–64
characters, not blank, no control characters; otherwise `yinz`). The page
bootstrap is a fixed public object of title, poll intervals, quick keys and
request timeouts.

#### Pane annotations in web hooks

Pass a proper list of keys as the optional second argument to
`yinz-web-agent-app`. The first install validates the keys before registering
routes or publishing pages. Each key names one literal top-level pane entry.
Supply up to eight distinct, case-sensitive ASCII strings of at most 128 bytes
each. Use at least two dot-separated segments matching `[A-Za-z0-9_-]+`.
Omission and `'()` both keep the ordinary request and wrapper contracts.
A configured file plugin needs `RunCommands` to serve the app and
`ReadApplicationState` to receive selected entries. With only the first
grant, it can still render the ordinary views.

On opt-in, an `agent-list` row and the `live` row passed to `agent-header`
can contain a string-keyed `pane_annotations` hash. Values keep their JSON
types. Use `hash-contains?` to distinguish a present `json-null` from an
absent key. Missing or inaccessible entries and entries that exceed a limit
are skipped. An empty projection omits the field.

The host considers the native sorted rows in order and tries each key in
declaration order. Compact UTF-8 JSON after escaping may use up to 4 KiB per
value, 8 KiB for one projection object and 64 KiB across all added response
fields including punctuation. Entry depth starts at one and may reach 32.
An entry that does not fit leaves room for later keys and rows.

Selection uses the live pane captured for the row, even before a conversation
or run exists. Moves and in-place command respawns retain the pane's tags.
A writer tracking an issue per run updates or removes the old tag on
reassignment. Closing a pane removes its tags. A new pane with the same
terminal number supplies its own current entries. Peer values come from the
last available checkpoint for a unique instance-scoped selector. List and
History can observe different snapshots. Ambiguous and unscoped peers,
stored-only history and hit pages supply no annotations.

The standard app reserves `pane_annotations` throughout an opted-in list
wrapper's returned rows. After all list wrappers finish, it removes that
member from every hash, including copies nested in arrays, before calling
`agent-row` and serializing the rows. Other fields survive, including
deliberately derived badges and links. History passes the private live row to
`agent-header` and publishes its ordinary live fields, including pending
questions and permissions. Selectors and private maps stay out of the standard
public bootstrap. A wrapper controls anything it explicitly publishes.

The example below waits for both `RunCommands` and `ReadApplicationState`
before installing routes or publishing pages. Denying either grant leaves this
configured app unavailable. To retry, correct the permissions and reload the
effective configured plugin in the same session using the
[configured-plugin reload instructions](WEB.md#listener-ownership-and-recovery).

This configured plugin derives a badge and an escaped Timeline anchor. It
preserves each row's native identity, including `id`, `ref`, `run` and peer
`detail_id`. The list card already supplies its own anchor. A bound local
link can follow a replacement run. A scoped peer uses its full detail selector.
Both can omit the run until one is available. An unscoped peer with a retained
run uses its public id and `bind=0`, the fragment spelling of the JavaScript
section API's `bind: false`. That link stays on its archive. An unscoped
peer without a run has no destination.

```scheme
(define (field object key)
  (and (hash? object) (hash-contains? object key) (hash-ref object key)))
(define (issue-id row)
  (define id (field (field (field row "pane_annotations") "swamp.issue") "id"))
  (and (string? id) (not (equal? id "")) id))
(define (component text)
  (define hex "0123456789ABCDEF")
  (apply string-append
    (map (lambda (b)
        (if (or (<= 65 b 90) (<= 97 b 122) (<= 48 b 57) (member b '(45 46 95 126)))
          (string (integer->char b))
          (string #\% (string-ref hex (quotient b 16)) (string-ref hex (modulo b 16)))))
      (bytes->list (string->bytes text)))))
(define (timeline row)
  (define detail (field row "detail_id"))
  (define scoped (and (not (field row "current_session")) (string? detail)
      (regex-match? (regex "^peer-detail:v1:[0-9a-f]{64}$") detail)))
  (define bound (or (field row "current_session") scoped))
  (define id (if scoped detail (field row "id")))
  (define run (field row "run"))
  (define has-run (and (string? run) (not (equal? run ""))))
  (and (string? id) (or bound has-run)
    (string-append "#/a/" (component id) "?"
      (if has-run (string-append "run=" (component run) "&") "")
      "tab=timeline" (if bound "" "&bind=0"))))
(define (decorate row)
  (define href (timeline row))
  (define linked (if href (hash-insert row "timeline_href" href) row))
  (define issue (issue-id row))
  (if issue
    (hash-insert linked "badges"
      (append (or (field row "badges") '()) (list (hash "text" issue "tone" "info"))))
    linked))
(define (install configuration)
  (yinz-web-agent-app configuration '("swamp.issue"))
  (yinz-web-hook-wrap! "agent-list" (lambda (next rows) (map decorate (next rows))))
  (yinz-web-hook-wrap! "agent-header" (lambda (next context)
      (define row (field context "live"))
      (define issue (issue-id row))
      (define href (timeline row))
      (list (next context) (and issue href (yinz-h "a" (hash "href" href) issue))))))
(define (load configuration)
  (yinz-then (yinz-wait-for-permissions '("RunCommands" "ReadApplicationState"))
    (lambda (_) (install configuration) #f)))
```

The [tested wrapper](../yinz-steel-builtins/fixtures/testing-fixtures/web-annotations.scm)
also composes a second list wrapper that keeps nested copies of the source row.

#### Routes

Every route is authenticated by the native listener before dispatch. GET
routes take query parameters; POST routes take a JSON object. Each forwards one
native agent-view operation (see
[the protocol](PLUGIN_PROTOCOL.md#native-agent-views)) and returns its payload
as JSON, with only the listed `*html` fields added.

| Route | Parameters | Native op | Added fields |
| --- | --- | --- | --- |
| `GET /api/agents` | none | `list` | each row's `html` (rows pass through `agent-list` first) |
| `GET /api/history` | `run` (required), `agent`, `query`, `from`, `worker`, `before`, `after_revision`, `tz` | `history` | `header_html`, `details_html`, each event's `html` |
| `GET /api/hit` | `run`, `revision` (both required), `tz` | `hit` | as history |
| `GET /api/event` | `run`, `revision` (both required), `tz` | `event` | `html` |
| `GET /api/tools` | `run` (required), exactly one of `revisions` or `range`, `before` (range only), `tz` | `tools` | `html`; range mode keeps `page` unchanged |
| `POST /api/file` | `run`, `path` (nonblank, at most 4096 bytes) | `file` | none |
| `GET /api/usage` | `agent` (required) | `usage` | none |
| `GET /api/prompts` | none | `prompts` | none |
| `POST /api/agent/assistant-reply` | `agent`, `run`, `filter` | `assistant_reply` | none |
| `GET /api/agent/launch-choices` | optional `project` | `launch_choices` | none |
| `POST /api/agent/launch` | `submission_id`, `kind`, `project`, `checkout`, optional numeric `group` | `launch` | none |
| `POST /api/agent/dupe` | `submission_id`, `agent` | `dupe` | none |
| `POST /api/agent/fork` | `submission_id`, `agent`, `kind` | `fork` | none |
| `POST /api/agent/launch-status` | `submission_id`, `agent` | `launch_status` | none |
| `POST /api/agent/destinations` | `agent` | `destinations` | none |
| `POST /api/agent/move` | `agent`, `destination` | `move` | none |
| `POST /api/agent/close` | `agent` | `close` | none |
| `POST /api/agent/prompt` | `agent`, `submission_id`, `text` | `prompt` | none |
| `POST /api/agent/submission-status` | `agent`, `submission_id` | `submission_status` | none |
| `POST /api/agent/discard-submission` | `agent`, `submission_id` | `discard_submission` | none |
| `POST /api/agent/focus` | `agent` | `focus` | none; replies `{"ok":true}` |
| `POST /api/agent/screen` | `agent`, optional `lines` (1–200, default 80) | `screen` | `html` from the response's `output` |
| `POST /api/agent/term` | `agent`, optional `after` cursor | `terminal` | none |
| `POST /api/agent/term/input` | `agent`, `data` (base64 keyboard bytes, `{"mouse":"<base64>"}` for mouse reports, or a key such as `{"bare_key":"Enter","key_modifiers":["Shift"]}`) | `terminal_input` | none |
| `POST /api/agent/term/stream` | `agent`, optional `after` cursor | `terminal_stream` | `input`: true while the SDK's own `term/input` route serves terminal writes. A successful reply admits the native terminal socket for that agent, so a hook that refuses it keeps the browser on polling. Socket output bypasses `term`, so replacing or removing that route makes this one answer `403 stream_refused` and the browser polls through it instead. Socket input bypasses `term/input`, so replacing or removing that route sets `input` to false and the browser writes through it instead; see [WEB.md](WEB.md#terminal-socket) |
| `POST /api/agent/question/answer` | `agent`, `run`, `submission` with the live question token and ordered answers (`id`, zero-based `choices`, optional `text`) | `answer_question` | none |
| `POST /api/agent/keys` | `agent`, `keys` (1–8 native key names) | `keys` | none |

For a live Claude or Codex conversation, `GET /api/history` includes the open
question group in `live.pending_question`. A null value clears the form. If
the owner or its supervisor is unavailable, history still returns events and
sets `live.question_unavailable` to true. Clients can retain the draft in
memory for the same agent, conversation and run. Enable submission again when
the owner returns the same question token.

`GET /api/agent/launch-choices` returns the serving session name in `session`.
Supply a `group` ID from that session to open a new tab in that group. Omitting
`group` opens a new tab in the active group. An explicit group must still exist
when the server reserves the tab.

After launch, poll `GET /api/agents` for a complete local `AgentRef` whose row
matches the receipt's `session`, `pane_id` and provider (`kind`). Send
`{submission_id, agent}` to `POST /api/agent/launch-status` using the original
submission ID. Open the conversation only after verification returns the
expected `{session, pane_id, agent}`. A stale receipt or changed target returns
HTTP `409` with `target_changed`. To recover, resend the saved body to the original launch, dupe, or fork endpoint with the same submission ID.

Prompt, keys and screen return the native `{response:AgentResponse}` with
HTTP `200` for every outcome, including `timed_out`, `target_changed` and
`status_unavailable`; clients must inspect `response.outcome`.

Query encoding:

- Each parameter appears at most once. Unknown or repeated names are rejected.
- `run`, `agent` and `worker` are nonblank, at most 512 UTF-8 bytes and contain
  no control characters. `query` allows 1024 bytes and may be empty; `tz` 64.
- `from`, `after_revision` and `revision` are 1–19 ASCII digits below
  `9223372036854775807`. `revision` must be positive; the others may be 0.
- `revisions` is a comma-separated list of 1–30 positive revisions, for
  example `revisions=4,5,7`.
- `before` and `range` are JSON text, at most 4096 bytes, as produced by
  `JSON.stringify` on the native objects: `before` is exactly
  `{"created_at_ms":integer|null,"revision":integer}` and `range` is exactly
  `{"start":cursor|null,"end":cursor|null,"worker":string|null}`.
- The native exclusions apply before dispatch: `before` with `after_revision`;
  `from` with `before`, `after_revision` or `worker`; a nonempty `query` with
  `before`, `after_revision` or `worker`.

A native `navigation` request maps to a URL by dropping `op`, null fields and
an empty `query`, writing numbers in decimal, joining arrays with commas,
JSON-encoding objects and adding `tz`. For example,
`{"op":"history","run":"R","agent":"live:main:7","after_revision":42}` becomes
`/api/history?run=R&agent=live%3Amain%3A7&after_revision=42&tz=Europe%2FBerlin`.

POST bodies accept only the listed keys, and all except `lines` are required.
`agent` is exactly
`{"id","kind","session_id"}`, each an identity string as above.
`submission_id` is 1–64 ASCII letters, digits, `.`, `_` or `-`. `text` is not
blank, at most 32 KiB UTF-8, with no control characters except newline and tab.
`keys` uses `esc`, `enter`, `tab`, `up`, `down`, `left`, `right`, `backspace`,
`y`, `n` and `1`–`9`. A body with a repeated key at any depth is rejected,
because a Scheme hash would keep only the last value.

#### Errors

| Case | Response |
| --- | --- |
| Failed validation | `400 {"error":{"code":"invalid","message":…}}`; the message is fixed and never echoes input |
| Wrong media type or malformed JSON | `400 bad_json` (from `yinz-web-body-json`) |
| Native `invalid`, `not_found`, `target_changed` | `400`, `404`, `409` with the native message |
| Native `paused` or `unavailable` | `503` with `Retry-After: 5` |
| Native `destination_closed` (requested group had no open tab at reservation) or `launch_conflict` (ID reused with different choices) | `409` with the native message |
| Native `launch_rejected` (preparing the checkout failed, so no agent was started; drop the saved submission and retry with a new ID) | `409` with the native message |
| Native `launch_unknown` (uncertain launch; resend the same body) | `503` with the native message |
| Native `launch_failed` (including a reserved tab closing during preparation), `failed` or unknown codes | `502` |
| Focus with no attached terminal (native `unavailable`) | `409` with the native message |
| SDK agent-view timeout or cancellation (`unavailable`) | `503` with `Retry-After: 5`, for focus too, and a fixed message |
| Other SDK agent-view failures, such as a malformed reply (`failed`) | `502` with a fixed message |
| Other method on a known path | `405 method_not_allowed`, without `Allow` (the SDK header allowlist excludes it) |
| Unknown `/api` path | `404 not_found` |
| Any other failure, including a raising hook | sanitized `500 internal` |

HEAD on a GET route uses the GET handler.

#### Hooks

Hook results pass through `yinz-html`, so return safe HTML values: native
nodes, strings or lists. Wrap a default with `yinz-web-hook-wrap!`; the wrapper
receives `(next . args)`.

| Hook | Argument | Default |
| --- | --- | --- |
| `document` | `ctx`: `{title, page:"app"\|"login", config, styles:[href], scripts:[src]}` | `yinz-html-document` of the `head` hook and the `shell` or `login` hook |
| `head` | `ctx` | charset, viewport with `viewport-fit=cover`, theme-color, color-scheme, title, manifest, icon and a stylesheet link per `styles` entry |
| `shell` | `ctx` | `<div id="app">`, a `noscript` notice, the `yinz-config` JSON script and a module script per `scripts` entry |
| `login` | `ctx` | `<main class="login">` with `form#login-form` (`#password`, `#label`, `#remember`, `#login-submit`, `#login-status`), a `noscript` notice and the scripts |
| `agent-list` | list of rows | the rows unchanged; may filter, reorder or add `badges: [{text,tone}]` |
| `agent-row` | row | `div.agent-row` with glyph, title, status, provider/project/branch, badges and a nonblank reply preview (up to 160 Unicode characters plus a truncation ellipsis, displayed in at most three list lines). Every card has a state badge. The default row marks its redundant status text for hiding, and custom status text remains visible. The row keeps the native reply preview field. Open the timeline or message reader for the full reply. |
| `agent-header` | `{live, header}` | `header.agent-header` matching the command palette's agent details: the live identity line (glyph, provider, state, host, pane) or the header status, then a `dl` of Task, Project, Location, Started and Run or Session, with `—` for empty values. The app shows usage beside it. |
| `event-body` | event | sanitized Markdown (escaped `<pre>` above 1 MiB or when rendered HTML exceeds 4 MiB); escaped `pre.event-tool` for `tool_call`/`tool_result` kinds and ranged activity |
| `reader` | `{header, markdown, tool}` | `article.reader` with Markdown and the tool text in an escaped `<pre>` |
| `details` | `{details}` | `pre.details` |
| `screen` | `{text}` | `pre.screen` |

The frontend's `login.js` and `app.js` rely on the IDs above and on the
`yinz-config` script; a replacement `login` or `shell` hook must keep them.

List rows include `tab_group_session`, the session used for grouping and
display, and `tab_group`, a hash with a numeric `id` and display `name`, or
`json-null`. For a cached peer, `tab_group_session` is the scanned socket
name and `session` is the last published checkpoint name. These can differ
briefly after a rename. Preserve both grouping fields when rebuilding a row.
Native peer rows with current instance metadata carry an opaque `detail_id`
for live Detail links, History and Usage. Preserve it alongside `id` and the
complete `ref` when rebuilding a row. For those rows, `ref.id` equals
`detail_id` and remains stable across a rename. A peer missing its selector
can link to a recorded run as stored history.
Rows without a usable `tab_group_session` fall back to `session` for grouping.
Group IDs are local to a session and can be zero. The view groups the rows
returned by `agent-list` in order of first appearance and retains row order
within each group. Rows missing group metadata get a per-session fallback.
The attention count still describes the native snapshot before the hook runs.

The Screen tab's **Wrap** and text-size controls style `pre.screen` elements
in the hook's output. A replacement `screen` hook should keep a `pre.screen`
element around the terminal text to inherit them.

#### Customizing with a wrapper plugin

User plugins cannot import the builtin source, so a custom app calls
`yinz-web-agent-app` and wraps hooks:

```scheme
;; /home/me/.config/yinz/plugins/my-web.scm
(define (load configuration)
  (yinz-then (yinz-wait-for-permissions '("RunCommands")) (lambda (_)
    (yinz-web-agent-app configuration)
    (yinz-web-hook-wrap! "agent-list" (lambda (next rows)
      (next (filter (lambda (row) (equal? (hash-ref row "project") "yinz")) rows))))
    (yinz-web-hook-wrap! "agent-row" (lambda (next row)
      (yinz-h "div" (hash "class" "my-row") (next row)))))))
```

```kdl
plugins {
    my-web location="file:/home/me/.config/yinz/plugins/my-web.scm" {
        shared true
        title "Agents"
    }
}
web {
    enabled true
    plugin "my-web"
}
```

The alias carries `shared true`, so the handler outlives terminal detach, and
the configuration passed to `load`. A bare `plugin "file:…"` also works but
has neither. A custom plugin must request `RunCommands` and is approved in the
host permission modal; until then `/` shows the starting page. Builtins
already hold `RunCommands`. Only the configured web plugin and builtins may
send `HttpAssets`, `HttpPublish` and `AgentView`.

Each define or wrap republishes both pages. Wrappers apply to later requests;
wrapping `agent-list` or `agent-row` changes `/api/agents` replies, not cached
data in open browsers. Additional files need their own prefix through
`yinz-web-assets`. `/static/` belongs to the app, but a nested prefix under
`/static/plugins/<name>/` is yours: the longest matching prefix wins, so the
app's files stay served. Add stylesheets by wrapping
`document` and appending to `ctx`'s `styles`. The native CSP still applies:
same-origin external scripts only, no inline scripts or styles, and
`form-action 'none'`, so forms submit through `fetch`.

#### Adding a section

A wrapper can add its own page to the app, with an entry in the app's
navigation and deep links of its own. Agents stays the default destination and
is listed first.

```scheme
(define (load configuration)
  (yinz-then (yinz-wait-for-permissions '("RunCommands")) (lambda (_)
    (yinz-web-agent-app configuration)
    (yinz-web-assets "/static/plugins/lab/" "static/lab")
    (yinz-web-agent-section "lab"
      (hash "label" "Lab" "module" "/static/plugins/lab/main.js")))))
;; Section data goes through authenticated routes, like every /api path.
(yinz-web-route "GET" "/api/lab/runs" (lambda (request) (yinz-web-json (hash "runs" '()))))
```

`(yinz-web-agent-section id options)` registers a section and republishes both
pages. Call it after `yinz-web-agent-app`; before installation it raises
`standard agent app is not installed`, and from a hook during publication it
raises `hook mutation during publication`. Its arguments must be:

- `id`: 1–32 characters matching `^[a-z][a-z0-9-]*$`. It names the section's
  links, `#/s/<id>` and `#/s/<id>/<path>`.
- `label`: the navigation text, 1–32 characters, not blank, with no control
  characters.
- `module`: a frozen same-origin path under `/static/plugins/`, such as
  `/static/plugins/lab/main.js`. Each segment uses `A-Z a-z 0-9 . _ ~ -`
  and cannot start with `.`, so `.` and `..` are rejected. The path ends in
  `.js` and is at most 256 bytes. Absolute URLs, `//`, queries, fragments and
  backslashes are rejected.

A plugin can register up to eight sections. Registering an existing id again
replaces it in place, keeping its position, so a retried `load` is
deterministic. Errors are fixed messages that never repeat the input. Only
each section's id, label and module enter the public page bootstrap (as
`sections`, present only when at least one section exists). No other
configuration is published, and the builtin `web` plugin registers none.

Publication sends one page at a time. If publishing fails, the call raises the
original error, keeps the previous section list and bootstrap, and republishes
the previous pages so that pages already sent are restored. If that restoring
publication fails too, it is logged and the pages converge at the next
successful publication, as with hook changes.

Assets count against the four-prefix budget of `yinz-web-assets`, and the
app's `/static/` is one of them. Prefixes under `/static/` also stay inside the
listener's public rate limit. Style a section by wrapping `document` and
appending a stylesheet to `styles`; the CSP allows no inline styles.

The app loads the module on demand with `import()`, which the unchanged CSP
(`script-src 'self'`) allows for same-origin files. The module exports
`mount`:

```js
// static/lab/main.js
export function mount(element, ctx) {
  const list = element.ownerDocument.createElement('ul');
  element.append(list);
  async function load() {
    const reply = await ctx.api.get('/api/lab/runs');
    if (!reply.ok || ctx.signal.aborted) return;
    list.replaceChildren(...reply.data.runs.map((run) => {
      const item = element.ownerDocument.createElement('li');
      item.textContent = run.name;
      return item;
    }));
  }
  load();
  return {
    update({ path }) { /* ctx.route.path is already path */ },
    unmount() { list.remove(); },
  };
}
```

`mount(element, ctx)` may return nothing, a cleanup function, or an object with
optional `unmount()` and `update({ path })`. When only the subpath changes, the
app calls `update`; without it, the app unmounts the module and mounts it
again. Leaving the section unmounts it. `ctx` is frozen and is the only
supported interface; importing the app's own modules is possible because they
are same-origin, but they are not a stable API.

| `ctx` member | Meaning |
|---|---|
| `api.get(path, options)`, `api.post(path, body, options)` | The signed-in app's requests: same token, authorization generation and 401 handling, so an expired sign-in returns to `/login` and back. `path` must start with `/api/`; `options` accepts only `signal` and `timeoutMs` (1–300 s); a module `signal` is combined with `ctx.signal` only while that request is in flight. Results are `{ ok, status, data, … }` as in the app. |
| `section` | `{ id, label }`. |
| `route.path` | The current subpath, exactly as stored in the URL (`''` at `#/s/<id>`). |
| `navigate(path, { replace })` | Push (or replace) `#/s/<id>/<path>`; `''` opens the section's root. Throws `TypeError` for a path outside the grammar below. |
| `openAgents()` | Open Agents. |
| `openTimeline({ id, run, bind })` | Open an agent's Timeline as the built-in cards do (`bind` defaults to `true`; `false` reads a stored run). The Timeline shows **Back to** the section at every width. |
| `config.title` | The app title. |
| `visibility` | `isHidden()` and `subscribe(listener)` for page visibility; subscriptions end at unmount. |
| `toast(text)` | Show the app's toast. |
| `signal` | An `AbortSignal` that aborts at unmount. It is passed to every `ctx.api` request. |

After unmount, `navigate`, `openAgents`, `openTimeline`, `toast` and new
`visibility` subscriptions do nothing, so a stale module cannot navigate.

Subpaths are `/`-separated segments of `A-Z a-z 0-9 - . _ ~ ! $ & ' ( ) * + ,
; = : @` and `%XX` escapes with two hex digits, at most 1024 characters, with no
empty segments. Browsers store these characters unchanged, so reload, browser
Back and Forward, and signing in again restore the exact path. Build segments
with `encodeURIComponent` and read them with `decodeURIComponent`.

Section links behave like the built-in views: they use the same history
entries, the same in-app Back and the same sign-out return. A link to an
unregistered id, or with a malformed path, opens Agents. If the module fails
to load, does not export `mount`, or throws from `mount`, `update` or cleanup,
the page shows an error with **Back to Agents** and **Reload** instead of a
blank app. The page names no cause; the app logs the original error to the
browser console as `yinz: section "<id>" failed: <message>`, followed by the error itself. Browsers cache a failed
module load for the page, so recovery is a reload.

Like the Agents list, each section history entry keeps its scroll offset.
Returning to the entry by browser Back or Forward, **Back to** the section on
a Timeline, or Back from a subpath restores it. The section's scroll container
is `#section-main` at 1100 CSS pixels and wider and the document below that.
Because the module mounts again and often renders after its own requests, the
app keeps trying while the module's content grows, until the offset is
reachable, the user scrolls, taps or types, or 10 seconds pass. A module needs
no code for this, but it should render its content into `element` so the app
sees it grow.

When the user enters a section, from the navigation or by Back or Forward,
the app focuses the section's main region (`#section-main`). Loads, reloads
and subpath changes leave focus alone, so a module that wants a different
starting point can focus it in `mount`.
