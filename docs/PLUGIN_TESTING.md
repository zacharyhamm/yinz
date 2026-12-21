# Plugin tests

See [manifest registration](PLUGIN_RUNNERS.md#runner-walkthrough) in
`yinz plugins docs runners` and the [Rust clock](PLUGINS.md#rust-clock)
in `yinz plugins docs guide`. For session-free tests use the [Rust SDK
Harness](PLUGIN_SDK.md#rust-sdk) in `yinz plugins docs sdk`. See [repository entrypoints](GIT_PLUGINS.md)
in `yinz plugins docs repositories`. For a local manifest jump to
[session tests](#testing-non-steel-plugins).

Run adjacent Scheme tests with the installed Yinz binary:

```sh
yinz plugins test example
yinz plugins test --file ./example.scm
yinz plugins test --file ./plugins --kind unit
yinz plugins test example --kind integration
yinz plugins test --file ./example.test.scm --filter "timer" --json
```

Bare production SDK tags always report no installed tests, including in the plugin API.
Configured aliases, managed namesakes and stale files from older installations cannot
override this selection. Use `--file ./TAG.scm` for a managed Scheme namesake.

An existing Scheme entry takes precedence over a same-named
manifest directory. A Scheme file selects its adjacent suites. A directory
discovers suites recursively and skips hidden entries. If unit discovery finds
no Steel suite for a managed name or directory, a local manifest can supply
runner-specific advice. For offline `yinz plugins check`, a managed manifest
takes precedence over implicit `.scm`. Use `example.scm` to check Scheme explicitly.

Use `example.test.scm` for unit tests and `example.integration.test.scm` for
integration tests. Tests can use relative `require` modules within the selected
root. Each case runs in a fresh worker process. Discovery also runs in a worker.

`(test-location)` returns the test file's canonical `file:` URL.
`(test-resolve "./example.scm")` returns a canonical URL for an existing Scheme
target relative to that file. Both work during discovery and in unit tests,
without starting a session. Resolution stays inside the selected source root
and rejects symlinks, special files, and unsupported extensions. Arguments use
URL syntax: encode literal `#`, `?`, and `%` characters in filenames.

## Installed builtin coverage

Run these commands from the repository root. The Rust tests in
`yinz-integration-tests/tests/unit/builtin_sessions/` install the shipped assets
and exercise SDK plugins through disposable servers. Stale cases reinstall over
invalid Scheme entrypoints and drivers. The inventory compares the executed cases
with the production registry. Agent-service runs through new-agent and context-menu.
See [the scenario map](#installed-sdk-scenario-map) for individual cases.

Run the native selection separately from external suites.

```sh
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_/) + test(/^builtin_inventory_/)' --no-tests fail
```

For individual plugins and additional setup coverage use the following commands.

```sh
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_compact_bar(_stale)?$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_tab_bar(_stale)?$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_status_bar(_stale)?$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_context_menu$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_link(_stale)?$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_multiple_select(_stale)?$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_file_finder(_stale)?$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_new_agent(_stale)?$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_project_store(_stale)?$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_agent_policy(_stale)?$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_agent_exit(_stale)?$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_quit_confirmation(_stale)?$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_session_palette(_stale)?$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_layout_palette(_stale)?$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_plugin_palette(_stale)?$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_configuration_palette(_stale)?$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_configuration(_stale)?$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_shared_test$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_strider(_stale)?$/)' --no-tests fail
cargo x integration-test -- --test configuration_wizard -j 16 --no-tests fail
```

Register each new Rust function in `builtin_cases!` in
`yinz-integration-tests/tests/plugin_testing.rs`. Keep external suites and
their relative dependencies under `yinz-steel/fixtures/`. The synthetic
SDK driver is available only with the test feature.

```sh
cargo x test -- -p yinz --features builtin-sdk-fixture --test portable_cli -E 'test(/^builtin_sdk_integration_driver$/) + test(/^shared_test_/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_external_agent_provider$/)' --no-tests fail
```

## Testing non-Steel plugins

On Linux and macOS, put a Scheme integration suite such as
`smoke.integration.test.scm` beside `plugin.kdl`. Build the plugin first.
For example, if the pane initially renders `size demo;` and pressing `x`
changes it to `size demo edited;`, use this suite.

```scheme
(test "keyboard" (lambda ()
  (test-session "start")
  (test-session "load" (hash "path" "./plugin.kdl"))
  (test-wait-for-text "size demo;")
  (test-session "key" "x")
  (test-wait-for-text "size demo edited;")))
```

With `user_plugin_dir` pointing to `./plugins`, these commands select the
visible `*.integration.test.scm` files immediately inside `demo`, whatever
their stem.

```sh
yinz plugins test demo
yinz plugins test --file ./plugins/demo/plugin.kdl --kind integration
```

Registered builtin names take precedence, followed by existing Scheme entries such as
`demo.scm`, then `demo/plugin.kdl`. Explicit Scheme filenames keep their usual
selection rules. For a manifest, `all` runs integration tests only. Unit tests
are Steel-only. Use your runner's native test tools for units. Rust plugins
can use `yinz_plugin_sdk::testing::Harness`. See [the SDK test setup](PLUGIN_SDK.md#test-without-a-session)
for the `test-support` dev-dependency. Yinz never invokes native tests.

A directory always selects recursively. For example, both commands below
include a nested `other.test.scm` even when `demo/plugin.kdl` exists.
Only the first also runs integration suites.

```sh
yinz plugins test --file ./plugins/demo
yinz plugins test --file ./plugins/demo --kind unit
```

Each integration suite can load its own sibling with `"./plugin.kdl"` or its
exact canonical local file URL. Loading is explicit. `test-resolve`, imports,
copies and unit mocks remain Scheme-only. Selecting a manifest reports a
malformed manifest or missing runner before starting a session. Selecting
a Scheme suite directly or through a directory lets Steel cases run and
reports the cause if a case tries to load that sibling.

The `exec` runner needs no registration. Register a custom runner under
`plugin_runners` in the invoking CLI configuration or the calling session.
Only its definition, including literal arguments and explicit environment
values, enters the disposable configuration. External runners are trusted
local programs with normal OS access. The manifest's declared permissions
are its exact Yinz grants, even when empty. Case grants and the Steel
permission cache cannot add to them.

The `TestPlugin` command uses the same name selection. For example, a Scheme
caller can use `(yinz-test-plugin "demo" (hash "kind" "integration"))`.
A nonbuiltin caller needs `AuthorPlugins`, `RunActionsAsUser` for integration
controls, and every permission in both the case and the manifest. The case
does not have to repeat the manifest's permissions. Excess grants fail the
request before the runner starts.

## Register cases and assertions

```scheme
(test "addition" (lambda ()
  (assert-equal (+ 2 3) 5)
  (assert (> 5 2) "five must exceed two")
  (assert-throws (lambda () (error "expected failure")) "expected failure")))
```

`test` takes a name, an optional options hash, and a procedure. Names must be
unique within a file. Register all cases during module initialization.

The options hash accepts `"grants"`, a list of permission names. These grants
apply to session controls and Steel plugins in the disposable integration session.

```scheme
(test "command fixture" (hash "grants" '("RunCommands")) (lambda ()
  ;; Create fixtures, start a session, then exercise the plugin.
  (void)))
```

`assert` requires a true value. `assert-equal` compares Scheme values, including
lists and hashes. `assert-throws` requires an error and can check a message
substring. `assert-rejects` accepts a procedure that throws or returns a rejected
deferred, with the same optional message substring. It returns a deferred that
resolves to the error text. Return it from the test or chain it with `yinz-then`:

```scheme
(test "deferred failure" (lambda ()
  (assert-rejects
    (lambda () (yinz-then json-null (lambda (_) (error "expected failure"))))
    "expected failure")))
```

## Unit tests

Load one plugin per case. Supply replies for host operations that it uses:

```scheme
(test "key changes the rendered value" (lambda ()
  (test-load-plugin "./example.scm"
    (hash "configuration" (hash "label" "Counter")
          "replies" (hash "GetPluginIds" (hash "plugin_id" 7))))
  (test-event (hash "Key" (hash "bare_key" (hash "Char" "a")
                               "key_modifiers" '())))
  (assert (string-contains? (test-render 24 80) "Counter: 1"))))
```

The loaded plugin uses the real Steel interpreter and SDK. Host commands use
mock replies. Commands must match the production command schema. An unstubbed
operation fails the case, except routine subscriptions, timers, selection,
cursor control, and `Pick`, which default to a null reply.

| Helper | Behavior |
|---|---|
| `(test-load-plugin path [options])` | Load a relative Scheme file with optional `"configuration"` and `"replies"` hashes |
| `(test-stub name reply-or-procedure)` | Set or replace an operation's reply and clear its previous injected failure |
| `(test-stub-error name message)` | Make the operation raise an error |
| `(test-commands)` | Return captured host commands in order |
| `(test-event event)` | Deliver an event and process deferred callbacks |
| `(test-pipe message)` | Deliver a typed pipe message |
| `(test-palette message client-id)` | Deliver a raw command-palette request for the specified client |
| `(test-step-wall-clock milliseconds)` | Change only the mock wall clock by a signed integer number of milliseconds, without delivering an event |
| `(test-advance milliseconds)` | Advance the mock monotonic and wall clocks, then deliver a timer event |
| `(test-render [rows columns])` | Render through the terminal grid and return visible text; defaults to 24 by 80 |
| `(render-text text [rows columns])` | Render supplied terminal text through the same grid |
| `(test-renders)` | Return captured visible renders |
| `(test-logs)` | Return captured plugin and test logs |
| `(test-pane-declared?)` | Whether the loaded plugin declares a pane for its test configuration |

Mock replies can also be procedures, either in the load options' `"replies"` hash
or in `test-stub`. A procedure receives the command's payload and returns its
reply. Commands without a payload supply `json-null`. The procedure can inspect
captured commands, update test state, or raise an error to simulate a host failure:

```scheme
(test-stub "GetPluginIds" (lambda (arguments)
  (assert-equal arguments json-null)
  (hash "plugin_id" 7)))
```

The test and mocked plugin share monotonic and wall clocks that start at zero.
`test-advance` takes nonnegative integer milliseconds and delivers one Timer, even
if no timeout is due. It does not wait for real time or schedule pending timeouts.
`test-step-wall-clock` takes signed integer milliseconds. It changes only wall
time and does not deliver an event. To resolve a permission request,
deliver `(hash "PermissionRequestResult" "Granted")` or `"Denied"` through
`test-event`. Requests retain their original client and execute in queue order.

Loading checks the [pane declaration](PLUGIN_SDK.md#pane-declaration) as the host
does. A declaration that is not a literal top-level form fails the load. A plugin
that declares no pane fails commands that need its own pane, such as `HideSelf`
and `SetSelectable`, with the production error.

Use the JSON wire shapes from the plugin SDK: string-keyed hashes for objects,
lists for arrays, and `json-null` for null. Unit replies can be partial fixtures,
but commands emitted by the plugin must remain valid.

## Integration tests

An integration case controls its own disposable Yinz session. It does not
attach to an existing session. It has its own home, data and configuration.
For a manifest suite, it can import the selected runner definition.

```scheme
(test "plugin appears in a real pane" (lambda ()
  (test-session "start" (hash "rows" 30 "columns" 100))
  (test-session "load" (hash "path" "./example.scm"))
  (test-wait-for-text "Counter: 0")
  (test-session "key" "a")
  (test-wait-for-text "Counter: 1")))
```

`"load"` launches the plugin like `LaunchPlugin`. It gets a pane only if it declares
one; otherwise it runs headless and its render text never appears. Wait for logs,
data, or pipe output instead.

Use `test-wait-for-text` for rendered content. Use `test-wait-for` for other
observable conditions. Both poll the session and default to a ten-second wait.
These waits use real deadlines and do not advance the test's mock clock:

```scheme
(test-wait-for "two terminal panes"
  (lambda ()
    (= 2 (length (filter (lambda (pane) (not (hash-ref pane "is_plugin")))
                        (test-session "panes")))))
```

An optional final argument overrides the wait timeout in milliseconds. Wait for
content or state instead of a render count. Scheduling can change render counts.
A predicate can return a value or a deferred. The wait checks the resolved value,
propagates rejection, and applies its deadline while the deferred is pending.

`test-session` takes an operation name and an optional argument:

| Operation | Argument and result |
|---|---|
| `"fixture"` | `{"files": {...}, "commands": {...}}`; create files and executable shell stubs before startup, return the fixture home path |
| `"start"` | Optional `"rows"`, `"columns"`, `"hooks"`, `"backgroundPlugins"`, `"autoGrantPermissions"`, and `"detachablePanes"` |
| `"load"` | `"path"`, optional string-valued `"configuration"`, `"headless"`, and `"autoGrantPermissions"`; `"headless" #t` starts the plugin in the background |
| `"reload"`, `"stop"`, `"status"` | Plugin `"path"` and optional `"configuration"`; return lifecycle results |
| `"key"` | A key string such as `"Enter"`, `"Esc"`, or `"Ctrl Alt p"` |
| `"text"` | Text to type |
| `"mouse"` | A serialized mouse event |
| `"resize"` | `"rows"` and `"columns"` |
| `"action"` | KDL action text |
| `"screen"` | Return the current visible terminal text |
| `"panes"` | Return the most recent pane list |
| `"events"` | Return captured session events |
| `"logs"` | Return bounded session logs |
| `"pipe"` | `"name"`, `"payload"`, and optional `"plugin"`; return pipe output |
| `"rpc"` | `"plugin"`, `"name"`, `"payload"`, and `"timeoutMs"`; return the correlated RPC result |
| `"catalog"` | Return the disposable session's data catalog |
| `"data"` | `"plugin"` and `"entity"`; read that plugin's private entity |
| `"agent"` | Serialized agent request; return a request ID |
| `"agent-poll"` | Request ID; return null while pending, then an `Ok` or `Err` result |
| `"report"` | `"pane"`, `"kind"`, and serialized agent `"hook"` |
| `"poll"` | Receive pending session messages |

`backgroundPlugins` accepts paths or hashes with `"path"` and
`"configuration"`. Hooks map hook names to plugin paths. Builtin URLs such as
`"yinz:tab-bar"` work in session operations. Local test targets must remain
inside the selected test root or the disposable home used for copied plugins.

`(test-copy-plugin "./example.scm" "example-copy")` copies the entrypoint and its
confined Scheme dependency graph into a fresh `example-copy` directory under
the disposable home. It returns an opaque entrypoint URL for `test-session`
operations or alias KDL. The URL uses a local repository descriptor to retain
the copied source root, including when `src/main.scm` imports `../shared.scm`.
No Git checkout is needed. Keep the URL intact when comparing plugin identities.
Original source text and relative import paths are retained; duplicate imports
are copied once. This integration-only helper rejects
overwrites, destination traversal, symlinks, and special files. The usual source
graph limits apply: 8 MiB per source, 64 MiB total, 1024 modules, and 64 import
levels. Runtime assets outside the Scheme graph require explicit fixtures.
Session operations accept local repository descriptors only for directories
strictly inside the disposable home, without a branch, tag, or commit selector.

The loaded plugin's `(yinz-plugin-location)` and `(yinz-plugin-resolve path)`
use its own source identity, including mocked plugins. They are available
before `load`; configurations cannot replace that identity.

Executable fixtures, agent requests, and agent reports require the declared
`RunCommands` grant. RPC requires `ReadCliPipes` and
`MessageAndLaunchOtherPlugins`. Fixture paths must stay inside the test home.
Executable names must be simple names, without path separators.

Fixture commands inherit `YINZ_SOCKET_DIR`, `YINZ_SESSION_NAME`, and the isolated
runtime directory for the disposable session. Invoke the same Yinz binary from
a fixture to connect to that session; no socket symlink or environment repair is
needed. The store coordinates concurrent initialization within one five-second
deadline. Wait for asynchronous data changes with `test-wait-for`; callers do
not need to retry database-open errors.

## Failures, limits, and cleanup

The default worker deadline is 30 seconds per discovery operation or case.
Set `--timeout-ms` to an integer from 1 through 3600000. A timeout or cancellation
terminates and reaps the worker. Integration cleanup also shuts down the owned
server. A server that does not exit is killed after 30 seconds, or five seconds
after a cancellation if that comes first. On success, assertion failure and cancellation the server's normal
supervisor retires the runner and its process group. Cleanup failures and
unexpected server exits fail the case and include bounded diagnostics with
the owned server PID. External termination of the server can prevent cleanup
of its runner groups.

The worker confines Steel plugin execution and denies direct filesystem, process,
and network authority. Integration effects use explicit session controls and
declared grants. When a plugin invokes the test API, the requested grants must
fit its existing permissions. Integration controls also require
`RunActionsAsUser` on that caller.

Discovery rejects symlinks and limits a selection to 1000 files and 1000 cases.
Command capture permits at most 10000 commands and 1 MiB. Fixture content is
limited to 1 MiB. Render dimensions range from 1 through 500 rows and 1 through
1000 columns.

A report contains each case's name, kind, status, duration, error, and output.
If validation fails before the disposable session starts, for example because
a custom runner is missing, `error` explains the cause and `output` may be empty.
Once the session starts, `output` for a failed integration case can include
recent screen content and session diagnostics.
Captured output is bounded to 32 KiB and survives worker timeouts. An empty
selection fails with `no matching tests`. The CLI exits unsuccessfully if any
case fails.

For repository development, run the builtin harness regression tests with:

```sh
cargo x test -p yinz-plugin-host -E 'test(scheme_web_agent_app_unit) | test(scheme_installed_)'
```

Timezone operations must be explicitly stubbed in installed Scheme mock suites:
`(test-stub "GetClientTimezone" "America/Chicago")` and
`(test-stub "GetLocalUtcOffset" -21600)`. Stub `GetPluginIds` with a `client_id`
when using `(yinz-client-utc-offset epoch-ms)` without an explicit client.
Use `json-null` stubs to exercise unavailable rules/offsets and send raw
`ClientTimezoneChanged` hashes with `client_id` and nullable `timezone` fields.
Unstubbed timezone queries fail like other host operations. Real session tests
should provide distinct client reports with an unrelated server zone and check
both winter and summer instants; avoid mutating process-global `TZ` during tests.

`test-web` delivers a request hash to a fixture's `yinz-web-dispatch` through
the same worker lifecycle as production. For example, `(test-web (hash "id" 17
"client" 1 "path" "/api/example"))`. Stub `HttpRespond` explicitly to inspect
captured commands. This harness does not establish native authorization or slot
ownership: host `web_transport_` tests exercise real command dispatch and teardown,
and the app `web_transport_` acceptance test uses a bearer-authenticated TCP
request, normal permission handling and native frozen page/asset responses.


## Web SDK coverage and fixtures

The public SDK is tested separately from the raw transport fixtures. Select
`html_tests`/`web_tests` in yinz-steel, `web_sdk_` in yinz-plugin-host, and
`web_sdk_authenticated_routes_pages_assets_and_failures` for the real listener.
Keep the existing raw transport/generation/native-AgentView tests selected too.

An installed test can use public helpers with explicit host stubs:

```scheme
(test "SDK route" (lambda ()
  (test-load-plugin "./plugin.scm" (hash "grants" '("RunCommands")))
  (test-stub "Subscribe" json-null)
  (test-stub "SetTimeout" json-null)
  (test-stub "HttpRespond" json-null)
  (test-web (hash "id" 17 "client" 1 "method" "HEAD"
    "path" "/api/hello" "segments" '("api" "hello")
    "deadline_ms" 9000000000000))
  (assert (hash-contains? (last (test-commands)) "HttpRespond"))))
```

Publication during load needs `HttpAssets`/`HttpPublish` replies in the load
options. Agent-view tests stub `AgentView`, read its correlation ID from the
recorded command and deliver CustomMessage `agent-view-response` with serialized
`{id,reply:{ok:false}}` (or error). Both false and null are successful values.
The installed SDK fixture exercises this path through the supervised worker.

Request-lifetime tests inject clocks, inspect operations, event handlers,
observer links, timers and correlations relative to their pre-request baselines,
and deliver late events/replies/progress. They cover owned chained event/plugin
RPC/agent-view sources, borrowed sources, nested continuations, concurrent actors,
queued notifications, cleanup failures, cancellation without acknowledgement,
unload, send failures and more than 4,096 cumulative deferred creations. The
one-response token is independent of the 1,024 recent-ID FIFO. Ordinary async,
panes, services, consumers, RPC, palette, trace and module callers remain selected.

Timer failure regressions assert both a single sanitized 500 and successful
Timer delivery through Runtime and the supervised worker. They cover chained and
fire-and-forget `yinz-after`/`yinz-every`, rejected callback results, registration
and cleanup failures, concurrent actors, late delivery and healthy follow-up
requests. A separate global timer failure must still escape; request cleanup
must never erase that failure. The real host fixture also holds a concurrent
reply slot and checks the same generation, availability and frozen page after
an isolated timer failure. Named virtual sources and confined imported helpers
assert the actual failing file and line in local logs, with no private messages
or paths in HTTP replies or rendered content. Diagnostic tests exercise UTF-8
clipping, the 64-record cap, the full log port fallback and an empty second drain.

Issue 81 implementation validation (Linux, 2026-11-10): 124 selected Steel tests,
4 final HTML budget tests, 30 Markdown crate tests (plus its doctest pass),
15 focused host/harness/transport tests, 5 native request/service tests, and the
three selected authenticated integration cases passed. The isolated startup
fixture, `cargo x format --check` and warning-denying Clippy for the five changed
crates and their test targets also passed. Full CI, unfiltered workspace tests,
rebase and merge are reserved for the controller.

### Builtin web app

The builtin `web` plugin is a Rust SDK plugin. Its tests in
`yinz-builtins/src/unit/web.rs` and `web_actions.rs` run it in the SDK harness,
which answers its host commands. They cover publication order and bytes, the
title fallback, load failures, each enriched route, refused and malformed
requests, replies under the original actor, expiry of all 64 request slots and
unload. The plugin-host tests check the production request decoder and compare
the builtin's requests and responses with the public Steel app's:

```sh
cargo x test -- -p yinz-builtins --features web-render --no-tests fail -E 'test(/web/)'
cargo x test -- -p yinz-plugin-host --no-tests fail -E 'test(/web_routes/)'
```

`web` has no installed driver. A driver runs in a disposable plugin-test session,
but the app does its work only in the session that serves `web { enabled true }`,
in answer to authenticated HTTP requests that a driver cannot send. So
`yinz plugins test web` reports that `yinz:web` has no installed tests and exits
with an error. The integration tests below drive the installed app through the
real listener instead.

Legacy Scheme wrappers use the public Steel app, `yinz-web-agent-app`. Its suite,
`web-app.test.scm`, loads `testing-fixtures/web-app.scm`, which only calls that
function, or the `testing-fixtures/web-custom.scm` wrapper fixture, with
`RunCommands` and explicit stubs for `HttpRespond`, `AgentView`, `HttpAssets` and
`HttpPublish`. It drives routes with `test-web` and answers agent views with
correlated `agent-view-response` messages, so no native agent code runs. It
covers installation, escaped pages and bootstrap, enrichment, strict query and
body validation, error mapping, `405` handling, wrappers and sanitized failures.
The `testing-fixtures/web-sections.scm` wrapper registers plugin sections; its
case answers the stubbed `RequestPluginPermissions` with a granted
`PermissionRequestResult` and checks nested assets, the published sections and
an authenticated section route:

```sh
cargo x test -- -p yinz-plugin-host --no-tests fail -E 'test(scheme_web_agent_app_unit)'
```

For `testing-fixtures/web-annotations.scm`, stub `RequestPluginPermissions`,
grant both `RunCommands` and `ReadApplicationState`, and deliver
`PermissionRequestResult` after load. Publication begins after that event.
Use the same HTTP stubs and correlated AgentView replies. The Scheme cases
inspect nested public row copies, Timeline destinations and the live header.
The HTTP case caches both grants for the file plugin, reports an agent in a
tagged pane and checks the rendered issue alongside the absence of private
markers on authenticated responses and both unauthenticated pages.

```sh
cargo x test -- -p yinz-plugin-host -E 'test(scheme_web_agent_app_unit)' --no-tests fail
cargo x integration-test -- -E 'test(web_agents_annotations_http)' -j 16 --no-tests fail
```

`migrated_builtins_load_through_the_real_host_dispatcher` loads the installed
builtin through the real host dispatcher and publishes its tree to a site handle.
`cargo x test -p yinz-steel -E 'test(/web/)'` covers the SDK side: definition-only
evaluation, once-per-runtime installation with retry after failure, section
registration and its rollback after a failed publication, and duplicate JSON
key detection. `cargo x test -p yinz --bin yinz -E 'test(/web_tests::/)'`
checks the shipped static tree: whole-tree installation, the served-file
allowlist and limits, page and manifest references, the import graph, vendor
provenance and digests, the single audited section `import()`, the single
server-HTML sink and CSP-safe templates.
`nested_static_assets_survive_exchange_without_unserved_records` in yinz-runtime
checks that nested `web/static` files are retained across installation exchange.

The frontend's DOM-free modules have Node tests with injected fetch, storage,
clocks and timers. They need no installed packages:

```sh
node --test yinz-builtins/src/unit/web/{api,section,timeline,submission,push}.test.mjs
```

To inspect reconstructed terminal cells and the next PTY update with the vendored xterm, run the Node-backed pane test:

```sh
cargo x test -p yinz-panes --run-ignored only -E 'test(replays_cells_and_cursor_in_xterm)'
```

`web_builtin_production_http` runs the real listener, password and bearer
authentication, plugin host, plugin process and default builtin installed from the
checkout, with a scripted shell in a real terminal. `web_builtin_browser_phone_flows`
drives headless Firefox through Playwright against the real frozen pages and
native login, intercepting the agent-data API with fixed fixtures. Playwright is
a pinned, test-only package under `yinz-builtins/src/unit/web/browser`;
its `node_modules/` is ignored, and neither it nor the browser is installed with
Yinz. The test is `#[ignore]`d, so the unfiltered integration suite and
`cargo x ci check` skip it; select it with `--run-ignored only`. Selected without
its tooling, it fails with the provisioning command instead of skipping.
`web_builtin_browser_phone_flows_plugin_sections` runs the same tooling with
`run.mjs --suite=sections` against the staged SDK sections peer, and the same
filter selects it. It always runs its whole short suite: the scenario
selection variables below apply only to the default suite. `web_sections_fixture_publishes_bootstrap_nested_assets_and_authenticated_routes`
checks that fixture over HTTP without a browser.

The browser fixture mirrors the default agent-row and agent-header structures
and is paired with the real Scheme route tests for preview boundaries, Unicode, escaping and raw
field preservation. The authenticated production HTTP test covers group
metadata from a live Screen and a group rename. Browser list checks cover
session-scoped group pages, picker ordering, missing metadata, wrapped labels,
page history, reload and sign-in return. They also cover per-card state,
global attention counts, focus through poll reordering, compact previews,
contrast, density and actions at 320px and 390px in both color schemes,
plus a desktop smoke and successful empty-list recovery. The `Tab Groups panel`
scenarios cover the desktop panel's labels, counts and waiting badges, one-click
navigation, its capped scrollport, pinning and the unpinned short-pane fallback
with enlarged text, the All | Waiting filter and its preview and attention
invariants, focus on panel links, filter buttons and cards across polls and tier
changes, and compact desktop cards with fine and coarse pointers. They also check
that phone and split widths keep the Switch group picker.
Focused peer cases cover checkpoint republication with the original legacy
identity reused by another peer, both Open affordances, quick keys, and a
same-target retry after reloading unavailable draft recovery. The waiting-agent
case repeats navigation with Tab and Enter across groups. Native checkpoint,
IPC, Screen and host tests cover peer identity publication, destination guards
and isolated List labels independently of the browser fixtures.
Detail checks use the same header object to generate short and long escaped
default markup, with additional
missing, wrapped and custom hook variants. At exact 320×640 and 390×844 CSS
viewports in both themes, the collapsed header (including tabs) must be ≤96px,
the idle empty-draft composer ≤64px, and the healthy timeline ≥450px/650px.
At 393×852, both the default and eight-key Term layouts fit in one row with
fully visible labels and 44px touch targets.
The `action toolbar` scenarios cover the detail toolbar at 720px and wider:
local, peer, gone and stored-run visibility, the 719px and 720px boundary with
focus and sheet hand-off across resizes (an open Keys tab and its sequence
move into the phone Send keys sheet), the inline two-step Interrupt
(Cancel, Escape, double-clicks, `target_changed` and identity changes), shared
Focus outcomes, Dupe and Fork submission persistence, saved-launch recovery and
launch ownership across resizes and retargets, fit and header clearance at
split and desktop widths (armed, Fork strip, banners, the inspector drawer and
enlarged text), contrast and roving keyboard focus. At 1024px the collapsed
header budget adds one toolbar row.
The 19 `launch rejection:` scenarios cover a launch that Yinz says started no
agent, at 320px and 1280px: Start corrected and retried with a new submission ID,
**Check launch** after a lost reply and a reload, uncertain failures and failed
storage removal that keep **Check launch**, saved Dupe, Fork and Start launches
rejected from another form, Start answered after leaving its form and reopened with
its choices and reason, a first phone
Dupe answered with `409` and `400`, toolbar launches, toolbar launches answered
after opening another agent, and a reply that arrives after crossing 1100px. Four
reopen a Start form or an agent page launch before a `409` or a `400` arrives and
expect the open form to show that rejection. Each counts the launch, Dupe and Fork
requests after the rejection and expects none until the next press.
The `right inspector` scenarios cover the Right Inspector at 720px and wider:
Info at 1280px and 1440px for previews and explicit routes (usage card with
stale and error states, default and custom headers, run details and lineage,
no ⓘ or Details tab, no usage card for stored runs), the band defaults and
resets with column geometry, closed boxes and clipping at 1100, 1279, 1280 and
1440px, its own scrollport, Timeline reading position and xterm fit across
collapse, expansion and band changes, and the closed track with no displayed
detail. They also cover Previous run, Original run and Latest from explicit
routes and previews (lineage state, stored banner, Back and Forward, toolbar
scope), `tab=details` bookmarks on desktop, split and phones without moving
focus, and the 720px and 1024px drawer: Escape, ✕ and outside clicks, closing
when focus leaves it with an obscured-focus hit test after each keyboard step,
file sheets opened from it, the non-closing column and focus across tier
changes.
The `inspector workbench` scenarios cover the Reader, Keys and Prompts tabs
that replace the reader, Send keys and Past prompts sheets at 720px and wider.
Their names keep `Reader` capitalized, so the lowercase `reader` filter still
selects only the phone reader scenarios. They check: event and tools readers in
the 1280px column beside the timeline (no sheet or backdrop, Reader tab focus,
the active item mark and dot, Load older records, Clear and its focus, a file
preview with the Reader's run, a failed first read retried by choosing the
item again, an aborted request and an ignored reply after switching items, and Back
into a `tab=details` entry showing Info); the 1024px drawer reopening with its
content and no new request; Keys from the toolbar and from Term's **All 19 keys →**
with all 19 keys, the Sequence cap, preview, Clear and exact payload, one request
per Instant press, a disabled, cleared pad when the agent goes away, and
keyboard Instant presses and Send keeping focus in the 1024px drawer;
`409` and `target_changed` in both modes for a live target (message, toast,
refresh) and a scoped peer (toast, rejection banner, disabled, cleared pad);
Prompts at 1280px and 1024px (filter focus, live filter, newline append and
composer focus, the column staying open, pointer and keyboard ☰ toggling, and
blocked prompting); agent switches clearing the Reader and sequence,
aborting in-flight Reader and prompts requests and ignoring their late replies; the 719px and 720px hand-off of a
sequence and loaded tools pages into phone sheets with focus returning to More
actions, phone sheets surviving widening without a duplicate tab, and a file
preview from the drawer Reader surviving narrowing; and the phone sheets'
ids, focus trap and Escape at 390px. `desktop split scrolling and live controls`
and the Keys scenario check that **All 19 keys →** sits in the Term status row
at 1100×480 with the column open and at 720px, leaving the quick keys on one row
and the status region unscrolled. The wide `compact detail`, `compact agent
list` and `Agents split launch wait` scenarios open readers and Send keys in the
inspector.
The five `desktop workbench:` scenarios (`YINZ_WEB_BROWSER_FILTER='desktop
workbench: '` with `YINZ_WEB_BROWSER_EXPECT=5`) cover Split and the closing
desktop checks at 1280×800 and 1440×900. They check that selecting Split hides
the inspector and keeps the Timeline node and the one TermPanel and socket; side
by side halves with independent scrolling, pinned and anchored Timeline items
and Term pinned and reading rows; that All keys, Send keys, a Reader item,
Prompts and the inspector icon show Term in Split's place and closing the
inspector restores Split, with the same terminal, its reading row and the
Timeline anchor; that Respond in terminal focuses the Split terminal; an idle
Move ended by Split and a busy one making Split aria-disabled with its reason;
the 1240, 1150, 1099, 719 and 390px fallbacks with `tab=split` kept in the URL,
a cold phone `tab=split` load and the 1440px return, which shows Term until the
inspector is hidden; stored (`bind=0`), gone, rejected-peer and pending
fallbacks from Term and Split with focus moving to the Timeline tab;
Ctrl+Enter and Cmd+Enter sending once each and not on repeat, IME, an in-flight
or uncertain send or a blocked composer, Enter and Shift+Enter unchanged, and
Ctrl+Enter in Term and Split Term reaching the pane; and zero clipped controls
across the top bar, Tab Groups panel, inline Interrupt, inspector tabs, Move task
and Split. An in-page recorder samples the workbench after every DOM mutation and
animation frame during inspector open and close transitions and fails if any
sample lays Split out beside the open inspector. It does not cover live window
resizes, whose room measurement arrives through a ResizeObserver; those steps
assert only the settled layout.
These budgets exclude actual safe-area insets and warning/submission panels.
The runner verifies media emulation again after native login/navigation.

Phone disclosure checks (below 720px) use click, Enter and Space, verify
labels/ARIA, collapsed tab order, scroll access, focus across confirmed polls
and open state across tabs, reload, retarget and fallback views. At 1024px the
`compact detail` scenarios check the inspector drawer's tab order, contents,
scrolling and Escape instead, and the wide `desktop split`, `preview follows run
changes` and `action toolbar` scenarios reach run details through the inspector. Timeline checks cover pinned and
scrolled reading positions across expansion, draft reflow and resizing; readers,
prepends and unchanged-poll scroll writes remain covered. Resolved/composited
text colors must reach 4.5:1 and focus outlines 3:1, including readers, sheets and
safety feedback. A 1024×768 detail smoke covers both themes and desktop widths.
Existing freshness, offline/retry, retarget, authentication, prompt persistence
and same-submission retry scenarios also run.

320×480 and 390×480 checks approximate reduced keyboard space: the timeline
retains positive height and composer controls and safety feedback remain
reachable in their scrolling regions. Term checks measure both edges of the
scaled grid and the final prompt row on attach, rotation and height changes.
They cover reading-position restoration, physical key identity across mode
changes, queue order for keyboard, paste and mouse reports, legacy links,
quick keys and peer target guards. Physical
touch, virtual-keyboard opening, Tailscale, iOS Safari and safe-area hardware
require separate checks. Masked detail screenshots and geometry comparisons are saved
under `target/web-browser-results/`. For pre-change characterization only, set
`YINZ_WEB_HEADER_BASELINE=1` on the same browser command; it records geometry for
the short/long fixtures without asserting the final budgets. Characterization
is not acceptance verification, and baseline JSON is optional context for final
logs, never a substitute for deterministic assertions. For a diagnostic subset,
`YINZ_WEB_BROWSER_FILTER` selects scenario names; leave it unset for acceptance.
A filter that matches no scenario fails. Set `YINZ_WEB_BROWSER_EXPECT=N` as well
to require exactly N matching scenarios. The unfiltered default suite takes about
12 minutes. Each result line shows its scenario's elapsed time, and the test
echoes the lines as they finish, so a timed-out run shows the scenario that was
still running. To split the long default suite into
shorter runs, `YINZ_WEB_BROWSER_SHARD=k/n` runs every n-th scenario starting at
the k-th, after any filter; running all n shards covers the suite. A shard that
selects no scenario also fails.

Provision both inside this worktree before running it:

```sh
npm ci --prefix yinz-builtins/src/unit/web/browser --ignore-scripts --no-audit --no-fund
env PLAYWRIGHT_BROWSERS_PATH="$PWD/target/web-browser" \
  node yinz-builtins/src/unit/web/browser/node_modules/playwright/cli.js install firefox
env PLAYWRIGHT_BROWSERS_PATH="$PWD/target/web-browser" \
  cargo x integration-test --run-ignored only -E 'test(web_builtin_browser_phone_flows)' -j 16
cargo x integration-test -E 'test(web_builtin_production_http)' -j 16
```

[WEB.md](WEB.md#testing-the-builtin-app) summarizes which parts each layer
mocks. Results are recorded in the implementation evidence. No layer uses a
phone, Tailscale Serve or a real agent.

### Browser interaction smoke

Firefox 159.0.1 ran headlessly with its built-in Marionette protocol and a
throwaway profile. The SDK integration fixture publishes a temporary `/login`
form and same-origin external script under the unchanged native CSP. It verified
escaped title/labels, `JSON.parse(textContent)` with closing-script text and both
Unicode separators, failed and successful JSON-fetch login against native
`/api/login`, accessible status feedback, and a broken-script submission blocked
by `form-action 'none'` without credential-bearing navigation. A visible and
noscript JavaScript-required explanation remains. The standard app is not shipped
by this fixture. No phone/Tailscale or general frontend validation is claimed.

The integration case optionally runs a supplied local Python browser driver via
`YINZ_WEB_BROWSER_SMOKE=/absolute/path/to/driver.py`; it receives the listener's
address as its only argument and must join/stop its browser before returning.
The implementation smoke used a temporary driver outside the repository; normal
automated tests do not require a browser installation. This is recorded browser
evidence, distinct from the TCP assertions.

### Host process checks

`cargo x test` builds and retains the independent protocol peer for
`yinz-plugin-host` selections. The host supplies its path in `YINZ_TEST_V1_RUNNER`.
The peer exercises a public command and opaque payload through the same
supervisor, host command dispatcher and delivery scopes as Steel.

```sh
cargo x test -p yinz-plugin-host -E 'test(=plugin_process::peer::ordinary_host_lifecycle)' --no-tests fail
cargo x test -p yinz-plugin-host -E 'test(=background_worker::tests::ordinary_named_worker_binding)' --no-tests fail
cargo x test -p yinz-plugin-host -E 'test(=plugin_process::peer::interrupt_during_host_reply)' --no-tests fail
```

### Startup measurements

Run `plugin_process::tests::web_sdk_startup_phase_timings` alone with
`cargo x test -p yinz-plugin-host -E 'test(web_sdk_startup_phase_timings)' --no-capture -j 1`.
Every batch loads/renders the identical minimal declared-pane plugin through
the Steel adapter with two warmups, then ten fresh worker processes. It asserts successful
render content and complete existing phase records; no wall-time threshold is an
automated assertion. All binaries/artifacts came from this worktree's real
`target/`, Cargo dev/test profiles (unoptimized, debuginfo), on Linux x86_64,
32 logical CPUs, AMD Ryzen AI MAX+ 395. No other Cargo run was observed when the
batches began, and this task ran them serially with no concurrent task-owned jobs.
The machine is shared: baseline numeric load was not captured, so host load is
not controlled and these timings must not be treated as a precise causal estimate.

Before: `d4661c01797a5becbd0c8c2de292a7d6053d2ed3` plus the measurement-only fixture,
prior to SDK evaluation changes. Final: the implementation source in the commit
containing this table (the lifecycle evidence supplies its full commit hash).
The source fingerprint below hashes sorted path, NUL, bytes, NUL for lib.rs,
html.rs, web.rs, async.scm, rpc.scm, agents.scm, web.scm and web_app.scm under
yinz-steel/src, yinz-tile-markdown/src/html.rs and the host timing fixture file.

Implementation fingerprint: `fcde9e33ae280410e1bf3bc3ae5ed6bb856ae5ce29ff698f3dd4f167bd21a420`.

Medians, milliseconds (phase durations are measured independently):

| Batch | Worker ready | Module eval | Load | First render | Total to first render |
| --- | ---: | ---: | ---: | ---: | ---: |
| before | 73.666325 | 0.297341 | 0.150504 | 0.099292 | 74.537642 |
| after | 86.911476 | 0.367783 | 0.206906 | 0.123198 | 87.973774 |
| after-repeat | 86.732793 | 0.314883 | 0.159565 | 0.103711 | 87.558405 |
| batched | 132.390421 | 0.405114 | 0.173473 | 0.082831 | 133.772677 |
| startup-final | 192.772046 | 0.672964 | 0.292086 | 0.169705 | 194.167063 |
| startup-repeat-final | 93.052412 | 0.380733 | 0.173507 | 0.094428 | 94.028238 |

The initial SDK batches exceeded both the 10% and 5 ms investigation threshold
(about 13 ms / 18% total growth); the repeat confirmed it. Combining all SDK
sources into one compilation pass worsened the median to about 134 ms and was
reverted. The final first batch varied substantially; its observed load averages
were 44.91 (one minute), versus 94.15 at the later repeat.
The unchanged final binary then returned to the lower timing range below.
The repeat invocation's process-tree CPU/wall accounting is recorded here:
`elapsed_s=1.758612 user_s=1.504956 system_s=0.259956`.
Residual SDK startup cost is material and is disclosed, not waived or hidden.

When these measurements were taken, the private standard-app source was
registered with `register_steel_module`, never evaluated for ordinary plugins,
and the callable API raised a not-installed diagnostic. This pinned Steel engine
permits `require` only at top level, so a callable could not lazily require it.
Issue 82 replaced that seam: every worker now evaluates `web_app.scm` as
definitions only, which sends no host commands, and `yinz-web-agent-app`
installs the app on an explicit call. The private module name and relative
imports of the source stay unresolvable for guests
(`web_sdk_private_app_source_does_not_expand_the_guest_import_boundary`). The
startup tables above predate this change and were not re-recorded here.

Raw before and final samples, all in milliseconds:

| Batch | Sample | Worker ready | Module eval | Load | First render | Total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| before | 0 | 76.059608 | 0.262054 | 0.130496 | 0.097504 | 76.739471 |
| before | 1 | 71.963482 | 0.275801 | 0.275560 | 0.128722 | 72.871846 |
| before | 2 | 77.853772 | 0.294525 | 0.140825 | 0.070783 | 78.585923 |
| before | 3 | 75.970410 | 0.339831 | 0.272374 | 0.173297 | 77.044767 |
| before | 4 | 72.573964 | 0.276551 | 0.133712 | 0.125447 | 73.321083 |
| before | 5 | 73.948968 | 0.416105 | 0.206780 | 0.086483 | 74.916201 |
| before | 6 | 76.750111 | 0.322057 | 0.168658 | 0.101080 | 77.621043 |
| before | 7 | 73.383681 | 0.302972 | 0.149432 | 0.093597 | 74.159083 |
| before | 8 | 71.574919 | 0.300156 | 0.151576 | 0.080111 | 72.365510 |
| before | 9 | 73.256752 | 0.273405 | 0.132971 | 0.125978 | 73.980637 |
| startup-final | 0 | 182.127306 | 1.199843 | 0.305707 | 0.183937 | 184.188072 |
| startup-final | 1 | 210.150137 | 0.644816 | 0.295808 | 0.156715 | 211.610611 |
| startup-final | 2 | 192.281386 | 0.687947 | 0.255993 | 0.142398 | 193.710912 |
| startup-final | 3 | 207.796539 | 0.567390 | 0.232598 | 0.128722 | 209.043962 |
| startup-final | 4 | 189.132217 | 0.743713 | 0.288364 | 0.247387 | 190.949204 |
| startup-final | 5 | 201.073609 | 0.704929 | 0.296479 | 0.178547 | 202.626508 |
| startup-final | 6 | 169.188924 | 0.617455 | 0.264078 | 0.155553 | 170.580508 |
| startup-final | 7 | 193.262707 | 0.569313 | 0.314644 | 0.177986 | 194.623214 |
| startup-final | 8 | 180.522559 | 0.761626 | 0.287362 | 0.163649 | 182.092390 |
| startup-final | 9 | 198.436956 | 0.657981 | 0.299886 | 0.175761 | 199.927757 |
| startup-repeat-final | 0 | 91.062329 | 0.428999 | 0.189277 | 0.082806 | 92.045754 |
| startup-repeat-final | 1 | 89.804325 | 0.382170 | 0.151767 | 0.073218 | 90.699514 |
| startup-repeat-final | 2 | 97.545706 | 0.382602 | 0.201921 | 0.110278 | 98.514884 |
| startup-repeat-final | 3 | 92.220342 | 0.379296 | 0.170792 | 0.085271 | 93.125911 |
| startup-repeat-final | 4 | 95.058375 | 0.353787 | 0.159871 | 0.074030 | 95.892809 |
| startup-repeat-final | 5 | 88.288748 | 0.390897 | 0.161715 | 0.135064 | 90.016145 |
| startup-repeat-final | 6 | 93.927692 | 0.358486 | 0.291770 | 0.135636 | 94.965881 |
| startup-repeat-final | 7 | 96.866876 | 0.361612 | 0.153710 | 0.073499 | 97.703424 |
| startup-repeat-final | 8 | 93.884481 | 0.439679 | 0.207101 | 0.115889 | 94.930564 |
| startup-repeat-final | 9 | 91.753833 | 0.379145 | 0.176222 | 0.103585 | 92.670751 |

### Compact bar tooltip contract

The bundled compact bar installs its transient key for each attachment.
A configured key sends a directed `toggle_tooltip` to the parent on the
active tab. Without a matching active bar, the key can only dismiss existing
help for that attachment and key. Shared parents use the callback client from `GetPluginIds` and
handle the internal `compact_attach` and `compact_detach` pipes. Keep mode,
keys, active tab and display rows per callback client.

The bundled SDK plugin uses `MessageToPlugin` with the original
`yinz:OWN_URL`, no destination ID, the copied configuration with
`is_tooltip=true`, and either `launch_tooltip_if_not_launched` or
`toggle_persisted_tooltip`. The host binds the child to the live attachment.
Consume the opening persisted pipe's `compact_open` argument immediately
and close on `compact_dismiss` even if automatic help has received no
updates yet. Neither argument grants routing authority. Keep the pinned frame, mode title, and indexed
tab move without focus. Pane reports and explicit pane operations remain
shared. Private tooltips disappear on detach or migration preparation and
occupy no saved layout or transferred tab slot.

## Installed SDK scenario map

Run a tag with `cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_agent_exit/)' --no-tests fail`, substituting its Rust function below. Each numbered row runs with a new server. R means RunCommands, F adds ReadFiles, L adds OpenFiles and OpenTerminalsOrPlugins, H adds ReadApplicationState and ReadCliPipes. A dash means no case grants.

| Rust function and row | Original scenario | Grants | Fixture, action and expected result |
|---|---|---|---|
| `agent_exit` 1 | agent-exit visible fallback handles keys, resize and reload | - | Resize and reload fallback, Esc removes view |
| `agent_exit` 2 | agent-exit does not offer deletion for a primary checkout | F | Git primary hides Delete |
| `agent_exit` 3 | agent-exit does not offer deletion outside a Git checkout | F | Failing git hides Delete |
| `agent_exit` 4 | agent-exit shows malformed project configuration while inspecting the checkout | F | Malformed KDL warns but offers Delete |
| `agent_exit` 5 | agent-exit removes a clean secondary worktree merged into its base | F | Merged topic needs confirmation, narrow view blocks deletion, wide removes both |
| `agent_exit` 6 | agent-exit fetch cleanup: remote ahead of local | F | Local origin, confirm twice, remove topic and branch |
| `agent_exit` 7 | agent-exit fetch cleanup: local ahead of remote | F | Local origin, confirm twice, remove topic and branch |
| `agent_exit` 8 | agent-exit fetch cleanup: neither merged | F | Local origin, confirm twice, show failure and retain both |
| `agent_exit` 9 | agent-exit fetch cleanup: failed fetch with local proof | F | Local origin, confirm twice, remove topic and branch |
| `agent_exit` 10 | agent-exit fetch cleanup: failed fetch with stale remote proof | F | Local origin, confirm twice, show failure and retain both |
| `agent_exit` 11 | agent-exit fetch cleanup: missing local branch | F | Local origin, confirm twice, remove topic and branch |
| `agent_exit` 12 | agent-exit fetch cleanup: configured trunk | F | Local origin, confirm twice, remove topic and branch |
| `agent_exit` 13 | agent-exit fetch cleanup: changes during fetch | F | Local origin, confirm twice, show failure and retain both |
| `agent_exit` 14 | agent-exit preserves worktree and branch with unmerged | F | Git topic, confirm twice, show reason and preserve both |
| `agent_exit` 15 | agent-exit preserves worktree and branch with dirty-tracked | F | Git topic, confirm twice, show reason and preserve both |
| `agent_exit` 16 | agent-exit preserves worktree and branch with dirty-untracked | F | Git topic, confirm twice, show reason and preserve both |
| `agent_exit` 17 | agent-exit preserves worktree and branch with dirty-staged | F | Git topic, confirm twice, show reason and preserve both |
| `agent_policy` 1 | agent-policy receives the real session-start hook headlessly | - | Headless hook logs startup |
| `agent_policy` 2 | agent-policy notifies once for a waiting agent and activation focuses its pane | H | History peer, ordered hooks yield one unsuppressed alert, activation restores focus |
| `compact_bar` 1 | SDK compact bar follows the active tab and closes private help | - | Rename, transient and pinned help follows mode and tab by ID, no selectable bars |
| `configuration_palette` 1 | configuration palette submits a scalar value and destination together | - | Change pane frames for session |
| `configuration_palette` 2 | configuration palette drops a cancelled nested edit and applies the next one | - | Cancel cwd draft, previous text absent on re-edit, apply |
| `configuration` 1 | first-run default preset browses relative folders and opens the selected project | R | Marker project, cancel then reopen relative picker, focus new shell |
| `configuration` 2 | first-run unlock-first preset browses relative folders and opens the selected project | R | Marker project, cancel then reopen relative picker, focus new shell |
| `configuration` 3 | first-run creates a Git project and launches an agent in its main checkout | R | Codex stub receives input on unborn main in Unicode path |
| `configuration` 4 | first-run creates nothing in a parent folder that was replaced after its check | R | stat swaps parent, reject then retry without residue |
| `context_menu` 1 | context-menu Duplicate launches from a hook-reported agent in a detachable pane | R | Report Claude to agent-service, mouse menu launches correct stub and retains source |
| `context_menu` 2 | context-menu Duplicate launches from a hook-reported agent in a in-process pane | R | Report Claude to agent-service, mouse menu launches correct stub and retains source |
| `context_menu` 3 | context-menu Fork launches from a hook-reported agent in a detachable pane | R | Report Claude to agent-service, mouse menu launches correct stub and retains source |
| `context_menu` 4 | context-menu Fork launches from a hook-reported agent in a in-process pane | R | Report Claude to agent-service, mouse menu launches correct stub and retains source |
| `context_menu` 5 | context-menu opens through real mouse routing | - | Mouse menu splits then dismisses |
| `file_finder` 1 | file-finder cancels, keeps one finder, opens a viewer in its place and reopens | R | fzf and vi, cancel and reopen, no duplicate floating finder or viewer, resume shell |
| `file_finder` 2 | file-finder lists structured roots and passes the literal path to an argv opener | R | fzf and argv viewer, subfolder markdown path with spaces |
| `layout_palette` 1 | layout palette saves edits applies and deletes a layout in a real session | L | vi stub receives input, apply restores one terminal, delete saved layout |
| `layout_palette` 2 | layout palette imports valid layouts once and keeps a layout whose deletion is cancelled | R | Reject malformed and duplicate KDL, cancelled deletion retains layout |
| `link` 1 | link opens clicked files and folders through real mouse routing | R | Hover then Alt click, vi gets resolved paths, missing file ignored, folder opens picker |
| `multiple_select` 1 | multiple-select groups, moves, follows the mode, fits a narrow session and closes | - | Move twice, lock and clip controls, Esc clears selection, resume shell |
| `new_agent` 1 | new-agent moves focus, chooses from a list and cancels | R | Provider list excludes Codex after selection, cancel resumes shell |
| `new_agent` 2 | new-agent launches an agent on a new branch in its own worktree | R | Git and agent-service, topic Codex receives input |
| `new_agent` 3 | new-agent duplicates the focused agent without a pane of its own | R | Reported Claude, service duplicate receives input without launcher pane |
| `plugin_palette` 1 | plugin palette resolves relative files and plugin cwd after the shell changes directory | - | Decoy and current peer, relative load uses changed cwd |
| `plugin_palette` 2 | plugin palette loads, inspects, reloads and closes a plugin in a real session | - | Inspect empty config, key changes frame, reload resets, close removes ID |
| `plugin_palette` 3 | plugin palette closes only the chosen instance of one location | - | Two configured peers, inspect second only and close by ID, first remains |
| `project_store` 1 | project-store edits the shared registry and searches the archive for the CLI | - | CLI pipes remember rename forget, reject unknown project/run/op, empty scoped archive |
| `quit_confirmation` 1 | Enter cancels the shared last-pane confirmation and returns to the shell | - | Last pane notice and both buttons, Enter cancels and shell resumes |
| `session_palette` 1 | session palette forms and acknowledged saving work in a real session | - | Esc preserves form name, save acknowledged |
| `session_palette` 2 | session palette finds a pane of its own session and reports the current session | - | Find terminal 0 from 1, details show one client |
| `shared_test` 1 | shared-test counts keys in the installed SDK pane | - | Key changes personal and total count from zero to one |
| `status_bar` 1 | embedded status bar receives real mode updates and remains unselectable | - | Pane then normal removes Fullscreen, one terminal, bar unselectable |
| `strider` 1 | strider browses, searches, follows the pointer and opens a terminal | R | Unicode tree, search clear, double click after resize, open terminal in empty folder |
| `tab_bar` 1 | tab bar follows renames, tab switches and groups and remains unselectable | - | Rename and switch groups, hide other group tabs, bars unselectable |

The 17 `_stale` selectors repeat every row except context_menu and shared_test after reinstall. The ten former host wrappers repeated agent-policy, context-menu, all three bars, session/layout/plugin/configuration palettes and agent-exit. The portable CLI covers shared clients and departures. The legacy external provider and 24 Scheme web cases retain their source fixtures. The Rust session and HTTP tests below stage SDK peers for provider events and custom web routes. Add new SDK cases to the registration and this map together.

## External plugin coverage

Follow [the build and staging steps](PLUGINS.md#rust-manifest-examples).
A third-party project needs the SDK, its own executable and plugin.kdl.
Enable test-support as a dev dependency for Harness. Drive load, events and
render in Rust, script host responses and check the commands. For interactions
between processes, launch an isolated session and drive its CLI. Scheme suite
discovery, implicit rpc.scm, dynamic permission prompts and evaluator helpers
are specific to the old driver. There is no automatic Rust equivalent. Use
explicit subscriptions, match pipe sources and correlation IDs, and handle
refused host calls. The marker provider shows how to reply to a plugin caller.

Repository tests retain fresh executable copies for each run. Use cargo x
so the host tests receive YINZ_TEST_SDK_RUNNER and integration tests also
receive YINZ_TEST_EXAMPLES. Neither variable is required by installed plugins.

| Previous input | Replacement and assertion layer |
| --- | --- |
| fixture-plugin-for-tests and shared command scripts | Host plugin_tests stage the SDK commands peer. The layout-writer peer checks refusal of ungranted saves and renames. The probe replaces fixture.scm, fixture_spawn_agent and fixture_with_permissions for configuration, load and PTY dispatch. commands.json maps keys to v1 commands. Render, events, layout, watch, worker, pipe and grant assertions run across process boundaries. Protocol faults stay in v1_runner. |
| Batch logger and agent exit reentry | SDK batch and reentry peers check actor identity, render counts, pipe ordering across failure and payload delivery during load and disconnect. The asynchronous render promise remains a Steel evaluator control. |
| Claude permission observer | The SDK permission-observer uses a fixed ReadApplicationState grant to count PaneUpdate and AgentEvent transitions independently. |
| Scheme RPC service and implicit caller | external_fixture_real_session_rpc starts a disposable binary with two manifest peers, checks CLI blocking, source ID, stored rows, errors and reply size. Reload checks persisted rows. Root projects tests send unauthorized writes from the caller. |
| CLI recipient, watcher and last-pane guard | cli, headless_plugins and last_pane exercise EOF, foreground focus, shared repaint after detach, reload, multipane child loss and guarded shell replacement. |
| a_scheme_harness_spawns_an_agent_waits_on_it_prompts_it_and_sees_it_exit | external_fixture_agent_harness checks the reported terminal, exact paste, exit and reload. Its denied case omits RunCommands. The original covers Scheme helpers and interactive grants. |
| `agent-provider.scm` and `secondary-agent.scm` | `external_fixture_real_session_provider_events` stages two shared SDK plugins and checks both `AgentProvidersChanged` snapshots and the final `GetAgentProviders` reply. `installed_external_agent_provider` separately exercises the Scheme helpers and terminal control. |
| observe.scm, timezone pane/provider, image and one-shot panes | agent_service tests same-host and other-host replacement. client_timezone checks attached and disconnected clients and palette execution. kitty_graphics checks terminal bytes. |
| clock, capabilities, forms, notification-policy, marker-project, palette-table and agent-waiting | rust-clock and rust-plugin-examples use Harness. Whole-app tests stage the programs for keyboard, hook, policy and provider behavior. The old forms input stays in yinz-steel/fixtures for evaluator parity. |
| Transport, web-app, web-custom, web-sections, web-annotations | Host transport and restored publication tests stage manifest peers. HTTP tests use custom-web, native AgentView replies, remote duplication, authenticated sections and annotation redaction. SDK site tests cover filtering, order, escaping and duplicate replies. Browser sections use the same staged frontend. |

Keep Scheme inputs used for compiler and static declaration checks, modal
grants and cache behavior, interpreter hooks, test-session adapters and web
wrapper parity. Shared web assets still serve the builtin scenarios.

### Configured web recovery

The host tests activate a manifest through the configured listener and check
that a pinned alias keeps independent ownership. The startup tests change
the staged manifest command to reject publication on a reserved route or
leave the site unpublished. They restore the file at the same URL and check
public recovery, pages and static assets. The reload case checks the original
bearer and push subscription after recovery.

### Client and session coverage

The file finder now uses Rust peers for consecutive picks, cancellation,
background handoff, reader selection and URL queries. Shared palette and
redraw cases check actor isolation. Network discovery cancels obsolete
requests and checks nested forms and completion after close. The held-pane and invalid-directory cases use SDK callbacks and real PTYs.
The Steel palette helpers keep their own registration tests.
The disposable session also exercises named worker retirement across reload,
a crashing initializer, grant denial and an unresponsive unload. The keyboard test waits for
the shell and manifest pane to render, sends a key and checks server and
runner retirement after a controlled failure. A separate client attaches to a
disposable server, filters the palette for the Rust table example and opens
the first record. It checks the rendered result after each selection. The
whole-app harness covers bracketed paste and table layout. The installed test-session
adapter separately checks literal dollar signs and assertion cleanup.

### Focused migration checks

During the Linux migration the SDK, protocol, clock and example selection
passed 417 tests and seven doctests. The selected host, CLI, client, HTTP,
real-session and xtask checks passed, as did the configuration inventory,
Steel fixture controls and formatting check. Run individual cases with

    cargo x test -p rust-plugin-examples
    cargo x test -p yinz-plugin-host -E 'test(plugin_fixtures_and_examples)' --no-tests fail
    cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/external_fixture_|installed_external_agent_provider|builtin_inventory/)' --no-tests fail
    cargo x test -p yinz-plugin-host -E 'test(/manifest_runner::|plugin_tests::|web_transport_|web_startup_|external_fixture_/)'
    cargo x integration-test -j 16 -E 'test(/external_fixture_|web_sections_|web_agents_|web_sdk_|web_custom_|web_startup_/)'

The ignored browser and remote SSH suites are separate.

### Host fixture inventory

The table covers the bridge, loader and manifest runner under
`yinz-plugin-host/src/unit/`. Each test name is also a nextest selector.
For example, run
`cargo x test -p yinz-plugin-host -E 'test(/manifest_bridge_|detached_cached_cli_pipe/)' --no-tests fail`.
Use the same selector form for the other rows. The test names describe the
behavior to preserve. For helper rows, run the named callers below.

`TestBridge::peer_context` forwards to `attachment_peer`, preserving the full
attachment identity. It stages one executable per identity, selects the
directory and passes the resulting config to `selected_context` before
constructing the loading context. `load` submits it to the pinned executor.
`HeldLoad` gates registration or the connected-client snapshot. The old
`context` and `attachment_context` still write script source for engine,
permission and source-selection tests. A strict protocol override can use
a file as a lookup key without evaluating it.

| File | Fixture or helper | Test selectors |
|---|---|---|
| plugin_bridge_tests.rs | ready | `a_client_attaching_before_the_declaration_is_read_gets_the_declared_surface`, `first_load_whose_data_cannot_be_prepared_is_not_left_loading` |
| plugin_bridge_tests.rs | SDK ready | `a_client_attaching_during_a_reload_leaves_the_reloads_failure_current` |
| plugin_bridge_tests.rs | a_shared_plugin_that_draws_its_size with SDK size | `a_coalesced_resize_draws_for_the_clients_connected_when_it_draws`, `a_rekeyed_shared_plugin_still_draws_a_drag_that_ends_where_it_began` |
| plugin_bridge_tests.rs | SDK idle | `a_headless_cli_load_survives_the_cli_disconnecting`, `a_late_load_for_a_departed_client_registers_no_token`, `a_reconfigure_without_a_client_moves_the_session_wide_keybinds` |
| plugin_bridge_tests.rs | SDK idle | `attach_rejected_by_the_executor_fails_only_the_new_clients_load`, `attach_whose_plugin_data_cannot_be_prepared_still_attaches`, `deferred_reload_whose_data_cannot_be_prepared_does_not_fail_the_replay` |
| plugin_bridge_tests.rs | SDK idle | `departing_client_releases_its_data_while_another_client_stays`, `manifest_bridge_disconnected_failure_does_not_paint_an_error`, `outstanding_work_keeps_data_alive_after_host_drop` |
| plugin_bridge_tests.rs | SDK idle | `plugin_url_query_uses_metadata_while_guest_is_locked`, `reload_whose_data_cannot_be_prepared_fails_the_load_and_can_be_retried`, `removing_an_instance_retains_latest_values_and_url_lookup_deduplicates_ids` |
| plugin_bridge_tests.rs | SDK idle | `the_first_client_keeps_its_keybinds_when_another_reconfigures` |
| plugin_bridge_tests.rs | Preparation or source lookup only | `a_load_that_cannot_be_prepared_still_uses_up_its_plugin_id`, `background_identity_does_not_read_source_pipes`, `background_identity_resolves_script_paths_without_validating_source` |
| plugin_bridge_tests.rs | a_plugin_that_draws_its_size with SDK size | `a_refused_resize_job_does_not_block_later_resizes`, `a_render_between_queued_resizes_draws_at_the_newest_size`, `a_resize_after_unload_leaves_no_resize_slot_behind` |
| plugin_bridge_tests.rs | a_plugin_that_draws_its_size with SDK size | `a_resize_skips_an_instance_whose_lock_is_poisoned`, `a_resize_that_queues_nothing_does_not_cancel_a_queued_one`, `resizes_queued_behind_a_busy_plugin_draw_only_the_newest_size` |
| plugin_bridge_tests.rs | SDK keys | `a_rekeyed_shared_plugin_takes_its_new_owners_keybinds`, `orphaned_instances_follow_reconfigures_under_their_owner_id` |
| plugin_bridge_tests.rs | Host state only | `a_resize_slot_owes_a_frame_for_each_change_of_size`, `a_resize_slot_queues_again_after_a_refused_job`, `headless_instance_can_hold_its_pipe_until_async_output_finishes` |
| plugin_bridge_tests.rs | SDK pane-events | `a_retired_instances_late_background_subscription_is_not_forwarded` |
| plugin_bridge_tests.rs | idle | `attaching_during_startup_keeps_the_queued_plugin_instance`, `background_configuration_removal_respects_explicit_launches_and_stops`, `background_lifecycle_deduplicates_pending_and_selects_configuration_exactly` |
| plugin_bridge_tests.rs | idle | `background_reconciliation_isolates_rejections_and_retries_corrected_alias`, `deferred_lifecycle_reload_keeps_empty_configuration_exact`, `manifest_bridge_pane_events_reach_cli_subscribers_once_even_after_reload` |
| plugin_bridge_tests.rs | SDK declared | `attachment_generation_delayed_registration_and_cleanup_preserve_live_plugin`, `cached_cli_pipe_registration_preserves_client_targets`, `detaching_the_last_shared_client_keeps_processing_and_explicit_pipe_holds` |
| plugin_bridge_tests.rs | SDK declared | `executor_rejection_fails_delivery_and_retirement_once`, `pane_hook_lookup_tracks_loading_live_and_retiring_instances`, `reconnecting_before_client_cleanup_replaces_only_the_cancelled_instance` |
| plugin_bridge_tests.rs | SDK declared | `resizing_after_the_screen_exits_keeps_the_executor_and_plugin_usable`, `stale_loader_results_cannot_drop_or_replay_a_replacements_cached_pipe`, `stopping_a_plugin_leaves_pane_cleanup_to_the_unload_notification` |
| plugin_bridge_tests.rs | SDK declared | `unload_watchdog_does_not_keep_disposed_instances_alive` |
| plugin_bridge_tests.rs | Steel deferred display and cursor continuations | `attachment_generation_shared_render_starts_empty_and_keeps_deferred_prints_and_cursor` |
| plugin_bridge_tests.rs | SDK crash | `attachment_reports_headless_recovery_only_with_an_available_instance` |
| plugin_bridge_tests.rs | background_peer with fixed manifest grants | `background_identity_mapping_survives_other_retained_identities`, `background_identity_refreshes_retargeted_symlink_after_successful_reload`, `background_identity_resolves_repointed_symlink_after_last_stop` |
| plugin_bridge_tests.rs | background_peer with fixed manifest grants | `background_identity_survives_url_spelling_and_deleted_symlinks`, `background_reload_tracks_repointed_source_per_plugin` |
| plugin_bridge_tests.rs | SDK storage with implicit owner | `background_storage_preserves_initial_owner_on_reload` |
| plugin_bridge_tests.rs | SDK subscriptions | `background_subscription_updates_preserve_other_events_and_remove_unsubscribed_events` |
| plugin_bridge_tests.rs | recipient | `cached_cli_pipe_after_instance_removal_completes_without_unloading`, `cached_shared_cli_pipe_after_rekey_uses_only_the_current_owner` |
| plugin_bridge_tests.rs | SDK ordered | `callback_and_render_output_precede_success_without_processing_screen_messages` |
| plugin_bridge_tests.rs | SDK events | `client_timezone_broadcast_and_subscription_replay_preserve_recipient_context`, `shared_cell_pixel_size_events_keep_the_reporting_client_and_need_no_permission` |
| plugin_bridge_tests.rs | SDK declared and recipient | `deferred_url_reload_recovers_after_load_failure`, `old_cleanup_and_render_acknowledgements_cannot_release_a_reconnected_instance` |
| plugin_bridge_tests.rs | detached_cached_cli_pipe with SDK recipient | `detached_cached_cli_pipe_during_loading_is_acknowledged_once`, `detached_cached_cli_pipe_during_permission_caching_is_acknowledged_once`, `detached_cached_cli_pipe_unloaded_during_loading_fails_once` |
| plugin_bridge_tests.rs | detached_cached_cli_pipe with SDK recipient | `detached_cached_cli_pipe_unloaded_during_permission_caching_fails_once` |
| plugin_bridge_tests.rs | SDK layout-import | `detached_layout_import_delivers_input_to_shared_subscriber` |
| plugin_bridge_tests.rs | Steel worker cleanup, declaration and Git entry errors | `failed_reload_preparation_cleans_up_instances_and_workers_before_recovery` |
| plugin_bridge_tests.rs | SDK declared and idle | `failed_replacement_retires_old_instance_holds`, `removing_an_instance_fails_only_its_pipe_holds_and_ignores_late_completions` |
| plugin_bridge_tests.rs | SDK claims | `live_cached_claim_order` |
| plugin_bridge_tests.rs | SDK recipient | `manifest_bridge_cancelled_load_never_leaves_a_cached_pipe_recipient`, `unloading_a_plugin_does_not_block_pipe_completion_on_an_unrelated_data_operation` |
| plugin_bridge_tests.rs | cli_pipe_after_queued_rekey with SDK actor-pipe | `manifest_bridge_cli_pipe_after_queued_rekey` |
| plugin_bridge_tests.rs | SDK load-error | `manifest_bridge_reject_repeated_id_url_and_alias_pipes_until_explicit_reload` |
| plugin_bridge_tests.rs | tab-child | `manifest_bridge_startup_instance_is_cancelled_and_recreated_on_reattach` |
| plugin_bridge_tests.rs | tagged_output_batch with SDK actor-batch | `manifest_bridge_tagged_output_batch` |
| plugin_bridge_tests.rs | SDK keys, idle | `manifest_reset_updates_subscribed_plugins_and_future_loads` |
| plugin_bridge_tests.rs | SDK blocked-close | `overlapping_reloads_retain_data_until_success_failure_or_unload` |
| plugin_bridge_tests.rs | SDK owned | `owned_cli_pipe_records_command_output_and_unblock` |
| plugin_bridge_tests.rs | SDK idle, ready | `pane_preparation_publishes_before_a_newer_reload_or_retirement` |
| plugin_bridge_tests.rs | SDK reports | `pane_render_report_gate_follows_subscribers_and_forgets_history_on_close` |
| plugin_bridge_tests.rs | SDK idle caller 99 and builtin Strider | `picker_cwd_tracks_each_instance_without_locking_the_guest`, `picker_lifecycle_retires_owned_panes_before_replying_to_surviving_callers`, `picker_ownership_busy_clients_and_startup_cancellation` |
| plugin_bridge_tests.rs | SDK idle caller 99 and builtin Strider | `the_picker_driver_shows_strider_as_a_plugin_overlay` |
| plugin_bridge_tests.rs | declared, recipient | `pipe_launch_focus_preserves_ui_ownership` |
| plugin_bridge_tests.rs | busy_handlers with SDK theme | `plugin_thread_handlers_never_wait_for_a_busy_guest` |
| plugin_bridge_tests.rs | SDK poison | `poisoned_plugin_teardown_releases_resources_without_calling_guest_cleanup` |
| plugin_bridge_tests.rs | SDK hold | `reload_and_runtime_failure_release_explicit_holds_after_output` |
| plugin_bridge_tests.rs | SDK scratch | `reload_retains_temporary_data_and_old_users_cannot_remove_it` |
| plugin_bridge_tests.rs | SDK crash, recipient | `runtime_failure_keeps_the_healthy_peer_and_stale_failures_cannot_retire_a_reload` |
| plugin_bridge_tests.rs | SDK both | `shared_background_subscriptions_follow_the_client_after_detach` |
| plugin_bridge_tests.rs | SDK mode | `shared_builtin_clients_keep_actor_settings` |
| plugin_bridge_tests.rs | SDK bindings | `shared_initial_keybinds_replay_respects_lifetimes` |
| plugin_bridge_tests.rs | SDK startup-keys, keys | `shared_reload_reselects_detached_owner_before_load` |
| plugin_bridge_tests.rs | SDK scratch, idle | `temporary_data_lasts_through_before_close_and_cache_survives_shutdown` |
| plugin_bridge_tests.rs | assert_unload_cancels_queued_reload with SDK idle | `unload_cancels_a_queued_recovery_after_load_failure`, `unload_cancels_a_queued_reload_and_client_load` |
| plugin_bridge_tests.rs | web_publisher with SDK publisher | `web_startup_listener_pins_alias_and_keeps_independent_background_ownership`, `web_startup_peer_failure_keeps_primary_on_load_reload_and_attach` |
| plugin_bridge_tests.rs | SDK peer-failure | `web_startup_peer_generic_failure_cleanup_and_survivor_requirement` |
| plugin_bridge_tests.rs | custom_web_plugin with Steel deferred Load rejection | `web_startup_peer_pending_primary_keeps_deadline_and_later_failure_retries` |
| plugin_loader_tests.rs | SOURCE declaration scan and syntax diagnostics | `an_attaching_instance_names_an_entry_declaration_changed_since_the_load` |
| plugin_loader_tests.rs | SDK ready via HeldLoad | `attachment_during_initialization_loads_each_client_once_and_keeps_first_renders`, `disconnect_during_initialization_keeps_only_the_connected_clients_instance`, `disconnected_shared_initializer_keeps_configuration_until_unloaded` |
| plugin_loader_tests.rs | SDK ready via HeldLoad | `initialization_does_not_block_another_plugins_event_render_or_load`, `reconfigure_during_initialization_reaches_each_client_at_same_version`, `reconfigure_merges_partial_updates_and_clears_optional_settings` |
| plugin_loader_tests.rs | SDK ready via HeldLoad | `reconfigure_snapshot_and_publication_exclude_instance_registration`, `reload_during_initialization_rejects_the_superseded_loader`, `unload_during_initialization_cannot_publish_or_resurrect_metadata` |
| plugin_loader_tests.rs | SDK idle via reconcile_roots or reconcile_convergence | `background_reconciliation_clears_converged_manifest_ids`, `background_reconciliation_splits_manifests_across_roots` |
| plugin_loader_tests.rs | Steel source identity across roots | `background_reconciliation_clears_converged_steel_ids`, `background_reconciliation_splits_steel_sources_across_roots` |
| plugin_loader_tests.rs | SDK idle | `configuration_cache_retires_departed_and_headless_owners`, `disposed_instances_keep_retry_metadata_without_retaining_configuration`, `unused_loading_context_clones_release_their_configuration` |
| plugin_loader_tests.rs | SDK ready | `initial_load_after_owner_attachment_initializes_missing_peers_once`, `manifest_log_retained_caller_tracks_site_changes_and_clear`, `manifest_runner_test_callers_follow_only_their_own_session_registry` |
| plugin_loader_tests.rs | SDK ready | `metadata_lookup_does_not_wait_for_a_running_guest`, `reconfigure_while_reload_is_queued_reaches_the_replacement`, `stale_reload_cannot_dispose_a_newer_runtime` |
| plugin_loader_tests.rs | idle | `loading_context_uses_canonical_file_identity_for_storage_and_cache` |
| plugin_loader_tests.rs | selected_context with SDK ready | `manifest_bridge_symlinked_plugins_directory_loads_and_attaches` |
| plugin_loader_tests.rs | Manifest native path and log markers | `manifest_location_native_identity` |
| plugin_loader_tests.rs | Steel relative require and source guard | `ordinary_fallback_through_symlinked_plugins_directory_loads_and_attaches` |
| plugin_loader_tests.rs | SDK keys via HeldLoad | `peer_cloning_skips_clients_disconnected_after_its_snapshot` |
| plugin_loader_tests.rs | SDK commands, ready via HeldLoad | `reconfigure_during_initialization_reaches_each_client` |
| plugin_loader_tests.rs | SDK cwd | `reload_of_busy_plugin_keeps_the_changed_host_folder` |
| manifest_runner.rs | selected_context with independent v1 runner | `manifest_runner_failed_load_releases_intercept`, `manifest_runner_rejects_before_load`, `manifest_worker_child_ready_admission` |
| manifest_runner.rs | selected_context with independent v1 runner | `manifest_worker_invalid_rosters_prevent_spawn`, `manifest_worker_partial_spawn_and_load_failure_join_started_threads` |

The size drawers exercise repaint coalescing and rekeying. The scratch
peers replace `SCRATCH_PLUGIN` and check temporary storage through close and
reload. The ready peer replaces `SOURCE` for ordinary loader races. The keys
peer replaces `SUBSCRIBES_TO_INITIAL_KEYBINDS` and reports the actual
subscription. `with_open_picker` uses the same headless caller as the four
live picker tests. In `src/plugin_process/unit/host.rs`, `finder_request`
drives `picker_request_preserves_literal_options_cwd_and_nulls` and
`picker_request_non_utf8_cwd_keeps_guest_error` directly. The
`steel_picker_request_*` cases check the Scheme command outcome.

In `plugin_tests/script_plugins.rs`,
`migration_initializes_notification_policy_without_repeating_session_start`
uses separate SDK pane manifests for session start (`watch`) and notification
policy (`declared`). Resuming two clients must load only the policy, once.

The three `the_agent_exit_hook_*` tests use the `reentry` SDK pane with a
fixed `ChangeApplicationState` grant. They check replacement and title,
reopening after a pipe lookup and unload, and Escape closing the configured
terminal through both the PTY and screen.

Run `a_guest_opening_a_plugin_pane_returns_with_one_executor_thread` for
the pane and headless manifests alone. The refused Lua entry and malformed
Scheme diagnostics have separate tests. In `plugin_bridge_tests.rs`,
`manifest_bridge_failed_load_and_cancelled_context_release_temporary_data`
checks the SDK peer's Load error and cancellation before instantiation.

#### Remaining source fixtures

The following entries distinguish code that executes under Steel from
fixtures used for admission, diagnostics and retained history. The paths
in the first group are relative to `yinz-plugin-host/src/unit/`.

| Path and test or helper | Reason for keeping the input |
|---|---|
| `plugin_bridge_tests.rs` • `assert_reload_recovers` and the four `steel_*reload_recovers*` cases | `RECOVERABLE_SCHEME` checks script fallback, evaluator errors and recovery. Manifest retry uses `deferred_url_reload_recovers_after_load_failure` and the storage test. |
| `plugin_bridge_tests.rs` • `background_permission*`, `permission_callbacks_wait_for_cache_persistence`, `runtime_failure_while_waiting_for_permissions*`, `attachment_generation_public_permission_result*`, `steel_busy_permission_handlers` | Interactive requests, callback failures, coalescing, requester identity, cancellation and cache writes require the prompt path. |
| `plugin_bridge_tests.rs` • `steel_location_cache_*`, `steel_prompt_cache_tracks_repointed_source_per_plugin` | The host remembers deleted script declarations and their grants. A manifest is resolved by its current canonical root. After deletion use the retained ID for inspection and stop. |
| `plugin_bridge_tests.rs` • `background_identity_does_not_read_source_pipes`, `background_identity_resolves_script_paths_without_validating_source`, `run_plugin`, `plugin_status_bounds_only_the_outgoing_error` | The .scm, .ss and .sld paths, pipe names and diagnostic text are lookup or serialization data. |
| `plugin_bridge_tests.rs` • `steel_host_folder_changes*`, `steel_workers_release*`, `typed_worker_ops_name_limits`, `failed_reload_preparation*`, `steel_failed_loads_release_temporary_data` | Steel worker state, named worker teardown, declaration scan, malformed source and interpreter failure. |
| `plugin_bridge_tests.rs` • `steel_tagged_output_batch*`, `*steel_cli_pipe*queued_rekey`, `queued_steel_reply*`, `steel_timer_fixture`, `attachment_generation_shared_render*` | Bytevectors, async actor variables, evaluator queues, deferred stdout and cursor continuation ownership. The actor and batch tests have independent SDK cases. |
| `plugin_bridge_tests.rs` • `permission_web_fixture*`, `custom_web_plugin` | Permission FIFO and unresolved Steel deferred initialization, including rejection by pipe after partial publication. The normal web survivor and listener tests use publisher peers. |
| `plugin_bridge_tests.rs` • `check_configuration`, `reply_verification_bridge_both_faults`, `implicit_bridge_drop_collects_held_named_worker_after_mismatch`, `active_unload_watchdog_retires_call` | Override evaluator functions or observe worker, Describe and cancellation boundaries. |
| `plugin_bridge_tests.rs` • `strict_peer`, `v1_*` | Protocol fault injection and capability framing use runner overrides. Script-shaped paths identify the override. |
| `plugin_loader_tests.rs` • `request_while_initializing`, `permission_answer_keeps_events_cached*`, `retained_alias_keeps_cached_permissions*`, `manifest_location_pending_grant*` | Cached and interactive grant lifetimes with held initialization. |
| `plugin_loader_tests.rs` • `SOURCE`, `check_guard`, `ordinary_fallback_through_symlinked_plugins_directory_loads_and_attaches`, `loader_reports_root_setup_and_import_failures_separately`, `an_attaching_instance_names_an_entry_declaration_changed_since_the_load` | Entry scanning, relative require, import guard, source changes and syntax errors. The manifest fallback has a separate two-client test. |
| `plugin_loader_tests.rs` • `failed_load_disposes_workers*`, `runner_preparation_*`, `shipping_scan`, `v1_*`, `verified_pin_reaches_both_role_specs` | Worker admission, source readability, Lua refusal, runner override, Git pin and parent/worker provenance. |
| `plugin_loader_tests.rs` • `manifest_location_*steel*`, `manifest_location_*scheme*`, `manifest_location_plain_inspect*`, `manifest_location_runner_retry_and_git`, `background_reconciliation_*steel*` | Script vs manifest selection, unredirected grants, native path fallback, Git entrypoint and symlink cache semantics. |
| `plugin_tests/{mod,loading,script_plugins,headless}.rs` • `PLUGIN_FIXTURE`, `HEADLESS_HOOK_SCM`, `Session::write` | Shared script fixture aliases serve prompt, evaluator and hook adapter tests. Malformed layouts, undeclared syntax and refused Lua launches deliberately fail. The commands alias exists only in sessions staging its manifest. |

| Other paths and selectors | Reason for keeping the input |
|---|---|
| `src/unit/{portable_cli,plugin_lifecycle}.rs` • `inspect_scheme_retarget*`, `offline_log_*`, Git and authoring tests | Native byte spellings, deleted script history, static script inspection, catalog collisions and repository source contracts. |
| `src/unit/portable_cli.rs` • `shared_test_session` and `src/unit/client_update_builtin_generation.rs` • generation exchange | The throwing shared-test.scm and stale web.scm are unused sentinels. Preserve their bytes and unrelated custom.scm across reloads and installs. |
| `yinz-integration-tests/tests/unit/file_finder/structured_openers.rs` • `reader_permission_denial_and_missing_source_leave_no_finder` | missing.scm deliberately has no entrypoint. The denied reader is a separately admitted manifest peer. |
| `yinz-integration-tests/tests/{cli,steel_scenarios}.rs` • `lazy_plugin_load_failures*`, `background_startup_rejections*` | Missing and malformed destinations and obsolete repl.scm probe failure isolation. An admitted SDK peer separately records entry into Load. |
| `yinz-integration-tests/tests/{steel_plugins,steel_scenarios}.rs` • `steel_palette_prompt_lifecycle`, `steel_new_tab_refusals_explain_how_to_request_permissions`, `steel_*`, `embedded_steel_*` | Paste, default denial, grant retry, language-specific palette, HTTP, worker, sequence, layout and hook helpers. Fixed-grant versions use real SDK command results. |
| `yinz-integration-tests/tests/plugin_testing.rs` and installed suites | Generated Scheme sessions and embedded sources exercise the test-session adapter, import and authoring contracts. The finder cases in `tests/unit/file_finder/` start real PTYs directly. |
| `yinz-steel` • `worker_transport` and `manifest_runner_describe*` | Independent protocol peer for Describe before Load, framing, invalid replies, deadline and retirement. Keep compiler and evaluator input separate from this transport check. |

For future additions, trace file extensions, embedded `(define` forms,
`include_str!`, plugin aliases and generated test sessions through the
caller. Stage positive peers in fresh private directories. Keep stale
entrypoints only in cases that explicitly check their bytes.
