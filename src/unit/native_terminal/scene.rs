//! The native scene from a real session: the headless capture records every production frame,
//! a live `TerminalState` applies them with the agreement the capture negotiated, and the test
//! drives pane and overlay transitions through `yinz action` while the capture runs.
use super::*;
use yinz_native_terminal::render::scene::{images_of, ImageKey, ImageQuad};
use yinz_native_terminal::text::font::CellMetrics;
use yinz_types::render_negotiation as caps;
use yinz_types::structured_render::{PaneRect, PANE_FLOATING, PANE_POPUP, PANE_UNDER_FLOATING};

const SESSION: &str = "native-scene";
const LEFT: &str = "scene-left";
const RIGHT: &str = "scene-right";
const FLOAT: &str = "scene-float";
const TOAST: &str = "scene-toast";

/// Every frame the capture wrote, applied to a viewer in live mode: frames must arrive in
/// sequence, start with a full repaint, and carry only negotiated sections.
struct LiveRecording {
    state: Option<TerminalState>,
    frames: usize,
    applied_bytes: usize,
    /// The consumer's cell size: the session's reported cell, so Sixel slices the server
    /// cuts by rows land where a fresh full repaint puts them.
    cell: Option<(u32, u32)>,
}

impl LiveRecording {
    fn new() -> Self {
        LiveRecording {
            state: None,
            frames: 0,
            applied_bytes: 0,
            cell: None,
        }
    }

    /// A recording whose consumer draws images in cells of the session's reported size.
    fn with_cell(width: u32, height: u32) -> Self {
        LiveRecording {
            cell: Some((width, height)),
            ..Self::new()
        }
    }

    fn read(&mut self, path: &Path) {
        let Ok(bytes) = fs::read(path) else { return };
        let mut rest = &bytes[self.applied_bytes..];
        while let Some(length) = rest.get(..4) {
            let length = u32::from_le_bytes(length.try_into().unwrap()) as usize;
            let Some(frame) = rest.get(4..4 + length) else {
                break;
            };
            let header = *decode(frame).unwrap().header();
            let state = self.state.get_or_insert_with(|| {
                let mut state = TerminalState::new(header.rows.into(), header.cols.into());
                // The headless capture offers `Offer::reader` without a shared media proof.
                let agreement = caps::Offer::reader(None).select(None).unwrap();
                state.negotiate(agreement, None);
                if let Some((width, height)) = self.cell {
                    state.set_cell_size(width, height);
                }
                state
            });
            if let Err(error) = state.apply_frame(frame) {
                panic!("the live viewer rejected frame {}: {error:?}", header.seq);
            }
            self.frames += 1;
            rest = &rest[4 + length..];
        }
        self.applied_bytes = bytes.len() - rest.len();
    }

    fn state(&self) -> Option<&TerminalState> {
        self.state.as_ref()
    }

    fn text(&self) -> String {
        let Some(state) = self.state() else {
            return String::new();
        };
        let size = state.size();
        (0..size.rows)
            .map(|row| {
                (0..size.cols)
                    .map(|col| state.screen().cell(row, col).character())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn column_of(&self, marker: &str) -> Option<usize> {
        self.text()
            .lines()
            .find_map(|line| line.find(marker).map(|byte| line[..byte].chars().count()))
    }

    fn panes(&self) -> Vec<PaneRect> {
        self.state()
            .map(|state| state.geometry().panes.clone())
            .unwrap_or_default()
    }

    fn tiled(&self) -> Vec<PaneRect> {
        self.panes()
            .into_iter()
            .filter(|rect| rect.flags & (PANE_FLOATING | PANE_POPUP) == 0)
            .collect()
    }

    fn floats(&self) -> Vec<PaneRect> {
        self.panes()
            .into_iter()
            .filter(|rect| rect.floating())
            .collect()
    }

    fn popups(&self) -> Vec<PaneRect> {
        self.panes()
            .into_iter()
            .filter(|rect| rect.popup())
            .collect()
    }

    /// The cursor is visible inside the focused pane's content: never stale after a change.
    fn cursor_in_focused_pane(&self) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let (row, col) = state.cursor_position();
        let focused: Vec<_> = self
            .panes()
            .into_iter()
            .filter(|rect| rect.focused() && !rect.popup())
            .collect();
        state.cursor_is_visible()
            && focused.len() == 1
            && focused[0].content_contains(col as u16, row as u16)
    }

    /// Floating rects and `PANE_UNDER_FLOATING` on every tiled rect come and go together.
    fn under_floating_matches_floats(&self) -> bool {
        let floats = !self.floats().is_empty();
        let tiled = self.tiled();
        !tiled.is_empty()
            && tiled
                .iter()
                .all(|rect| (rect.flags & PANE_UNDER_FLOATING != 0) == floats)
    }
}

fn scene_layout() -> String {
    let pane = |name: &str, marker: &str| {
        format!(
            r#"pane name="{name}" command="/bin/sh" {{ args "-c" "stty -echo; printf {marker}; exec /bin/sh"; }}"#
        )
    };
    format!(
        "layout {{\n    pane split_direction=\"vertical\" {{\n        {}\n        {}\n    }}\n    floating_panes {{\n        {}\n    }}\n}}\n",
        pane("left", LEFT),
        pane("right", RIGHT),
        pane("float", FLOAT),
    )
}

/// The terminal ids of the named tiled panes, from the session itself.
fn pane_id(fixture: &NativeFixture, title: &str) -> u32 {
    pane_id_in(fixture, SESSION, title)
}

fn pane_id_in(fixture: &NativeFixture, session: &str, title: &str) -> u32 {
    let output = fixture
        .command()
        .args(["--session", session, "action", "list-panes", "--json"])
        .output()
        .unwrap();
    let panes: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    panes
        .as_array()
        .unwrap()
        .iter()
        .find(|pane| pane["title"] == title && pane["is_plugin"] != true)
        .and_then(|pane| pane["id"].as_u64())
        .unwrap_or_else(|| panic!("no pane titled {title}: {panes}")) as u32
}

/// Wait for the recorded scene. The bound leaves the whole test inside nextest's kill, and a
/// timeout reports what the viewer last held.
fn wait(
    child: &mut Child,
    recording: &mut LiveRecording,
    path: &Path,
    what: &str,
    ready: impl Fn(&LiveRecording) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        recording.read(path);
        if ready(recording) {
            return;
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("native client exited with {status} before {what}");
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            let cursor = recording
                .state()
                .map(|state| (state.cursor_is_visible(), state.cursor_position()));
            panic!(
                "timed out waiting for {what} after {} frames\ncursor (visible, (row, col)) = {cursor:?}\npanes = {:#?}\n{}",
                recording.frames,
                recording.panes(),
                recording.text()
            );
        }
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

#[test]
fn native_scene_tracks_panes_overlays_and_cursor_across_transitions_and_reattach() {
    let fixture = NativeFixture::new();
    fs::write(&fixture.layout, scene_layout()).unwrap();
    fs::write(
        &fixture.config,
        // Classic stacks, whose collapsed members keep one-row titles on screen; the stack
        // list instead suppresses them, leaving no cells or rect to check.
        format!(
            "{}notification_timeout 1\nstacked_pane_list false\n",
            native_config(NATIVE_PADDING)
        ),
    )
    .unwrap();
    let path = fixture.fixture.path().join("scene.frames");
    let mut child = attach(&mut fixture.headless_terminal(SESSION, true, &path), &path);
    let mut recording = LiveRecording::new();
    wait(
        child.child(),
        &mut recording,
        &path,
        "both tiled markers",
        |r| {
            let text = r.text();
            text.contains(LEFT)
                && text.contains(RIGHT)
                && r.tiled().len() == 2
                && r.under_floating_matches_floats()
                && r.cursor_in_focused_pane()
        },
    );

    // Floating layer: whichever way it started, toggling flips rects, flags and cells together.
    for _ in 0..2 {
        let shown = !recording.floats().is_empty();
        fixture.action(SESSION, &["toggle-floating-panes"]);
        wait(
            child.child(),
            &mut recording,
            &path,
            if shown {
                "floating layer hidden"
            } else {
                "floating layer shown"
            },
            |r| {
                r.floats().is_empty() == shown
                    && r.under_floating_matches_floats()
                    && r.text().contains(FLOAT) != shown
                    && r.cursor_in_focused_pane()
            },
        );
    }
    if !recording.floats().is_empty() {
        fixture.action(SESSION, &["toggle-floating-panes"]);
        wait(child.child(), &mut recording, &path, "floats hidden", |r| {
            r.floats().is_empty() && !r.text().contains(FLOAT) && r.cursor_in_focused_pane()
        });
    }
    assert_eq!(recording.panes().len(), 2);

    // Fullscreen: one rect and one marker, then both again with nothing stale.
    fixture.action(SESSION, &["toggle-fullscreen"]);
    wait(child.child(), &mut recording, &path, "fullscreen", |r| {
        let text = r.text();
        r.panes().len() == 1
            && (text.contains(LEFT) != text.contains(RIGHT))
            && r.cursor_in_focused_pane()
    });
    fixture.action(SESSION, &["toggle-fullscreen"]);
    wait(
        child.child(),
        &mut recording,
        &path,
        "fullscreen off",
        |r| {
            let text = r.text();
            r.panes().len() == 2
                && text.contains(LEFT)
                && text.contains(RIGHT)
                && r.cursor_in_focused_pane()
        },
    );

    // Moving the focused pane swaps the markers' columns; each still appears once.
    let (left, right) = (
        recording.column_of(LEFT).unwrap(),
        recording.column_of(RIGHT).unwrap(),
    );
    fixture.action(SESSION, &["move-pane"]);
    wait(child.child(), &mut recording, &path, "panes swapped", |r| {
        r.column_of(LEFT) == Some(right)
            && r.column_of(RIGHT) == Some(left)
            && r.cursor_in_focused_pane()
    });
    let text = recording.text();
    assert_eq!(text.matches(LEFT).count(), 1, "{text}");
    assert_eq!(text.matches(RIGHT).count(), 1, "{text}");

    // Stacking collapses one member to a title row, which keeps its rect.
    let ids = [pane_id(&fixture, "left"), pane_id(&fixture, "right")];
    fixture.action(
        SESSION,
        &[
            "stack-panes",
            "--",
            &format!("terminal_{}", ids[0]),
            &format!("terminal_{}", ids[1]),
        ],
    );
    wait(
        child.child(),
        &mut recording,
        &path,
        "a collapsed title rect",
        |r| {
            let tiled = r.tiled();
            let text = r.text();
            tiled.len() == 2
                && tiled.iter().filter(|rect| rect.rows == 1).count() == 1
                && (text.contains(LEFT) != text.contains(RIGHT))
                && r.cursor_in_focused_pane()
        },
    );

    // A toast is a popup while it shows, and leaves no rect or cell behind once it expires.
    fixture.action(SESSION, &["notify", TOAST]);
    wait(
        child.child(),
        &mut recording,
        &path,
        "the toast popup",
        |r| {
            r.popups().len() == 1
                && r.panes()
                    .last()
                    .is_some_and(|rect| rect.popup() && !rect.focused())
                && r.text().contains(TOAST)
        },
    );
    wait(
        child.child(),
        &mut recording,
        &path,
        "the toast expires",
        |r| r.popups().is_empty() && !r.text().contains(TOAST) && r.cursor_in_focused_pane(),
    );
    let scene = recording.panes();
    fixture.action(SESSION, &["detach"]);
    assert_success(child.wait_with_output().unwrap());
    recording.read(&path);
    assert!(recording.frames > 0);

    // Reattach: a new attachment rebuilds the same scene and cursor from a fresh sequence.
    let path = fixture.fixture.path().join("scene-reattach.frames");
    let mut child = attach(&mut fixture.headless_terminal(SESSION, false, &path), &path);
    let mut reattached = LiveRecording::new();
    wait(
        child.child(),
        &mut reattached,
        &path,
        "the reattached scene",
        |r| r.panes() == scene && r.cursor_in_focused_pane(),
    );
    fixture.action(SESSION, &["detach"]);
    assert_success(child.wait_with_output().unwrap());
}

const GRAPHICS_SESSION: &str = "native-graphics-scene";
/// The cell every viewer of the graphics scene reports, and its recordings draw with.
const CELL: (u32, u32) = (8, 16);

fn cell_metrics() -> CellMetrics {
    CellMetrics {
        width: CELL.0,
        height: CELL.1,
        baseline: 0,
        underline_top: 0,
        strikeout_top: 0,
        stroke: 1,
    }
}

/// A Kitty placement's cell and source rect.
type Placement = ((usize, usize), (u32, u32, u32, u32));

/// Painted pixels and placements, as a recording's consumer would draw them.
impl LiveRecording {
    fn quads(&self) -> Vec<ImageQuad> {
        self.state()
            .map(|state| images_of(state, cell_metrics()))
            .unwrap_or_default()
    }

    /// Kitty placements as (cell, source rect), sorted.
    fn placements(&self) -> Vec<Placement> {
        let Some(state) = self.state() else {
            return vec![];
        };
        let mut placements: Vec<_> = state
            .graphics()
            .placements()
            .map(|p| {
                (
                    (p.cell_x, p.cell_y),
                    (p.source_x, p.source_y, p.source_width, p.source_height),
                )
            })
            .collect();
        placements.sort();
        placements
    }

    /// Every painted Sixel pixel, later chunks over earlier ones.
    fn sixel_canvas(&self) -> std::collections::BTreeMap<(i64, i64), [u8; 4]> {
        let mut canvas = std::collections::BTreeMap::new();
        for quad in self.quads() {
            if !matches!(quad.key, ImageKey::Sixel(_)) {
                continue;
            }
            let stride = quad.image.width as usize;
            for dy in 0..quad.height {
                for dx in 0..quad.width {
                    let at = (((quad.source_y + dy) as usize) * stride
                        + (quad.source_x + dx) as usize)
                        * 4;
                    let mut rgba = [0; 4];
                    rgba.copy_from_slice(&quad.image.pixels[at..at + 4]);
                    if rgba[3] != 0 {
                        canvas.insert(
                            (
                                i64::from(quad.x) + i64::from(dx),
                                i64::from(quad.y) + i64::from(dy),
                            ),
                            rgba,
                        );
                    }
                }
            }
        }
        canvas
    }

    fn shows_both_images(&self) -> bool {
        self.placements().len() == 1 && !self.sixel_canvas().is_empty()
    }

    /// Whether any painted image pixel lies under `rect`.
    fn painted_under(&self, rect: &PaneRect) -> bool {
        let (w, h) = (i64::from(CELL.0), i64::from(CELL.1));
        let (left, top) = (i64::from(rect.x) * w, i64::from(rect.y) * h);
        let (right, bottom) = (
            left + i64::from(rect.cols) * w,
            top + i64::from(rect.rows) * h,
        );
        self.quads().iter().any(|quad| {
            let stride = quad.image.width as usize;
            (0..quad.height).any(|dy| {
                (0..quad.width).any(|dx| {
                    let (x, y) = (
                        i64::from(quad.x) + i64::from(dx),
                        i64::from(quad.y) + i64::from(dy),
                    );
                    let at = (((quad.source_y + dy) as usize) * stride
                        + (quad.source_x + dx) as usize)
                        * 4;
                    (left..right).contains(&x)
                        && (top..bottom).contains(&y)
                        && quad.image.pixels[at + 3] != 0
                })
            })
        })
    }

    /// The cells the images covered, from their quads.
    fn image_cells(&self) -> Vec<PaneRect> {
        let (w, h) = (CELL.0 as i32, CELL.1 as i32);
        self.quads()
            .iter()
            .map(|quad| PaneRect {
                x: (quad.x / w) as u16,
                y: (quad.y / h) as u16,
                cols: (quad.width as i32 + w - 1) as u16 / w as u16,
                rows: (quad.height as i32 + h - 1) as u16 / h as u16,
                ..Default::default()
            })
            .collect()
    }

    /// The tiled pane owning the Kitty placement.
    fn image_pane(&self) -> Option<PaneRect> {
        let ((x, y), _) = *self.placements().first()?;
        self.state()?
            .geometry()
            .image_owner_at(x as u16, y as u16)
            .copied()
    }
}

fn overlap(a: &PaneRect, b: &PaneRect) -> bool {
    a.x < b.x + b.cols && b.x < a.x + a.cols && a.y < b.y + b.rows && b.y < a.y + a.rows
}

fn graphics_layout(script: &Path) -> String {
    format!(
        r#"layout {{
    pane split_direction="vertical" {{
        pane name="left" command="/bin/sh" {{ args "-c" "stty -echo; printf {LEFT}; exec /bin/sh"; }}
        pane name="right" command={:?} {{ args "{}" "scene"; }}
    }}
    floating_panes {{
        pane name="float" x=88 y=0 width=32 height=12 command="/bin/sh" {{ args "-c" "stty -echo; printf {FLOAT}; exec /bin/sh"; }}
    }}
}}
"#,
        yinz_test_support::python_executable(),
        script.display()
    )
}

/// Wait on two recordings at once, reading both on every poll.
fn wait_both(
    mut children: [&mut Child; 2],
    recordings: [&mut LiveRecording; 2],
    paths: [&Path; 2],
    what: &str,
    ready: impl Fn(&LiveRecording, &LiveRecording) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    let [first, second] = recordings;
    loop {
        first.read(paths[0]);
        second.read(paths[1]);
        if ready(first, second) {
            return;
        }
        for child in children.iter_mut() {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("native client exited with {status} before {what}");
            }
        }
        if Instant::now() >= deadline {
            for child in children {
                child.kill().unwrap();
                child.wait().unwrap();
            }
            panic!(
                "timed out waiting for {what}\nfirst: {:?} {} sixel pixels\nsecond: {:?} {} sixel pixels",
                first.placements(),
                first.sixel_canvas().len(),
                second.placements(),
                second.sixel_canvas().len(),
            );
        }
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

#[test]
fn native_scene_graphics_follow_panes_hide_under_overlays_and_reconstruct() {
    let fixture = NativeFixture::new();
    let script = fixture.fixture.path().join("images.py");
    fs::write(&script, include_str!("images.py")).unwrap();
    fs::write(&fixture.layout, graphics_layout(&script)).unwrap();
    fs::write(
        &fixture.config,
        format!("{}notification_timeout 1\n", native_config(NATIVE_PADDING)),
    )
    .unwrap();
    let path = fixture.fixture.path().join("graphics.frames");
    let mut child = attach(
        &mut fixture.headless_terminal(GRAPHICS_SESSION, true, &path),
        &path,
    );
    let mut recording = LiveRecording::with_cell(CELL.0, CELL.1);
    wait(
        child.child(),
        &mut recording,
        &path,
        "the left marker",
        |r| r.text().contains(LEFT) && r.tiled().len() == 2,
    );
    // The headless capture never reports pixels. A text-profile reader reports the 8x16
    // cell, which becomes the session's: without it no Sixel is composed and no image cut.
    let _cell_reporter = super::negotiation::text_viewer_in(&fixture, GRAPHICS_SESSION);
    // Start with the floating layer hidden, whichever way the layout opened it.
    if !recording.floats().is_empty() {
        fixture.action(GRAPHICS_SESSION, &["toggle-floating-panes"]);
        wait(child.child(), &mut recording, &path, "floats hidden", |r| {
            r.floats().is_empty() && !r.text().contains(FLOAT)
        });
    }
    fs::write(fixture.fixture.path().join("scene-1"), []).unwrap();
    wait(child.child(), &mut recording, &path, "both images", |r| {
        r.text().contains("SCENE-SENT") && r.shows_both_images()
    });
    let image_pane = recording.image_pane().expect("the placement has an owner");
    let at_rest = (recording.placements(), recording.sixel_canvas());
    let cells = recording.image_cells();
    let relative = |r: &LiveRecording| {
        let pane = r.image_pane()?;
        let ((x, y), source) = *r.placements().first()?;
        Some(((x - usize::from(pane.x), y - usize::from(pane.y)), source))
    };
    let at_rest_relative = relative(&recording);

    // Moving the image pane moves both images with it.
    let right = pane_id_in(&fixture, GRAPHICS_SESSION, "right");
    let left = pane_id_in(&fixture, GRAPHICS_SESSION, "left");
    fixture.action(
        GRAPHICS_SESSION,
        &["move-pane", "--pane-id", &format!("terminal_{right}")],
    );
    wait(
        child.child(),
        &mut recording,
        &path,
        "images moved with their pane",
        |r| {
            r.image_pane().is_some_and(|pane| pane.x != image_pane.x)
                && relative(r) == at_rest_relative
                && !r.sixel_canvas().is_empty()
                && r.image_cells()
                    .iter()
                    .all(|cells| r.image_pane().is_some_and(|pane| overlap(cells, &pane)))
        },
    );
    fixture.action(
        GRAPHICS_SESSION,
        &["move-pane", "--pane-id", &format!("terminal_{right}")],
    );
    wait(
        child.child(),
        &mut recording,
        &path,
        "images moved back",
        |r| r.image_pane() == Some(image_pane) && (r.placements(), r.sixel_canvas()) == at_rest,
    );
    // Resizing the left pane moves the image pane's left edge; the images stay anchored to it.
    fixture.action(
        GRAPHICS_SESSION,
        &[
            "resize",
            "increase",
            "right",
            "--pane-id",
            &format!("terminal_{left}"),
        ],
    );
    wait(
        child.child(),
        &mut recording,
        &path,
        "images follow a resize",
        |r| {
            r.image_pane().is_some_and(|pane| pane.x > image_pane.x)
                && relative(r).is_some_and(|(cell, _)| cell == at_rest_relative.unwrap().0)
                && !r.sixel_canvas().is_empty()
        },
    );
    fixture.action(
        GRAPHICS_SESSION,
        &[
            "resize",
            "decrease",
            "right",
            "--pane-id",
            &format!("terminal_{left}"),
        ],
    );
    wait(
        child.child(),
        &mut recording,
        &path,
        "the resize undone",
        |r| r.image_pane() == Some(image_pane) && (r.placements(), r.sixel_canvas()) == at_rest,
    );

    // The floating pane covers the images: nothing of them shows through it.
    fixture.action(GRAPHICS_SESSION, &["toggle-floating-panes"]);
    wait(
        child.child(),
        &mut recording,
        &path,
        "the float over the images",
        |r| {
            r.floats().len() == 1
                && cells.iter().any(|cells| overlap(cells, &r.floats()[0]))
                && !r.painted_under(&r.floats()[0])
        },
    );
    fixture.action(GRAPHICS_SESSION, &["toggle-floating-panes"]);
    wait(
        child.child(),
        &mut recording,
        &path,
        "the float gone",
        |r| r.floats().is_empty() && (r.placements(), r.sixel_canvas()) == at_rest,
    );

    // A toast slides in over the clean image pane and hides what it covers, then expires.
    fixture.action(GRAPHICS_SESSION, &["notify", TOAST]);
    wait(
        child.child(),
        &mut recording,
        &path,
        "the toast over the images",
        |r| {
            let popups = r.popups();
            r.text().contains(TOAST)
                && popups.len() == 1
                && cells.iter().any(|cells| overlap(cells, &popups[0]))
                && !r.painted_under(&popups[0])
        },
    );
    wait(
        child.child(),
        &mut recording,
        &path,
        "the toast expires",
        |r| {
            r.popups().is_empty()
                && !r.text().contains(TOAST)
                && (r.placements(), r.sixel_canvas()) == at_rest
        },
    );

    // The other pane fullscreen hides the image pane, retiring both images; they return.
    fixture.action(
        GRAPHICS_SESSION,
        &[
            "toggle-fullscreen",
            "--pane-id",
            &format!("terminal_{left}"),
        ],
    );
    wait(
        child.child(),
        &mut recording,
        &path,
        "images retired",
        |r| r.panes().len() == 1 && r.placements().is_empty() && r.sixel_canvas().is_empty(),
    );
    fixture.action(
        GRAPHICS_SESSION,
        &[
            "toggle-fullscreen",
            "--pane-id",
            &format!("terminal_{left}"),
        ],
    );
    wait(
        child.child(),
        &mut recording,
        &path,
        "images shown again",
        |r| r.tiled().len() == 2 && (r.placements(), r.sixel_canvas()) == at_rest,
    );

    // A second capture attaches while the first stays: the server rebuilds the same images
    // for the new attachment, next to a client that kept its state through every change.
    let second_path = fixture.fixture.path().join("graphics-second.frames");
    let mut second = attach(
        &mut fixture.headless_terminal(GRAPHICS_SESSION, false, &second_path),
        &second_path,
    );
    let mut second_recording = LiveRecording::with_cell(CELL.0, CELL.1);
    wait_both(
        [child.child(), second.child()],
        [&mut recording, &mut second_recording],
        [&path, &second_path],
        "the new attachment's images",
        |first, second| {
            first.shows_both_images()
                && (second.placements(), second.sixel_canvas())
                    == (first.placements(), first.sixel_canvas())
        },
    );
    let scene = (recording.placements(), recording.sixel_canvas());
    assert_eq!(scene, at_rest);
    // `action detach` ends one client of its choosing; with several attached, end both
    // captures by disconnecting them.
    for capture in [&mut child, &mut second] {
        capture.child().kill().unwrap();
        capture.child().wait().unwrap();
    }

    // After both leave, a reattached capture reconstructs the images again.
    let path = fixture.fixture.path().join("graphics-reattach.frames");
    let mut child = attach(
        &mut fixture.headless_terminal(GRAPHICS_SESSION, false, &path),
        &path,
    );
    let mut reattached = LiveRecording::with_cell(CELL.0, CELL.1);
    wait(
        child.child(),
        &mut reattached,
        &path,
        "the reattached images",
        |r| (r.placements(), r.sixel_canvas()) == scene,
    );
    child.child().kill().unwrap();
    child.child().wait().unwrap();
}
