# Plugin tests

See [manifest registration](PLUGIN_RUNNERS.md#runner-walkthrough) in
`yinz plugins docs runners` and the [Rust clock](PLUGINS.md#rust-clock)
in `yinz plugins docs guide`. For session-free tests use the [Rust SDK
Harness](PLUGIN_SDK.md#rust-sdk) in `yinz plugins docs sdk`. See [repository entrypoints](GIT_PLUGINS.md)
in yinz plugins docs repositories. Use your language’s native tools for unit tests.

## Installed builtin coverage

Run these commands from the repository root. The Rust tests in
`yinz-integration-tests/tests/unit/builtin_sessions/` install the shipped assets
and exercise SDK plugins through disposable servers. Stale cases reinstall over
invalid Scheme entrypoints and drivers. The inventory compares the executed cases
with the production registry and rejects nested `.scm`, `.ss` and `.sld` files
in a clean installation. Use the following commands to check registry identity,
factory availability and the locked dependency inventory.

```sh
cargo x test -p yinz-builtins -p yinz -E 'test(/registry_lookup_is_exact|builtin_sdk_runner_default_cli/)' --no-tests fail
cargo x test -p xtask -E 'test(/workspace_excludes_retired_engine|retired_engine_inventory/)' --no-tests fail
```

Agent-service runs through new-agent and context-menu.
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
`yinz-integration-tests/tests/plugin_testing.rs`. Test SDK fixtures with the feature enabled.

```sh
cargo x test -- -p yinz --features builtin-sdk-fixture --test portable_cli -E 'test(/^builtin_sdk_inspection_/) + test(/^shared_test_/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^external_sessions::external_fixture_real_session_provider_events$/)' --no-tests fail
```

### Builtin web app

The builtin `web` plugin is a Rust SDK plugin. Its tests in
`yinz-builtins/src/unit/web.rs` and `web_actions.rs` run it in the SDK harness,
which answers its host commands. They cover publication order and bytes, the
title fallback, load failures, each enriched route, refused and malformed
requests, replies under the original actor, expiry of all 64 request slots and
unload. Plugin host tests check request decoding and routing.

```sh
cargo x test -- -p yinz-builtins --features web-render --no-tests fail -E 'test(/web/)'
cargo x test -- -p yinz-plugin-host --no-tests fail -E 'test(/web_routes/)'
```

```sh
cargo x integration-test -- -E 'test(web_agents_annotations_http)' -j 16 --no-tests fail
```

`migrated_builtins_load_through_the_real_host_dispatcher` loads the installed
builtin through the real host dispatcher and publishes its tree to a site handle.
`cargo x test -p yinz --bin yinz -E 'test(/web_tests::/)'`
checks the shipped static tree: whole-tree installation, the served-file
allowlist and limits, page and manifest references, the import graph, vendor
provenance and digests, the single audited section `import()`, the single
server-HTML sink and CSP-safe templates.
`nested_static_assets_survive_exchange_without_unserved_records` in yinz-runtime
checks that nested `web/static` files are retained across installation exchange.

The frontend's DOM-free modules have Node tests with injected fetch, storage,
clocks and timers. They need no installed packages:

```sh
node --test yinz-builtins/src/unit/web/{api,login,section,timeline,submission,push}.test.mjs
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
`run.mjs --suite=sections` against the builtin app and a staged SDK plugin that
registers eight sections, and the same filter selects it. It always runs its whole short suite: the scenario
selection variables below apply only to the default suite. The `web_registered_sections_`
integration tests check that plugin over HTTP without a browser, including reload,
crash and unload. `web_sections_fixture_publishes_bootstrap_nested_assets_and_authenticated_routes`
checks a custom app that supplies its own sections.

The browser fixture mirrors the default agent-row and agent-header structures
and checks preview boundaries, Unicode, escaping and raw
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
by side panes with independent scrolling, pinned and anchored Timeline items
and Term pinned and reading rows; that All keys, Send keys, a Reader item,
Prompts and the inspector icon show Term in Split's place and closing the
inspector restores Split, with the same terminal, its reading row and the
Timeline anchor; that Respond in terminal focuses the Split terminal; an idle
Move ended by Split and a busy one making Split aria-disabled with its reason;
Split at 1240, 1150 and 1100px with the inspector closed, and its 1099, 719 and
390px fallbacks with `tab=split` kept in the URL,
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
The twelve `desktop ux:` scenarios (`YINZ_WEB_BROWSER_FILTER='desktop ux: '` with
`YINZ_WEB_BROWSER_EXPECT=12`) cover the 1100px and wider design, and that waiting
agents, answers and Markdown look alike below it. They check that
only primary commands use the solid accent and that hover changes colors without
moving anything; that **Next** opens waiting agents in turn, keeps focus on their
cards, keeps drafts and keeps the page title's count; that **Next** reopening a
rejected peer leaves the following card click alone; that cards hold their order
under the mouse but not under keyboard focus; the **Needs you in other groups** list's
order, limit, filter independence and focus; waiting ages and one-row card actions
with fine and coarse pointers; the compact header at 1100, 1280, 1440 and 1920px, with
Cancel exactly over Interrupt, and the reading column; Markdown spacing on desktop and
phones; a permission card arriving in view, its command and complete escaped
arguments, a truncated preview and **Needs your answer**, which goes once the decision
is submitted; Term's **Answer in Timeline** bar; and the prompt box's guidance. The
eighteen `everyday use:` scenarios (`YINZ_WEB_BROWSER_FILTER='everyday use: '` with
`YINZ_WEB_BROWSER_EXPECT=18`) check resizing the inspector by pointer and keyboard,
its limits and its remembered width; that background polls leave the status label
alone; answers kept across tabs and agents; answering on a phone and moving to the
next waiting agent; readable tool records with hostile text; a preview opening at its
cited line; **Latest** and sending reaching the end; terminal text sizes; quick keys
ignored when they just moved or appeared, but not when only something above the screen
changed; a failed or refused answer, and a question straight after an answered one; an
answer still on its way when its page is left and opened again; an
agent that needs its terminal opening there, and one that returns leaving a reader's
Timeline alone; a refused peer opening again; focus after Send and Close; a terminal
reader's place across a redraw, what returns it to the end, and the answer button on a
landscape phone; what Start agent remembers; and how long failures stay. The
`desktop polish:` scenarios (`YINZ_WEB_BROWSER_FILTER='desktop polish: '` with
`YINZ_WEB_BROWSER_EXPECT=48`) check, in this order, loading and progress: the toolbar,
tabs and prompt box keeping their places while an agent or a peer opens; saved text of
an agent that is gone; a failed first read; the center without an agent; progress in the
pressed control of a task, Interrupt and the other actions, with nothing else moving; and
loading texts that name what loads. Prompts: a sent message leaving the box, undelivered
text returning only to a blank box, queued messages, a draft that follows a new
conversation, is held first, is split by it, or stays behind; writing to a previewed agent; a refused
Enter; the send key; and the size and look of the box and Send. The Timeline: long
messages opened in place, line breaks in prompts, the reading column, day dividers,
clicks on a request that just appeared or came into view, and Enter and Shift+Enter in question forms. The
list: outcomes named for an agent that is not on screen, **Draft**, **Not sent**,
**Check message** and **Finished** marks, a launch that becomes ready while the user types, and a double-click
on a card's key. Term: keys typed while it reconnects or on a dead connection, the planned rollover, its status
line, copying, clicked quick keys, the way in and out, the focus after `/clear`, and
24-bit colors. At 1100px and
wider the `action toolbar fits` scenarios accept 32px targets with a mouse, and 44px
elsewhere.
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
18 minutes. Each result line shows its scenario's elapsed time, and the test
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
The peer exercises a public command and opaque payload through the
supervisor, host command dispatcher and delivery scopes.

```sh
cargo x test -p yinz-plugin-host -E 'test(=plugin_process::peer::ordinary_host_lifecycle)' --no-tests fail
cargo x test -p yinz-plugin-host -E 'test(=background_worker::tests::ordinary_named_worker_binding)' --no-tests fail
cargo x test -p yinz-plugin-host -E 'test(=plugin_process::peer::interrupt_during_host_reply)' --no-tests fail
```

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
| `configuration_palette` 1 | configuration palette applies a setting to the session and returns to its category | - | Turn pane frames off for the session, read the result in the list |
| `configuration_palette` 2 | configuration palette drops text that was not kept and applies a kept draft | - | Dismiss an edited filepicker folder, keep the next one, close and reopen, review, apply |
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

The 17 `_stale` selectors repeat every row except context_menu and shared_test after reinstall. The ten former host wrappers repeated agent-policy, context-menu, all three bars, session/layout/plugin/configuration palettes and agent-exit. The portable CLI covers shared clients and departures. The Rust session and HTTP tests below stage SDK peers for provider events and custom web routes. Add new SDK cases to the registration and this map together.

`host-command` has no row because it installs no files. The `host_command_*` tests cover it: the SDK harness in `yinz-builtins`, a call in progress in `yinz-plugin-host` and the real CLI in `headless_plugins`.

## External plugin coverage

Follow [the build and staging steps](PLUGINS.md#rust-manifest-examples).
A third-party project needs the SDK, its own executable and plugin.kdl.
Enable test-support as a dev dependency for Harness. Drive load, events and
render in Rust, script host responses and check the commands. For interactions
between processes, launch an isolated session and drive its CLI. Use
explicit subscriptions, match pipe sources and correlation IDs, and handle
refused host calls. The marker provider shows how to reply to a plugin caller.

Repository tests retain fresh executable copies for each run. Use cargo x
so the host tests receive YINZ_TEST_SDK_RUNNER and integration tests also
receive YINZ_TEST_EXAMPLES. Neither variable is required by installed plugins.

| Previous input | Replacement and assertion layer |
| --- | --- |
| fixture-plugin-for-tests and shared command scripts | Host plugin_tests stage the SDK commands peer. The layout-writer peer checks refusal of ungranted saves and renames. The probe replaces fixture.scm, fixture_spawn_agent and fixture_with_permissions for configuration, load and PTY dispatch. commands.json maps keys to v1 commands. Render, events, layout, watch, worker, pipe and grant assertions run across process boundaries. Protocol faults stay in v1_runner. |
| Batch logger and agent exit reentry | SDK batch and reentry peers check actor identity, render counts, pipe ordering across failure and payload delivery during load and disconnect. |
| Claude permission observer | The SDK permission-observer uses a fixed ReadApplicationState grant to count PaneUpdate and AgentEvent transitions independently. |
| Scheme RPC service and implicit caller | external_fixture_real_session_rpc starts a disposable binary with two manifest peers, checks CLI blocking, source ID, stored rows, errors and reply size. Reload checks persisted rows. Root projects tests send unauthorized writes from the caller. |
| CLI recipient, watcher and last-pane guard | cli, headless_plugins and last_pane exercise EOF, foreground focus, shared repaint after detach, reload, multipane child loss and guarded shell replacement. |
| a_scheme_harness_spawns_an_agent_waits_on_it_prompts_it_and_sees_it_exit | external_fixture_agent_harness checks the reported terminal, exact paste, exit and reload. Its denied case omits RunCommands. |
| `agent-provider.scm` and `secondary-agent.scm` | `external_fixture_real_session_provider_events` stages two shared SDK plugins and checks both `AgentProvidersChanged` snapshots and the final `GetAgentProviders` reply. |
| observe.scm, timezone pane/provider, image and one-shot panes | agent_service tests same-host and other-host replacement. client_timezone checks attached and disconnected clients and palette execution. kitty_graphics checks terminal bytes. |
| clock, capabilities, forms, notification-policy, marker-project, palette-table, agent-waiting, busy-agent-guard and agent-stack | rust-clock and rust-plugin-examples use Harness. Whole-app tests stage the programs for keyboard, hook, policy, provider, close-guard and pane arrangement behavior. |
| Transport, web-app, web-custom, web-sections, web-annotations | Host transport and restored publication tests stage manifest peers. HTTP tests use custom-web, native AgentView replies, remote duplication, authenticated sections and annotation redaction. SDK site tests cover filtering, order, escaping and duplicate replies. Browser sections use the builtin app with the `web-section` peer. |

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
The disposable session also exercises named worker retirement across reload,
a crashing initializer, grant denial and an unresponsive unload. The keyboard test waits for
the shell and manifest pane to render, sends a key and checks server and
runner retirement after a controlled failure. A separate client attaches to a
disposable server, filters the palette for the Rust table example and opens
the first record. It checks the rendered result after each selection. The
whole-app harness covers bracketed paste and table layout. The installed test-session
adapter separately checks literal dollar signs and assertion cleanup.

### Focused migration checks

Run individual cases with

    cargo x test -p rust-plugin-examples
    cargo x test -p yinz-plugin-host -E 'test(plugin_fixtures_and_examples)' --no-tests fail
    cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/external_fixture_|builtin_inventory/)' --no-tests fail
    cargo x test -p yinz-plugin-host -E 'test(/manifest_runner::|plugin_tests::|web_transport_|web_startup_|external_fixture_/)'
    cargo x integration-test -j 16 -E 'test(/external_fixture_|web_sections_|web_registered_sections_|web_agents_|web_sdk_|web_custom_|web_startup_/)'

The ignored browser and remote SSH suites are separate.
