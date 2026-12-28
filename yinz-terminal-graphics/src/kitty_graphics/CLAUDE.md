# Kitty graphics conformance

Write tests against Kitty's `graphics-protocol.rst` and quote the rule
being tested. Read the documented judgment calls in [mod.rs](mod.rs)
before changing ambiguous behavior. Animation stores and composes real
frames, but the client must advance them.

Select affected tests at the relevant levels.

- Protocol, store and placements in `yinz-terminal-graphics/src/kitty_graphics/unit/`.
- Grid and host output in `yinz-terminal/src/panes/unit/grid_tests/kitty_*.rs`
  and `yinz-terminal/src/output/unit/output_kitty_spec_tests.rs`.
- Whole app in `yinz-integration-tests/tests/kitty_graphics*.rs`.

Keep the shared builders and reply grammar in [test_support.rs](test_support.rs).
Whole-app tests need them outside `cfg(test)`. Use `panes::kitty_test_support`
for Grid helpers and `yinz-integration-tests/src/kitty_protocol.rs` for
whole-app tests. Avoid incidental `panes::test_support` re-exports.

## Plugin panes

Keep `KittyApcInterceptor` before the vte parser in both terminal and
plugin panes. Otherwise vte drops APC strings. Plugins have no PTY to
receive replies, so use `q=2`.

Plugin frames clear the viewport and scrollback. Use Unicode placeholders
for placement and preserve `placeholder_uids` across rebuilds to avoid
retransmission. Each client has its own grid and image IDs. Transmit to
each separately. See `yinz-tile/src/ui_components/image.rs` and the shared
diacritics in `yinz_core::kitty_placeholders`.
