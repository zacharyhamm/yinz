//! A tab that has only its bars and floating panes is saved with a marked `children` node in the area
//! that the bars leave free. Reading it back must put each bar where it was, and start no pane in
//! that area.

use super::*;
use crate::warped_tab::layout_for_warped_tab;
use yinz_types::pane_size::Size;

const SAVED_SIZE: Size = Size {
    cols: 120,
    rows: 40,
};
const BAR: &str = r#"borderless=true { plugin location="yinz:status-bar"; }"#;

fn tab(panes: &str) -> TiledPaneLayout {
    let layout = format!("layout {{\ntab {{\n{panes}\n}}\n}}");
    read(&layout)
}

fn read(layout: &str) -> TiledPaneLayout {
    let layout = yinz_config::kdl::layout::from_kdl(layout, None, None, None)
        .unwrap_or_else(|error| panic!("{layout}: {error}"));
    let [(_, tiled, _)] = &layout.tabs[..] else {
        panic!("one tab");
    };
    tiled.clone()
}

fn positions(layout: &TiledPaneLayout, size: Size) -> Vec<(TiledPaneLayout, PaneGeom)> {
    let mut space = PaneGeom::default();
    space.cols.set_inner(size.cols);
    space.rows.set_inner(size.rows);
    layout
        .position_panes_in_space(&space, None, false, false)
        .unwrap()
}

/// Column, row, columns and rows of each bar, and the ones of the pane between them.
fn bars_and_content(layout: &TiledPaneLayout, size: Size) -> (Vec<Viewport>, Option<Viewport>) {
    let (bars, content): (Vec<_>, Vec<_>) = positions(layout, size)
        .into_iter()
        .partition(|(pane, _)| matches!(pane.run, Some(Run::Plugin(_))));
    let mut bars: Vec<Viewport> = bars.into_iter().map(|(_, geom)| geom.into()).collect();
    bars.sort_by_key(|bar| (bar.y, bar.x));
    let content = content.into_iter().map(|(_, geom)| geom.into()).next();
    (bars, content)
}

/// The bars of `full`, as they are saved once its only content pane is gone.
fn bars_of(full: &TiledPaneLayout) -> (Vec<PaneLayoutManifest>, Viewport) {
    let mut area = None;
    let mut bars = vec![];
    for (pane, geom) in positions(full, SAVED_SIZE) {
        if matches!(pane.run, Some(Run::Plugin(_))) {
            bars.push(PaneLayoutManifest {
                geom,
                run: pane.run,
                is_borderless: true,
                ..Default::default()
            });
        } else {
            area = Some(geom.into());
        }
    }
    (bars, area.unwrap())
}

fn save(tiled_panes: Vec<PaneLayoutManifest>, free_area: Viewport) -> String {
    let tab = TabLayoutManifest {
        tiled_panes,
        free_area: Some(free_area),
        ..Default::default()
    };
    let (saved, _) = serialize_session_layout(GlobalLayoutManifest {
        tabs: vec![("Tab #1".to_owned(), tab)],
        ..Default::default()
    })
    .unwrap();
    saved
}

fn starts_only_plugins(layout: &TiledPaneLayout) -> bool {
    layout
        .extract_run_instructions()
        .iter()
        .all(|run| matches!(run, Some(Run::Plugin(_))))
}

#[test]
fn bars_come_back_around_the_area_they_left_free() {
    let layouts = [
        format!("pane\npane size=1 {BAR}"),
        format!("pane size=2 {BAR}\npane"),
        format!("pane size=1 {BAR}\npane\npane size=1 {BAR}"),
        format!("pane size=1 {BAR}\npane size=2 {BAR}\npane\npane size=1 {BAR}"),
        format!(r#"pane split_direction="vertical" {{ pane; pane size=30 {BAR}; }}"#),
        format!(
            r#"pane size=2 {BAR}
               pane split_direction="vertical" {{ pane size=20 {BAR}; pane; }}
               pane size=1 {BAR}"#
        ),
        format!(
            r#"pane split_direction="vertical" {{ pane size="20%" {BAR}; pane; pane size=10 {BAR}; }}
               pane size=2 {BAR}"#
        ),
        format!(r#"pane split_direction="vertical" {{ pane size="60%" {BAR}; pane; }}"#),
        format!(
            r#"pane split_direction="vertical" {{
                   pane size=25 {BAR}
                   pane {{ pane; pane size=1 {BAR}; }}
               }}"#
        ),
    ];
    for layout in &layouts {
        let full = tab(layout);
        let (bars, area) = bars_of(&full);

        let saved = save(bars.clone(), area);
        let warped = layout_for_warped_tab(&bars, &[], Some(area), SAVED_SIZE).unwrap();
        assert_eq!(warped.all_tiled_order.len(), bars.len(), "{layout}");
        for (restored, saved) in [
            (read(&saved), saved),
            (warped.tiled_layout.clone(), format!("{:?}", warped)),
        ] {
            assert!(starts_only_plugins(&restored), "{saved}");
            for (cols, rows) in [(120, 40), (200, 60), (90, 30)] {
                let size = Size { cols, rows };
                assert_eq!(
                    bars_and_content(&restored, size),
                    (bars_and_content(&full, size).0, None),
                    "{layout} on {cols}x{rows}, saved as {saved}"
                );
            }
        }
    }
}

/// The first new pane takes the free area, whichever layout it is placed with.
#[test]
fn a_pane_added_to_a_saved_layout_of_bars_takes_the_free_area() {
    let full = tab(&format!("pane size=1 {BAR}\npane\npane size=1 {BAR}"));
    let (bars, area) = bars_of(&full);
    let mut restored = read(&save(bars, area));
    assert!(restored.insert_children_layout(&mut TiledPaneLayout::default()));
    assert_eq!(
        bars_and_content(&restored, SAVED_SIZE),
        bars_and_content(&full, SAVED_SIZE)
    );
}

/// Bars that do not reach across the display leave an area that no layout describes exactly.
#[test]
fn an_approximated_layout_of_bars_keeps_an_area_free() {
    let full = tab(&format!(
        r#"pane split_direction="vertical" {{ pane size="60%" {BAR}; pane; }}"#
    ));
    let (mut bars, area) = bars_of(&full);
    bars[0].geom.rows.set_inner(SAVED_SIZE.rows / 2);
    let restored = read(&save(bars, area));
    assert!(starts_only_plugins(&restored));
    let (bars, _) = bars_and_content(&restored, SAVED_SIZE);
    assert_eq!((bars[0].x, bars[0].cols), (0, 72));
}
