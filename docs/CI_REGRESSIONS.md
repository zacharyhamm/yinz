# Checking historical regressions

Use `cargo x ci regressions` to check that the tests in
[the inventory](../.config/regressions.toml) still run in the merge gate.
Add `--run` to run that selection. It includes real processes, sockets,
Git, Node.js and whole-app tests. See [the build instructions](../AGENTS.md)
for prerequisites and test selection during development.

## What fails CI

- The merge gate checks that the checked-in IPC bindings match their schemas.
  Run `cargo x proto` after editing a schema. Checking and testing leave stale
  bindings visible until someone regenerates them.
- Compile-time assertions limit inline IPC message sizes to 1,536 bytes
  for client requests and 2,048 bytes for server replies. These budgets
  leave room above the measured 64-bit Linux sizes of 1,288 and 1,648
  bytes. Large, infrequent payloads can use indirection without making
  every keystroke or queued control message larger.
- Recursive action decoding can keep a value on the stack at each level.
  A compile-time limit of 1,024 bytes per `Action` complements the plugin
  tests with 70 nested wrappers. Increasing a fixture thread's stack
  cannot bypass the size check.
- Both `ci check` and `ci regressions --run` disable snapshot updates and
  force-pass settings inherited from the shell. They redirect pending snapshot
  cleanup to the private test directory and leave Cargo Insta's reference and
  warning files alone. Use a selected `cargo x test`
  or `cargo x integration-test` run to update a snapshot and review its diff.
- The merge gate and regression runner honor nextest
  retry counts but fail any test that passes only on retry. Local development
  runs retain your configured flaky-result policy.
- The gate lists compiled tests with the same features, packages and nextest
  profiles used to run them. A missing, ambiguous, ignored or filtered test
  fails the inventory check. On Linux, a literal test name in a nextest
  scheduling rule must match the package and binary constraints of its own
  alternative in the corresponding suite. Combine `test`, `package`, `binary`
  and `binary_id` predicates with `&`, `|`, `+` and parentheses in overrides
  containing exact names. Use separate overrides when scheduling
  the same exact test name in different binaries. Repeating an exact name
  within one override fails the check. On Linux the inventory also checks
  the first matching timeout, thread reservation or test group for
  deadline-sensitive fixtures. Keep the timeout above the worker deadline
  plus its cleanup period. See [the scheduling checks](../xtask/src/regressions/budgets.rs).
- `cargo x lint` checks workspace lint inheritance and rejects standalone
  `matches!(...);` statements that discard a predicate instead of asserting it.
  Cargo rejects unused dependencies and Clippy rejects discarded
  `Result::ok()` calls and ignored tests with no reason. The workspace
  also denies `todo!` and `unimplemented!` placeholders.
- Clippy rejects unsafe code that no item allows and blocks without a `SAFETY`
  comment. See [unsafe code](UNSAFE.md), which also describes the separate Miri run.
- Clippy runs with all workspace features, then separately on the Yinz
  binary without default features. This catches code that only works with
  native terminal support enabled, including imports hidden by dev-dependencies.
- The lint pass rejects direct fixed sleeps in registered Rust tests,
  including a sleep as the first statement of a spawned thread. Wait for
  an observable result instead. Polling loops, other callbacks and
  fixture helpers are outside this check. In integration tests, use
  `default_timeout()` when a channel receive or async wait must succeed.
  The lint rejects literal durations on those waits and leaves explicit
  probes for timeouts alone. In Rust tests, a direct `assert!` on the upper
  bound of `elapsed()` needs a named budget for limits of a second or less.
  Prefer observing the operation when elapsed time is incidental. Plugin
  executor submissions and terminal write readiness use `#[must_use]` so
  callers handle rejection and timeouts.
- Use `yinz_test_support::SyncedFixture` (the dev-only `synced-fixture`
  feature) for owned test directories with many synchronous writes. The
  type keeps database, checkpoint and update fixtures on the test runner's
  chosen storage, falling back to the ordinary temporary directory when
  the host cannot supply faster storage.
- The CLI, config, layout types, key codec, runtime, session, IPC, routing,
  server, server OS, process, PTY, screen, tab, pane and terminal crates
  and the bus writer and sender modules deny `clippy::unwrap_used` in
  production code. The CLI, KDL parser and key codec deny potentially
  truncating and sign-losing casts. Use checked conversions for user input.
  The graphics crate confines the scalar Base64 codec to its conformance
  tests. This keeps the slower reference encoder out of image transfers.
  `Keybinds` denies `clippy::or_fun_call` to avoid allocating an unused
  fallback action on every keypress.
- `cargo x ci packages` checks each workspace member separately with
  `--locked`. It checks the default build first, then all targets. Both
  sibling packages and dev-dependencies can enable features that would
  otherwise be missing from the build. The merge gate also checks the
  resolved binary for test-only features enabled through defaults or other
  features. The same package command checks the standalone SDK consumer
  with its separate lockfile and builds the UI and Markdown examples
  with their features enabled one at a time.

## Local checks

Run CI locally. GitHub Actions only [builds and publishes releases](../.github/workflows/release.yml)
on version tags and [runs Miri](../.github/workflows/miri.yml) weekly.
Run platform-specific checks on the relevant host, including
the isolated pasteboard tests on macOS and
`cargo check --locked --target i686-unknown-linux-gnu -p yinz-terminal --all-targets`
for 32-bit Linux. Run the SDK fixture separately from the
[Firefox tests](PLUGIN_TESTING.md#builtin-web-app) to keep test plugins out
of the production binary.

`cargo x ci check` runs two tool phases. Install Python 3.12 as `python3` and
`python3.12` and Deno 2.9 or newer as `deno` on `PATH`. Missing or outdated
tools fail the affected phases. The gate reports each result and continues.

- **Python** runs `python3 -B -m scripts.check_tool_tests python` from the
  repository root. Each `scripts/**/unit/test_*.py` file and
  `src/unit/native_terminal/test_forward.py` runs in a separate process.
  The runner reports missing and failing suites together. The signed-in
  Swamp smoke test stays separate.
- **Deno** runs the [extension tasks](../extensions/deno.json) `check`,
  `lint`, `fmt` and `test` from `extensions/`. Python validates the fresh
  JUnit report in a temporary directory.

All commands must succeed. The [tool test runner](../scripts/check_tool_tests.py)
requires exactly one passing result per Python or Deno entry in
[the index](ci-history.toml). Missing, skipped or duplicate results fail the
phase. Update the index if a test changes its name or moves to another file.

The legacy bootstrap tests require Linux x86_64, Git 2.43.0 and the checkout
history for the pre-bootstrap helper. The bootstrap rejects newer Git versions
before running reference-transaction hooks. The tests check the device covered
by the durability barrier and require no particular filesystem type.

For local compatibility tests, `cargo x ci previous-release --release`
copies the production executable built by `cargo x build --release -- --locked`
before Cargo builds the tests. Run that build first, including before a rerun,
since Cargo can replace the release executable with a test build. For the SSH case use
`cargo x ci previous-release --remote` after preparing the remote fixture.
These checks use authenticated `gh` to fetch the release. They verify the
download and clear GitHub tokens before invoking the fixture.

## Adding or moving a check

1. Reproduce the failure with the narrowest test that reaches the affected
   boundary. For an invariant shared across callers, prefer a type, a lint
   or a property test over a list of examples. Keep a failing example for
   protocol compatibility and for production failures hidden by mocks.
2. Run the selected check with the defect present, then again with the fix.
   Check the reason for the failure. A broken build, a missing fixture or a
   timeout can easily be mistaken for a successful reproduction.
3. Add a case to the inventory for a regression test that belongs in the
   merge gate. Use a short descriptive key and the unique test name. Add
   enclosing module names, then the nextest binary ID, only as needed.
   Tests compiled exclusively on Linux go in `[linux]`. Put a check that
   needs a separate fixture in the corresponding local test suite instead.
4. Run `cargo x ci regressions`. Moving a uniquely named test between modules
   or packages preserves its entry. When replacing one, verify the new check
   against the original failure before updating the name. Multiple entries
   can select one test. It runs once per invocation.

The merge gate runs the inventory check before its ordinary suites. It
reports failures from each phase even if an earlier phase failed. The
filtered run is for reproducing the selected coverage.
It does not replace the full merge check.

## Historical audit

The baseline is `b2afd1e3d`. The review covered all 7,347 reachable commits,
including the 3,316 reachable from the upstream tip `5254e4fc1`. The sources
were Git history, patches, surviving tests and local project reports. No
GitHub issue list is needed. Numeric case prefixes refer to local reports.
`git-<commit>` refers to a fix commit. A `gate-` case protects the harness
or a shared invariant.

The unit of measurement is a fix commit. Related follow-ups can describe
one incident and a single commit can fix several symptoms. A commit gets at
most one credit. The product denominator includes performance fixes.
Build or test infrastructure failures, retired implementations, and work
such as features, documentation and merges are recorded separately.
The split is a judgment from the change and its context.

The [historical index](ci-history.toml) groups short commit IDs by origin,
classification and evidence. A build-tool test verifies that each detected
case still has a registered or external check. The Rust checks run without
Git history.

| Measure | Yinz | Upstream | Combined |
| --- | ---: | ---: | ---: |
| Product fixes | 1,723 | 727 | 2,450 |
| Detected | 1,723 | 658 | 2,381 |
| Share | 100.00% | 90.51% | 97.18% |
| Hunk | 316 | 13 | 329 |
| Segment | 513 | 52 | 565 |
| Fault | 837 | 549 | 1,386 |
| Baseline | 0 | 2 | 2 |
| Other checks | 57 | 42 | 99 |
| No demonstrated detection | 0 | 69 | 69 |
| Build fixes | 45 | 68 | 113 |
| CI and test fixes | 411 | 32 | 443 |
| Build and CI detections | 327 | 61 | 388 |
| Of those, isolated warning examples | 5 | 28 | 33 |
| All active fixes | 2,179 | 827 | 3,006 |
| All detections | 2,050 | 719 | 2,769 |
| Share of all active fixes | 94.08% | 86.94% | 92.12% |
| Detections excluding isolated examples | 2,045 | 691 | 2,736 |
| Share excluding isolated examples | 93.85% | 83.56% | 91.02% |
| Retired code | 380 | 174 | 554 |
| Other commits | 1,472 | 2,315 | 3,787 |

The inventory also covers tests associated with 255 build and CI fixes.
The broader rate above counts a build or CI fix only when a check has
actually caught the corresponding problem. Scheduling a once-flaky test
does not demonstrate that the race will recur or that a new check will
catch it. All rates include existing checks along with those added here.

### Interpreting a result

The index test checks the size and membership of the audited cohort and
requires that at least 90% of the active fixes retain a check even when
isolated warning examples are excluded. The history stays fixed when a
new regression test is added to the inventory. Revisit the cohort counts
when auditing a new baseline.

The build and CI total includes isolated Rust examples of past compiler
and Clippy warnings where code has moved or gone away. Each example had to
trigger the expected diagnostic on the offending line and compile cleanly
with the correction.

The audit asked whether a current check detects a recurrence. It did not
try to build seven thousand versions with their original toolchains.
The checks include tests that already existed and tests added during the
audit. A check that merely appeared relevant gets no detection credit.

- **Hunk** reverses one or more production changes from the patch.
- **Segment** restores a smaller part of a change, adapted where the code moved.
- **Fault** recreates a failure mode, for example dropping a delivery,
  changing a boundary comparison or ignoring a saved setting.
- **Baseline** reproduces a defect on the audited checkout before repair.
- **Other checks** include compiler and lint diagnostics, browser scenarios,
  script tests and SDK fixtures.

The negative runs used isolated source copies. In the large replay batches each test
selected one edit and recorded that it reached it. Smaller runs also
grouped independent edits and checked the failure at each assertion.
Where a second guard now prevents the same failure, a representative
fault can involve more than one change. Each check had to pass on
unmodified code. The audit uses the observed failure mode as evidence. This estimates detection of similar failures today. It cannot
establish that a historical CI run would have caught the whole patch, that
two related fixes are independent, or that a timing or memory regression
has the same cost on today's machine. In particular, a test of bounded work
does not measure a throughput target.

### Examples to reproduce

| Fix | Change to try in a disposable checkout | Expected failure |
| --- | --- | --- |
| `42b66644a` | Measure every earlier row again for each annotation during terminal reflow | `wrapping_a_long_annotated_line_does_not_rescan_the_text_for_each_marker` exceeds its work limit |
| `c9e3ada4d` | Undo the handling of backward clock steps in native remote recovery | `quic_contact_counts_sleep_after_a_backward_clock_step` loses elapsed sleep |
| `44d690ab9` | Give the reopen and paste wakes the same reserved ID | The constant assertion in `yinz-native-terminal/src/window.rs` fails |
| `8a35d678e` | Unwrap the missing active pane in `focus_last_pane` | `cargo x lint` reports `clippy::unwrap_used` |
| `3aef436a6` | Return the reported terminal size even when one dimension is zero | `get_terminal_size_fallback_values` rejects the invalid size |
| `d121c780b` | Drop the distinction between absent and explicitly empty swap layouts in IPC | `new_tabs_preserve_explicit_swap_layouts_through_ipc` observes the wrong layout |

CI uses the current checks directly. It needs neither the fault injection
machinery nor access to old commits to select these Rust tests.
