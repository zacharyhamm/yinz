#![forbid(unsafe_code)]
#![cfg(unix)]

use yinz_integration_tests::{
    harness::{fill_pane_past_viewport, LAST_SCROLL_LINE},
    keys, split_right_and_wait_for_prompt, start_yinz, GridSnapshot,
};

fn tab_line_shows_scroll(grid_snapshot: &GridSnapshot) -> bool {
    grid_snapshot
        .project_bar_line()
        .is_some_and(|tab_bar| tab_bar.contains("SCROLL"))
}

#[test]
fn single_pane_scroll_shows_on_the_tab_line() {
    let mut yinz = start_yinz();
    fill_pane_past_viewport(&yinz);

    yinz.send_stdin(&keys::ctrl('s'));
    yinz.send_stdin(&keys::ctrl('b'));

    let grid_snapshot = yinz.wait_until(
        "scroll indicator appears on the tab line",
        |grid_snapshot| {
            tab_line_shows_scroll(grid_snapshot) && !grid_snapshot.contains(LAST_SCROLL_LINE)
        },
    );
    assert!(
        !grid_snapshot
            .project_bar_line()
            .unwrap()
            .contains("SCROLL:"),
        "the single-pane tab-line indicator uses the colon-free format:\n{}",
        grid_snapshot.text
    );

    yinz.send_stdin(&keys::ENTER);
    yinz.wait_until("back in the base mode after scrolling", |grid_snapshot| {
        grid_snapshot.status_bar_appears()
    });
    split_right_and_wait_for_prompt(&yinz);

    yinz.wait_until(
        "tab-line scroll indicator clears once a second pane exists",
        |grid_snapshot| !tab_line_shows_scroll(grid_snapshot),
    );

    yinz.quit();
}
