//! What `Grid::serialize` saves does not depend on how far a pane is scrolled back.
use super::*;

const SCROLLBACK: [Option<usize>; 4] = [None, Some(0), Some(3), Some(100)];

fn saved(grid: &Grid) -> [String; 4] {
    SCROLLBACK.map(|lines| grid.serialize(lines).unwrap())
}

#[test]
fn a_scrolled_pane_is_saved_like_one_at_the_bottom() {
    let numbered: Vec<_> = (0..30).map(|line| format!("line {line}")).collect();
    // Each long line takes two rows. They begin on the first row of the screen and in the middle
    // of it, and also end up within the last three lines of scrollback.
    let wrapped: Vec<_> = (0..30)
        .map(|line| match line % 4 {
            3 => format!("line {line} is a long one"),
            _ => format!("line {line}"),
        })
        .collect();
    for content in [numbered, wrapped] {
        let mut grid = create_grid_with_size_and_raw(5, 12, content.join("\r\n").as_bytes());
        let at_bottom = saved(&grid);
        assert!(at_bottom[0].contains("line 29") && !at_bottom[0].contains("line 20"));
        for up in 1..=40 {
            grid.move_viewport_up(1);
            assert_eq!(saved(&grid), at_bottom, "{up} up");
        }
        grid.reset_viewport();
        assert_eq!(saved(&grid), at_bottom);
    }
}

#[test]
fn a_scrolled_pane_keeps_a_wrapped_line_that_ends_on_the_screen() {
    // The screen begins in the middle of the long line.
    let content = "one\r\ntwo\r\nbegin aaaa bbbb cccc dddd\r\nlast";
    let mut grid = create_grid_with_size_and_raw(3, 10, content.as_bytes());
    assert!(!grid.serialize(None).unwrap().contains("begin"));
    grid.move_viewport_up(2);
    let screen = grid.serialize(None).unwrap();
    assert!(
        screen.contains("dddd") && screen.contains("last"),
        "{screen:?}"
    );
    assert!(!screen.contains("two"), "{screen:?}");
}
