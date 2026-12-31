# Yinz defect audit

I reviewed Yinz 0.1.7 at `8bbdbcc9c`, focusing on live panes, configuration, session restore and CLI input. **43 of 68 findings are fixed**, including ranks 1–20. I repaired 23 additional findings in the same parts of the code. The remaining 25 have reproduction steps and source links below.

| Severity | Fixed | Open | Main risk |
| --- | ---: | ---: | --- |
| Critical | 4 | 0 | Loss of active work or termination of the wrong process |
| High | 19 | 0 | Unintended command execution, disclosure of data or an unusable session |
| Medium | 16 | 15 | Lost behavior or state, wrong target or rejected valid configuration |
| Low | 4 | 10 | Appearance, diagnostics and uncommon input combinations |

I ranked findings by potential harm, ease of triggering the problem and recovery options. Within each band, the order is a judgment call. I had no production frequency data. Each row describes a distinct user-visible failure. Several share a cause and a regression test.

The examples describe the original behavior. CLI examples omit `yinz action`. Layout examples are KDL fragments inside `layout { … }`. Bindings are individual KDL action nodes. **Avoid trying destructive cases on a live session.** Each **Fixed** link opens a regression test. Each **Open** link points to the affected source.

## Priority repairs

| Rank | Severity | Trigger and impact | Result and evidence |
| ---: | --- | --- | --- |
| 1 | Critical | A bare `OverrideLayout` binding produces zero replacements. Every open tab became surplus and a successful empty completion closed the session. | [Fixed](../yinz-screen/src/unit/screen_tests/override_layout.rs#L1900) · Refuse empty requests and verify that each requested target has exactly one replacement before closing any surplus tab. [Incomplete batch](../yinz-screen/src/unit/screen_tests/override_layout.rs#L2075) |
| 2 | Critical | `OverrideLayout` with `apply_only_to_active_tab "true"` or quoted retention flags treated those values as false. An intended single-tab change could discard other tabs or running panes. | [Fixed](../yinz-config/src/kdl/unit/keybinds.rs#L1286) · Validate scope and retention booleans before selecting the default layout. |
| 3 | Critical | `new-pane --plugin strider --in-place --pane-id terminal_5 --close-replaced-pane` from terminal 2 dropped the explicit ID. It could terminate terminal 2. | [Fixed](../yinz-integration-tests/tests/cli.rs#L1627) · Carry the ID through CLI conversion, IPC and routing. Refuse malformed terminal and plugin targets. A dedicated IPC tag prevents an older server from ignoring an explicit plugin target. [IPC](../yinz-ipc/src/ipc/tests/roundtrip_tests.rs#L7947) [Malformed ID](../yinz-ipc/src/ipc/tests/roundtrip_tests.rs#L7971) |
| 4 | Critical | Start a layout override, close a target or surplus tab and create another tab with its ID before completion. The old request could replace or close the new tab. A failed override could also undo the new reservation. | [Fixed](../yinz-screen/src/unit/screen_tests/override_layout.rs#L1932) · Verify the original tab instance at commit, surplus cleanup and rollback. [Rollback](../yinz-screen/src/unit/screen_tests/override_layout.rs#L2049) |
| 5 | High | `OverrideLayout { layout 3; }` silently loaded the default layout. A mistyped layout reference could replace working tabs with an unrelated layout. `NewTab` had the same fallback. | [Fixed](../yinz-config/src/kdl/unit/keybinds.rs#L1286) · Reject ill-typed or duplicate layout references before lookup. |
| 6 | High | A delayed new tab could land panes in another pending tab that reused the ID. An old failure could also cancel that tab. | [Fixed](../yinz-screen/src/unit/screen_tests/override_layout.rs#L1969) · Carry the reservation across plugin loading, terminal creation and screen delivery, including blocking and detached requests. Stop cancelled work and discard stale results. [Plugin cancellation](../yinz-plugin-host/src/unit/plugin_tests/loading.rs#L918) |
| 7 | High | A delayed `NewTab` could consume another session’s incoming terminals when their destination reused the same numeric tab ID. The actual transfer could then start the commands again. Closing a pending transfer also acknowledged failure before releasing its processes. | [Fixed](../yinz-pty/src/unit/pty_tests.rs#L7593) · Pair the PTY transfer with the unique tab incarnation. On cancellation, release the supervisors before allowing the source to reclaim them. Drop late layouts without closing the returned terminals. [Rollback](../yinz-screen/src/unit/screen_tests/scroll_and_warp.rs#L6312) [Missing claim](../yinz-pty/src/unit/pty_tests.rs#L7652) |
| 8 | High | `Run "job" { ssh "lab"; }` and `bubblewrap` children silently ran the command locally without the requested target. | [Fixed](../yinz-config/src/kdl/unit/keybinds.rs#L1328) · Reject unsupported `Run` options with a configuration error. |
| 9 | High | A pane template with `ssh="host"` accepted an `edit` or plugin consumer and silently switched to the local host. | [Fixed](../yinz-config/src/unit/layout_test.rs#L4809) · Reject the incompatible target and run combination. |
| 10 | High | Changing a suspended template’s command or adding just an SSH host ran the job immediately. A Bubblewrap template with a command supplied at the use site also lost `start_suspended=true`. | [Fixed](../yinz-config/src/unit/layout_test.rs#L4769) · Keep the inherited start policy unless explicitly overridden. |
| 11 | High | `Run "job" { start_suspended "true"; }` ran immediately. A malformed launch flag was treated as absent. | [Fixed](../yinz-config/src/kdl/unit/keybinds.rs#L1328) · Require actual booleans and reject duplicate child options. |
| 12 | High | Floating pane children and pane-template consumers accepted unknown options. Misspelling `start_suspended` on either path launched the job immediately. | [Fixed](../yinz-config/src/unit/layout_test.rs#L4826) · Validate option names on both paths, including child nodes. |
| 13 | High | A layout accepted `args="--dry-run"`, repeated or named `args`, or `command "job" "--dry-run"`. The command could run with options missing. | [Fixed](../yinz-config/src/unit/layout_test.rs#L4826) · Require a single program and one positional argument list. Check launch settings against the final command after template expansion and reject duplicates. |
| 14 | High | A layout with `default_tab_template`, a startup tile and a top-level floating command copied the command into every subsequent tab. | [Fixed](../yinz-config/src/unit/layout_test.rs#L4901) · Keep startup floating commands out of the reusable template. |
| 15 | High | Recovery messages inserted the session name directly into shutdown commands and a process-search expression. Names such as `dev tools`, `-work` and `dev.1` could split, act as flags or match another server. | [Fixed](../yinz-cli/src/unit/sessions_tests.rs#L155) · Quote the command argument, protect leading dashes and require verification of the socket path before stopping a process. |
| 16 | High | `MessagePluginId` without a recipient built an untargeted pipe. The plugin host could distribute the payload to other plugins. | [Fixed](../yinz-config/src/kdl/unit/keybinds.rs#L1363) · Require a single valid recipient ID. |
| 17 | High | `new-tab --layout-string` and `--layout` implicitly replaced the layout’s declared working directory with the caller’s. Commands could run in the wrong project. | [Fixed](../yinz-cli/src/unit/path_resolution.rs#L253) · Use the caller only to resolve relative paths and keep an explicit `--cwd` override. |
| 18 | High | A local `new-tab` caller supplied its machine’s directory to SSH panes with a relative or omitted remote path. | [Fixed](../yinz-cli/src/unit/path_resolution.rs#L253) · Apply local defaults only to local panes in mixed layouts. |
| 19 | High | A command or plugin inserted into a layout slot lost that slot’s `cwd`. For example a `pwd` command in the `source` pane under `/project` used the caller’s directory. | [Fixed](../yinz-integration-tests/tests/cli.rs#L1675) · Resolve the slot directory in both explicit layouts and the server’s `new_tab_template` before placing the initial command or plugin. [Server template](../yinz-integration-tests/tests/cli.rs#L1698) [Plugin alias](../yinz-plugin-host/src/unit/plugin_tests/loading.rs#L861) |
| 20 | High | `new-pane --cwd /work` discarded the directory when no program was named. The shell could open in the caller’s project. | [Fixed](../yinz-integration-tests/tests/cli.rs#L1610) · Request the configured server shell explicitly and preserve its arguments and the requested directory. [All placements](../yinz-cli/src/unit/path_resolution.rs#L215) [Invalid request](../yinz-ipc/src/ipc/tests/roundtrip_tests.rs#L7986) |

## Additional findings

The following rows continue the severity ranking and include the additional fixes.

| Rank | Severity | Trigger and impact | Result and evidence |
| ---: | --- | --- | --- |
| 21 | High | Saving a session with a literal dollar sign in a path could make the whole layout unreadable on restore, or substitute an environment value into a different path. | [Fixed](../yinz-session/src/unit/session_serialization_tests.rs#L2200) · Quote expandable paths on save. Preserve literal plugin options and command arguments. |
| 22 | High | `new-tab` could report success while dropping the requested program or plugin if all slots were already occupied. Other layout commands could still start. | [Fixed](../yinz-cli/src/unit/actions.rs#L2542) · Check capacity in every explicit tab before sending any action, then check server-side templates before reserving a tab. [Server validation](../yinz-integration-tests/tests/cli.rs#L642) |
| 23 | High | An SSH command only present in a saved template inherited a live local directory on reload. A relative SSH `cwd` could also be prefixed with the server startup directory. | [Fixed](../yinz-bus/src/unit/session_layout_metadata_inline_tests.rs#L709) · Keep remote template paths relative to their host and save local directories on their own panes if any reusable layout uses SSH. [Swap layouts](../yinz-bus/src/unit/session_layout_metadata_inline_tests.rs#L754) |
| 24 | Medium | An editor consumer with its own `cwd="sub"` could turn `edit="file"` into `sub/sub/file` when its template supplied a directory. | [Fixed](../yinz-config/src/unit/layout_test.rs#L4859) · Keep the explicitly anchored edit path when merging the template. |
| 25 | Medium | Even a direct relative `edit` path could get its directory prefix again at process launch or after another session save. | [Fixed](../yinz-pty/src/unit/pty_tests.rs#L7558) · Convert an already anchored relative path back to its argument at the launch and save boundaries. [Restore](../yinz-session/src/unit/session_serialization_tests.rs#L2160) |
| 26 | Medium | The session recorder treated editor switches such as `hx --health`, `nvim +terminal` and `vim +4 -R` as filenames. | [Fixed](../yinz-bus/src/unit/session_layout_metadata_inline_tests.rs#L692) · Preserve non-file invocations as commands. |
| 27 | Medium | `send-keys --pane-id 3 Esc` sent the Kitty escape sequence to a legacy terminal. The same key without a target worked. | [Fixed](../yinz-integration-tests/tests/cli.rs#L1570) · Carry the logical key to the addressed pane for encoding. Raw writes remain byte-oriented. [Kitty mode](../yinz-integration-tests/tests/cli.rs#L1592) |
| 28 | Medium | A `new_tab_template` plus only startup `floating_panes` lost the startup programs. The parser returned just the future template. | [Fixed](../yinz-config/src/unit/layout_test.rs#L4901) · Build the initial tab independently when explicit startup floating panes exist. |
| 29 | Medium | Top-level floating panes before a named tab were quietly discarded. The reverse order already failed. | [Fixed](../yinz-config/src/unit/layout_test.rs#L4970) · Reject mixed tabs and top-level panes in either order. |
| 30 | Medium | `pane cwd="folder"` containing a plugin ignored the pane directory when the plugin supplied none. | [Fixed](../yinz-config/src/unit/layout_test.rs#L4880) · Inherit the pane directory, preserving an explicit plugin override. |
| 31 | Medium | A template consumer could attach a command to an existing split. Only the leaves are spawned, so the command disappeared. | [Fixed](../yinz-config/src/unit/layout_test.rs#L4809) · Reject an effective run on a container after merging. |
| 32 | Medium | `pane plugin="strider"` produced an empty shell, and two plugin blocks on one pane dropped the second block. | [Fixed](../yinz-config/src/unit/layout_test.rs#L4826) · Require a single plugin child declaration. |
| 33 | Medium | A nested `children` placeholder left empty in a tab template remained unresolved. The default pane was missing. | [Fixed](../yinz-config/src/unit/layout_test.rs#L4934) · Fill nested slots using the same recursive insertion as populated templates. |
| 34 | Medium | Opening several tabs from a file or inline layout ignored the explicit `focus=true` index and took focus on the first tab. | [Fixed](../yinz-cli/src/unit/path_resolution.rs#L318) · Use the parsed tab position and still honor `--no-focus`. |
| 35 | Medium | A template with `close_on_exit=true` stopped closing after a command substitution. Finished jobs left unexpected held panes. | [Fixed](../yinz-config/src/unit/layout_test.rs#L4769) · Preserve the template’s exit policy and allow explicit overrides. |
| 36 | Medium | The CLI reported success for keys that encoded to zero bytes, including `F36` and `Menu`. A multi-key sequence could be partially delivered. | [Fixed](../yinz-cli/src/unit/actions.rs#L2601) · Check the entire sequence and report the invalid position before sending. |
| 37 | Medium | Tab-template definitions and consumers lost `hide_floating_panes` and `user_named`. A hidden surface could appear and an explicit name could be overwritten. | [Fixed](../yinz-config/src/unit/layout_test.rs#L4934) · Carry template flags through expansion and honor explicit false values. |
| 38 | Medium | The session writer omitted `hide_floating_panes` from `new_tab_template`, changing every new tab after restore. | [Fixed](../yinz-session/src/unit/session_serialization_tests.rs#L2248) · Write the visibility policy on the saved template node. |
| 39 | Medium | An empty or whitespace-only `ssh` layout destination reached the launcher. The CLI already rejected the same destination. | [Fixed](../yinz-config/src/unit/layout_test.rs#L4809) · Use the shared SSH destination validator while parsing layouts. |
| 40 | Medium | `pane_template name="t" width=5` followed by `floating_panes { t tabbed=true { pane name="a" { plugin location="strider"; }; }; }` drops the plugin and the tab descriptor. A direct `pane tabbed=true` keeps both. | [Open](../yinz-config/src/kdl/kdl_layout_parser.rs#L1349) |
| 41 | Medium | `pane_template name="t" contents_file="/tmp/pane.txt"` followed by `t` ignores a readable file. A plain pane with that file restores the text. | [Open](../yinz-config/src/kdl/kdl_layout_parser.rs#L1536) |
| 42 | Medium | `SwitchSession name="work" pane_id=2 is_plugin="true"` resolves terminal 2. A quoted plugin flag silently changes the target type. A string `pane_id="plugin_2"` loses the selector entirely. | [Open](../yinz-config/src/kdl/action.rs#L1440) |
| 43 | Medium | `HideFloatingPanes "123"` becomes an action on the current tab. The same silent fallback affects `ShowFloatingPanes`. | [Open](../yinz-config/src/kdl/action.rs#L1396) |
| 44 | Medium | A pane template `t` whose body is `pane { pane; children; }` leaves its nested slot unresolved when invoked as `t`. Only one of the two expected panes exists. This is separate from tab-template expansion. | [Open](../yinz-config/src/kdl/kdl_layout_parser.rs#L1315) |
| 45 | Medium | `pane_template name="t" stacked=true { pane; children; }` plus `t { pane; pane; }` produces an expanded stack inside a stack. A direct stack prohibits grandchildren. | [Open](../yinz-config/src/kdl/kdl_layout_parser.rs#L1218) |
| 46 | Medium | `pane_template name="t" stacked=true` followed by `t` accepts a stack with no members. The ordinary pane validator rejects the same empty stack. Template instances also accept `expanded=true` outside a stack. | [Open](../yinz-config/src/kdl/kdl_layout_parser.rs#L1536) |
| 47 | Medium | `new-pane --plugin strider --near-current-pane` loses the anchor request in `NewTiledPluginPane`. A plugin can end up beside a different pane after focus moves. | [Open](../yinz-cli/src/actions/panes.rs#L87) |
| 48 | Medium | `new-pane --plugin strider --stacked` converts into an ordinary tiled plugin request, losing the requested stack placement. | [Open](../yinz-cli/src/actions/panes.rs#L87) |
| 49 | Medium | `change-floating-pane-coordinates --pane-id terminal_2 --x 200% --height 5` applies only the height. The invalid coordinate silently disappears when a valid field accompanies it. | [Open](../yinz-core/src/geometry.rs#L412) |
| 50 | Medium | `pane_template name="p" pinned=true` fails with a string-type error. A direct floating pane accepts the boolean and the earlier template classifier also expects a boolean. | [Open](../yinz-config/src/kdl/kdl_layout_parser.rs#L1436) |
| 51 | Medium | `pane_template name="t" borderless=true width=4` is rejected for mixing tiled and floating properties even though a direct floating pane supports both. | [Open](../yinz-config/src/kdl/kdl_layout_parser.rs#L1476) |
| 52 | Medium | `pane size="0"` yields a zero-cell fixed split. `pane size=0` is refused as too small. | [Open](../yinz-config/src/kdl/kdl_layout_parser.rs#L336) |
| 53 | Medium | In the attach picker, `KeyParser::feed` on bytes `1b 5b 03` followed by `flush()` loses Ctrl-C. An unfinished escape sequence absorbs the interrupt. | [Open](../yinz-cli/src/session_picker.rs#L461) |
| 54 | Medium | The same picker fed `f0 0d` waits for two more UTF-8 bytes even though the second byte is already invalid. Its timeout drops the Enter key with the broken character. | [Open](../yinz-cli/src/session_picker.rs#L486) |
| 55 | Low | An implicit first tab reset a default template’s vertical split to horizontal when the layout had no top-level direction. | [Fixed](../yinz-config/src/unit/layout_test.rs#L4934) · Apply top-level defaults only when the property was supplied. |
| 56 | Low | Floating panes lost their borderless style across a session save. | [Fixed](../yinz-session/src/unit/session_serialization_tests.rs#L511) · Write borderless state for floating panes. |
| 57 | Low | `Run "echo" { borderless true; }` dropped the requested frame setting on a tiled pane. | [Fixed](../yinz-config/src/kdl/unit/keybinds.rs#L1328) · Read and write tiled `borderless` bindings and check the round trip. |
| 58 | Low | `Run "echo" { direction "luft"; }` silently used automatic placement. | [Fixed](../yinz-config/src/kdl/unit/keybinds.rs#L1328) · Report an invalid direction during configuration loading. |
| 59 | Low | `new-pane --in-place --stacked -- sh` accepts contradictory placements and silently chooses in-place. `launch-plugin --in-place --floating strider` likewise accepts conflicting placements. | [Open](../yinz-cli/src/args.rs#L2141) |
| 60 | Low | `new-pane --stacked --borderless true -- sh` drops the frame flag. `--in-place` has the same loss. The blocking forms preserve it. A tiled plugin request also loses `--borderless`. | [Open](../yinz-cli/src/actions/panes.rs#L173) |
| 61 | Low | `new-pane --configuration-json '{"x":"1"}' -- sh` parses plugin configuration, discards it and runs a terminal without alerting the caller. | [Open](../yinz-cli/src/actions/panes.rs#L42) |
| 62 | Low | Set `split_direction="vertical"` on a consumer of a pane template containing two panes. The existing split stays horizontal when no new child panes are inserted. | [Open](../yinz-config/src/kdl/kdl_layout_parser.rs#L1209) |
| 63 | Low | `pane_template name="t" default_bg="#336600"` and `t default_fg="#88ff55"` lose both colors. A plain pane accepts the same colors. | [Open](../yinz-config/src/kdl/kdl_layout_parser.rs#L1250) |
| 64 | Low | `pane_template name="t" width=5` followed by `floating_panes { t borderless=true; }` loses the consumer’s borderless flag. | [Open](../yinz-config/src/kdl/kdl_layout_parser.rs#L1396) |
| 65 | Low | A binding `GoToTab 2 5` silently ignores the extra destination and goes to tab 2. `GoToTabInGroup` shares the parser. | [Open](../yinz-config/src/kdl/action.rs#L1670) |
| 66 | Low | `Run "cmd" { width "10%"; }` accepts a floating-only width on a tiled command and discards it. The CLI requires floating mode. | [Open](../yinz-config/src/kdl/action.rs#L1837) |
| 67 | Low | `truncate_to_width("👩‍💻", 2)` returns a woman and a dangling joiner. The laptop is cut off even though the joined emoji fits in two columns. | [Open](../yinz-cli/src/session_picker.rs#L509) |
| 68 | Low | Type `project-123` in a 12-column attach picker. `PickerState::render(12, 3)` shows only `pro` in the input field and clips the cursor. Further typing changes the invisible suffix. | [Open](../yinz-cli/src/session_picker.rs#L290) |

## Review and verification

I followed requests from parsing through IPC, routing, plugin loading, terminal creation and the screen update. The screen tests deliver completions in controlled order so a tab can disappear and its numeric ID can be reused before success or failure. They check which panes survive, which are cleaned up and whether pending navigation resumes. The transfer tests also check that a stale request cannot take another tab’s terminals, start a duplicate command or close processes being returned to the source. Integration tests use isolated sessions to exercise the real CLI, including a caller and a separate replacement target, a missing target, both keyboard modes, a command in a server-defined template and transfers between sessions.

I compared 163 inputs against the original and rebuilt code with temporary probes covering 91 layouts, 31 bindings and 41 CLI invocations. The serialized result or error changed in 62 cases. That count includes related variants and excludes internal fields skipped by serialization. The 21 open CLI and configuration examples still reproduced after the repairs. Separate picker probes covered the other four open findings. The severity estimates reflect the consequences visible in controlled reproductions and the affected code paths.

- **1,640 selected tests** across 16 packages and **50 integration tests** passed. The count includes 47 new regression tests. I checked the links above against passing test names. One deliberate checkpoint stall crossed the 15-second warning threshold and passed in 16.5 seconds.
- I reviewed four snapshot changes covering a nested insertion point, a template edit path, the requested CLI tab after startup and the floating pane frame.
- The build, formatting, lint, IPC generation, plugin schema and Git whitespace checks passed.
- These were targeted Linux checks. Full suites, other operating systems, real remote and sandbox launches, browser, desktop and Docker acceptance tests were outside the verification run. SSH and Bubblewrap coverage here concerns parsing, routing and saved metadata.

## Compatibility

Use a matching rebuilt client and server for the new behavior. A targeted in-place plugin request uses a separate protobuf action so an older receiver cannot interpret it as an instruction to replace the caller. Older peers may lack targeted key translation or explicit-directory shell handling. I checked the existing legacy wire tests and the protocol v1 plugin schema. I did not try the new actions with a client and server built from different revisions. Rust callers constructing actions directly may need to supply `NewInPlacePluginPane.pane_id_to_replace`, `WriteToPaneId.key_with_modifier` and `RunCommandAction.use_default_shell`.

Configuration errors now surface earlier. Use unquoted booleans such as `start_suspended true`, give each launch option once, and put SSH or Bubblewrap targets on layout panes such as `pane command="job" ssh="lab"`. The `Run` binding cannot apply those targets.

<details>
<summary>Reproduce the combined test selection from the repository root</summary>

```sh
cargo x build
cargo x format --check
cargo x lint
cargo x proto --check
cargo x plugin-schema --check

cargo x test -p yinz-config -p yinz-ipc -p yinz-session -p yinz-bus \
  -p yinz-pty -p yinz-cli -p yinz-routing -p yinz-screen -p yinz-server \
  -p yinz-types -p yinz-plugin-host -p yinz-plugin-protocol -p yinz-client -p yinz-tab \
  -p yinz-panes -p yinz \
  -E 'test(layout_test) | test(layout_cwd_tests) | test(plugin_tests::loading::) |
      test(layout_api::) | test(ssh_target) | test(targets_are) | test(initial_commands) |
      test(pane_target) | test(plugin_aliases) | test(suspended) | test(default_tab_template) |
      test(explicit_default_shell) | test(ipc::tests::roundtrip_tests) |
      test(malformed_in_place_target) | test(agent_tab) | test(layout_spawn_failure) |
      test(missing_targets) | test(placement_failure) | test(migration::) | test(discarded_layout) |
      test(delivery_tests) | test(legacy_target) | test(bubblewrap_decode) | test(retired_targets) |
      test(path_resolution) | test(test_send_keys) | test(initial_pane) | test(keybinds) |
      test(layout_problems) | test(session_serialization) | test(editor_pane) |
      test(editor_invocation) | test(layout_edit) | test(editor_commands) | test(new_tab) |
      test(override_layout) | test(pane_creation) | test(launch_flags) | test(layout_actions) |
      test(template_edit) | test(pane_arguments) | test(native_startup_tabs) | test(update_layout) |
      test(ssh_layout) | test(plugin_launch) | test(placement) | test(implicit_) |
      test(session_layout_metadata) | test(send_keys) | test(an_explicit_plugin_target) |
      test(in_place_plugin) | test(legacy_wire_tests::) | test(postcard::wire::events::actions) |
      test(direct_and_action) | test(key_metadata) | test(encode_metadata) |
      test(command_validation) | test(editor_line_numbers) | test(kitty_keyboard_protocol) |
      test(write_key_to_pane) | test(default_shell) | test(ssh_swap_steps) |
      test(saved_ssh_templates) | test(new_pane) | test(pane_tabs_cwd) | test(cancelled_layout) |
      test(pending_tab) | test(paneless_plugins) | test(pane_tab_layouts) | test(break_panes) |
      test(tab_groups) | test(legacy_wire_tags) | test(working_directory) |
      test(session_recovery_commands) | test(session_picker) | test(sessions_tests) |
      test(command_session) | test(unresponsive) | test(just_a_directory) | test(invalid_layout) |
      test(ssh_commands_survive) | test(plugin_aliases_keep) | test(remote_action_paths) |
      test(remote_plugin_locations) | test(remote_switch_session) | test(warp) | test(adoption) |
      test(adopted) | test(pending_group) | test(transfer) | test(migration) |
      test(layout_override) | test(a_failing_layout) | test(session_update_real) |
      test(cancelled_tab)' -j 4

cargo x integration-test \
  -E 'test(extended_function_keys_cross_ipc) | test(send_keys_translates) | test(in_place_pane) |
      test(in_place_replacement) | test(layout_spawn_failure) | test(every_key_sent) |
      test(a_blocking_new_tab) | test(a_blocking_layout) | test(a_layout_of_several_tabs) |
      test(new_tab_no_focus) | test(new_pane_no_focus) | test(override_layout) |
      test(in_place_plugin) | test(new_pane_with_just_a_directory) | test(list_panes_json_reports) |
      test(manifest_build_session_in_place) | test(a_blocking_command) |
      test(send_command_through_the_cli) | test(a_new_tabs_initial_command) |
      test(saves_the_layout) | test(agent_gone_from_a_clean_session) | test(a_layout_dump) |
      test(terminal_and_plugin) | test(new_pane_without_no_focus) | test(held_command) |
      test(tab_groups_follow) | test(adoption_failure) | test(failed_tab_warps) |
      test(panes_warps_whole) | test(whole_tab_warp) | test(a_tab_warp_leaves) |
      test(stacked_pane_list_warps) | test(warps_to_the_floating_layer) | test(palette_all_tabs) |
      test(palette_pulls_one_tab) | test(rollbacks_after) | test(tab_and_failed_adoption) |
      test(semantic_warp_preserves) | test(an_individual_warp_to_a_new_tab) |
      test(adopted_local_and_remote_panes) | test(a_whole_tab_and_leaves)' -j 4
```

</details>
