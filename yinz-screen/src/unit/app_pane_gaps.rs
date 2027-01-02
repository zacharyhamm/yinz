use super::*;

fn slot(x: usize, y: usize, cols: usize, rows: usize) -> Slot {
    let size = |inner: usize, whole: f64| {
        let mut size = Dimension::percent(inner as f64 * 100.0 / whole);
        size.set_inner(inner);
        size
    };
    Slot {
        geom: PaneGeom {
            x,
            y,
            cols: size(cols, 100.0),
            rows: size(rows, 40.0),
            ..Default::default()
        },
        leaves: false,
        is_bar: false,
    }
}

fn app(slot: Slot) -> Slot {
    Slot {
        leaves: true,
        ..slot
    }
}

fn bar(y: usize) -> Slot {
    let mut bar = slot(0, y, 100, 1);
    bar.geom.rows = Dimension::fixed(1);
    bar.is_bar = true;
    bar
}

fn in_stack(stack: usize, mut slot: Slot) -> Slot {
    slot.geom.stacked = Some(stack);
    if slot.geom.rows.as_usize() == 1 {
        slot.geom.rows = Dimension::fixed(1);
    }
    slot
}

/// x, y, columns and rows of the panes that stay.
fn rects(slots: &[Slot]) -> Vec<[usize; 4]> {
    slots
        .iter()
        .filter(|slot| !slot.leaves)
        .map(|slot| {
            let geom = &slot.geom;
            [geom.x, geom.y, geom.cols.as_usize(), geom.rows.as_usize()]
        })
        .collect()
}

#[test]
fn app_pane_space_goes_to_the_panes_beside_it() {
    // One of three columns.
    let mut columns = [
        slot(0, 0, 40, 40),
        app(slot(40, 0, 20, 40)),
        slot(60, 0, 40, 40),
    ];
    assert_eq!(close_gaps(&mut columns), None);
    assert_eq!(rects(&columns), [[0, 0, 60, 40], [60, 0, 40, 40]]);
    assert_eq!(columns[0].geom.cols.as_percent(), Some(60.0));

    // The first column, beside two panes that line up with it together.
    let mut split = [
        app(slot(0, 0, 50, 40)),
        slot(50, 0, 50, 10),
        slot(50, 10, 50, 30),
    ];
    assert_eq!(close_gaps(&mut split), None);
    assert_eq!(rects(&split), [[0, 0, 100, 10], [0, 10, 100, 30]]);

    // Half of a column, which only its other half lines up with.
    let mut half = [
        slot(0, 0, 50, 40),
        slot(50, 0, 50, 20),
        app(slot(50, 20, 50, 20)),
    ];
    assert_eq!(close_gaps(&mut half), None);
    assert_eq!(rects(&half), [[0, 0, 50, 40], [50, 0, 50, 40]]);

    // Two apps, where one of them can only pass its space on.
    let mut both = [
        slot(0, 0, 50, 40),
        app(slot(50, 0, 50, 20)),
        app(slot(50, 20, 50, 20)),
    ];
    assert_eq!(close_gaps(&mut both), None);
    assert_eq!(rects(&both), [[0, 0, 100, 40]]);
}

#[test]
fn app_pane_space_never_goes_to_a_bar() {
    let mut beside = [
        bar(0),
        app(slot(0, 1, 50, 38)),
        slot(50, 1, 50, 38),
        bar(39),
    ];
    assert_eq!(close_gaps(&mut beside), None);
    assert_eq!(
        rects(&beside),
        [[0, 0, 100, 1], [0, 1, 100, 38], [0, 39, 100, 1]]
    );
    let mut alone = [bar(0), app(slot(0, 1, 100, 38)), bar(39)];
    assert_eq!(
        close_gaps(&mut alone),
        Some(Viewport {
            x: 0,
            y: 1,
            cols: 100,
            rows: 38
        })
    );
    assert_eq!(rects(&alone), [[0, 0, 100, 1], [0, 39, 100, 1]]);
}

#[test]
fn app_pane_space_stays_in_its_stack() {
    let open = |y, rows| in_stack(3, slot(50, y, 50, rows));
    // The open pane leaves, and the one under it opens.
    let mut stack = [
        slot(0, 0, 50, 40),
        open(0, 1),
        app(open(1, 38)),
        open(39, 1),
    ];
    assert_eq!(close_gaps(&mut stack), None);
    assert_eq!(
        rects(&stack),
        [[0, 0, 50, 40], [50, 0, 50, 1], [50, 1, 50, 39]]
    );
    assert!(stack[3].geom.rows.is_percent());

    // A closed one leaves.
    let mut closed = [open(0, 1), app(open(1, 1)), open(2, 38)];
    assert_eq!(close_gaps(&mut closed), None);
    assert_eq!(rects(&closed), [[50, 0, 50, 1], [50, 1, 50, 39]]);

    // A single pane is no stack.
    let mut pair = [open(0, 39), app(open(39, 1))];
    assert_eq!(close_gaps(&mut pair), None);
    assert_eq!(rects(&pair), [[50, 0, 50, 40]]);
    assert_eq!(pair[0].geom.stacked, None);

    // The whole stack leaves.
    let mut whole = [slot(0, 0, 50, 40), app(open(0, 1)), app(open(1, 39))];
    assert_eq!(close_gaps(&mut whole), None);
    assert_eq!(rects(&whole), [[0, 0, 100, 40]]);
}
