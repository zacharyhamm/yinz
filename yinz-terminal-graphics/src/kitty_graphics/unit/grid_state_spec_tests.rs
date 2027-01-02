//! Image, placement and deletion semantics, asserted against the specification.
//!
//! Derived from `graphics-protocol.rst` ("Image transmission", "Image display", "Deleting
//! images", "Image persistence and storage") and from kitty's `test_load_images`,
//! `test_gr_operations_with_numbers`, `test_image_put` and `test_gr_delete`.
//!
//! This level works directly on `KittyGrid`, one step below the terminal grid: it can assert on
//! placement geometry in pixels and on image lifetime in the store without also depending on
//! cursor movement or scrollback. The deviations still outstanding are indexed in the module doc
//! of `kitty_graphics/mod.rs`.

use super::super::grid_state::{KittyGrid, KittyImageChunk, KittyVerticalAnchor};
use super::super::parser::{
    KittyAction, KittyCommand, KittyCommandParser, KittyError, KittyErrorCode,
};
use super::super::store::{KittyImageStore, ScaledImageKey};
use super::super::test_support::*;
use crate::sixel::PixelRect;
use std::cell::RefCell;
use std::rc::Rc;
use yinz_core::pane_size::SizeInPixels;

const CELL: SizeInPixels = SizeInPixels {
    width: 10,
    height: 20,
};

/// A `KittyGrid` plus the pieces of terminal state its API takes as arguments, so a test can say
/// "run this command" instead of assembling six positional parameters each time.
struct Model {
    kitty: KittyGrid,
    store: Rc<RefCell<KittyImageStore>>,
    parser: KittyCommandParser,
    cursor_px: (usize, usize),
    cursor_cell: (usize, usize),
    viewport_cells: (usize, usize),
    scrollback_rows: usize,
}

impl Model {
    fn new() -> Self {
        let store = Rc::new(RefCell::new(KittyImageStore::default()));
        let kitty = KittyGrid::new(Rc::new(RefCell::new(Some(CELL))), store.clone());
        Model {
            kitty,
            store,
            parser: KittyCommandParser::new(),
            cursor_px: (0, 0),
            cursor_cell: (0, 0),
            viewport_cells: (20, 10),
            scrollback_rows: 0,
        }
    }

    fn parse(&mut self, control: &str, payload: &[u8]) -> Result<KittyCommand, KittyError> {
        self.parser
            .parse(unwrap_apc(&apc_b64(control, payload)))
            .expect("a complete command produces a result")
    }

    /// Run one command the way `Grid::execute_kitty_command` does, returning the image id the
    /// terminal would report back.
    fn run(&mut self, control: &str, payload: &[u8]) -> Result<Option<u32>, KittyError> {
        let mut command = self.parse(control, payload)?;
        match command.action {
            KittyAction::Transmit => {
                let image = command.image.take().expect("transmit carries an image");
                self.kitty.transmit(&command, image).map(Some)
            },
            KittyAction::TransmitAndDisplay => {
                let image = command.image.take().expect("transmit carries an image");
                let id = self.kitty.transmit(&command, image)?;
                let internal = *self
                    .kitty
                    .pane_image_id_map()
                    .get(&id)
                    .expect("a freshly transmitted image is mapped");
                self.place(id, internal, &command)?;
                Ok(Some(id))
            },
            KittyAction::Display => {
                let (id, internal) = self.kitty.resolve_display_target(&command)?;
                self.place(id, internal, &command)?;
                Ok(Some(id))
            },
            KittyAction::Delete => {
                self.kitty.delete(
                    &command,
                    self.cursor_cell,
                    self.viewport_cells,
                    self.scrollback_rows,
                )?;
                Ok(None)
            },
            // A query validates the payload and reports back without storing anything, so there
            // is nothing for `KittyGrid` to do. This arm is a stub: the query rules themselves are
            // asserted against the real command path in `grid_tests::kitty_spec`, not here.
            KittyAction::Query => Ok(command.image_id),
            KittyAction::Frame => {
                let image = command.image.take().expect("a frame carries its data");
                self.kitty
                    .transmit_frame(&command, image)
                    .map(|(frame, _)| Some(frame))
            },
            KittyAction::Animate => self.kitty.animate(&command).map(|_| command.image_id),
            KittyAction::Compose => self
                .kitty
                .compose_frames(&command)
                .map(|_| command.image_id),
        }
    }

    fn place(
        &mut self,
        id: u32,
        internal: crate::kitty_graphics::store::InternalImageId,
        command: &KittyCommand,
    ) -> Result<Option<(u16, u16)>, KittyError> {
        let cell = *self.kitty.character_cell_size.borrow();
        self.kitty.place(
            id,
            internal,
            command,
            self.cursor_px,
            cell,
            KittyVerticalAnchor {
                canonical_line: 0,
                offset_px_from_line_start: self.cursor_px.1 as isize,
            },
        )
    }

    fn ok(&mut self, control: &str, payload: &[u8]) -> Option<u32> {
        self.run(control, payload)
            .unwrap_or_else(|e| panic!("expected {:?} to be accepted, got {:?}", control, e))
    }

    fn err(&mut self, control: &str, payload: &[u8]) -> KittyError {
        self.run(control, payload)
            .err()
            .unwrap_or_else(|| panic!("expected {:?} to be rejected", control))
    }

    fn at_cell(&mut self, column: usize, row: usize) -> &mut Self {
        self.cursor_cell = (column, row);
        self.cursor_px = (column * CELL.width, row * CELL.height);
        self
    }

    fn placement_count(&self) -> usize {
        self.kitty.placement_count()
    }

    fn image_count(&self) -> usize {
        self.store.borrow().image_count()
    }

    /// The (image id, placement id) pairs currently on screen, sorted for stable comparison.
    fn placement_ids(&self) -> Vec<(u32, u32)> {
        let mut ids: Vec<(u32, u32)> = self
            .kitty
            .iter_placements()
            .map(|placement| (placement.image_id, placement.placement_id))
            .collect();
        ids.sort();
        ids
    }

    /// Whether the image is still displayable, which is how a client observes the difference
    /// between a lowercase and an uppercase delete.
    ///
    /// The probe is a real `a=p`, so a successful one **leaves a placement behind**. Call it after
    /// any assertion on placement counts, not before.
    fn can_still_display_by_placing_it(&mut self, image_id: u32) -> bool {
        self.run(&format!("a=p,i={},C=1", image_id), &[]).is_ok()
    }
}

/// `width * height` RGB bytes, the payload for `f=24,s=width,v=height`.
fn rgb(width: usize, height: usize) -> Vec<u8> {
    rgb_block(width, height)
}

// ---- transmission, replacement and anonymous images ----

#[test]
fn a_transmitted_image_can_be_displayed_later_by_id() {
    // Spec: `a=t` stores the image, `a=p` displays a previously transmitted one.
    let mut model = Model::new();
    model.ok("a=t,f=24,s=10,v=20,i=1", &rgb(10, 20));
    assert_eq!(model.placement_count(), 0, "a=t must not display anything");

    model.ok("a=p,i=1", &[]);
    assert_eq!(model.placement_count(), 1);
}

#[test]
fn displaying_an_unknown_image_id_reports_that_it_does_not_exist() {
    let mut model = Model::new();
    assert_eq!(model.err("a=p,i=404", &[]).code, KittyErrorCode::Enoent);
}

#[test]
fn retransmitting_to_an_existing_id_replaces_the_image_and_drops_its_placements() {
    // Spec: "When re-transmitting image data for a specific id, the existing image and all its
    // placements must be deleted."
    let mut model = Model::new();
    model.ok("a=T,f=24,s=10,v=20,i=1", &rgb(10, 20));
    model.at_cell(5, 0).ok("a=p,i=1,p=2", &[]);
    assert_eq!(model.placement_count(), 2);

    model.ok("a=t,f=24,s=20,v=40,i=1", &rgb(20, 40));
    assert_eq!(
        model.placement_count(),
        0,
        "the old image's placements go with it"
    );
    assert_eq!(model.image_count(), 1, "and the old raster is released");
}

#[test]
fn replacing_tiles_preserves_the_order_and_identity_of_surviving_placements() {
    // Spec: "When re-transmitting image data for a specific id, the existing image and
    // all its placements must be deleted."
    let mut model = Model::new();
    for id in 1..=4 {
        model.ok(&format!("a=T,f=24,s=10,v=20,i={id},p=1"), &rgb(10, 20));
    }
    let first = model.kitty.placements().to_vec();
    for id in 1..=2 {
        model.ok(&format!("a=T,f=24,s=10,v=20,i={id},p=1"), &rgb(10, 20));
    }
    let current = model.kitty.placements();
    assert_eq!(&current[..2], &first[2..]);
    for (old, new) in first.iter().zip(&current[2..]) {
        assert_eq!(old.image_id, new.image_id);
        assert_ne!(old.placement_uid, new.placement_uid);
    }
    // Leave one fixed image under the moving tiles.
    model.ok("a=T,f=24,s=10,v=20,i=4,p=1", &rgb(10, 20));
    assert_eq!(model.kitty.placements()[0], first[2]);
    assert_eq!(model.kitty.placements()[3].image_id, 4);
    model.ok("a=p,i=3,p=2", &[]);
    model.ok("a=t,f=24,s=10,v=20,i=3", &rgb(10, 20));
    assert_eq!(model.placement_ids(), vec![(1, 1), (2, 1), (4, 1)]);
}

// The two positive query rules — that `a=q` stores nothing and does not replace an image with
// the same id — cannot be asserted at this level: `Model::run` answers a query itself rather than
// handing it to `KittyGrid`, so a test here would only be checking the model. They are asserted
// against the real command path in `grid_tests::kitty_spec::a_query_leaves_no_image_behind` and
// `::a_query_does_not_replace_an_image_that_already_has_the_same_id`.
//
// The failing case below *is* meaningful here, because the error comes out of the parser.

#[test]
fn a_failing_query_reports_the_error_without_disturbing_stored_images() {
    let mut model = Model::new();
    model.ok("a=T,f=24,s=10,v=20,i=1", &rgb(10, 20));

    assert_eq!(
        model.err("a=q,f=24,s=100,v=100,i=1", &rgb(2, 2)).code,
        KittyErrorCode::Enodata
    );
    assert!(model.can_still_display_by_placing_it(1));
}

#[test]
fn images_transmitted_without_an_id_coexist_instead_of_replacing_each_other() {
    // Spec: an image id of zero means "no id", and "there can exist multiple images with
    // `image id=0, placement id=0`".
    let mut model = Model::new();
    model.ok("a=T,f=24,s=10,v=20", &rgb(10, 20));
    model.at_cell(5, 0).ok("a=T,f=24,s=10,v=20", &rgb(10, 20));

    assert_eq!(model.placement_count(), 2);
    assert_eq!(
        model.image_count(),
        2,
        "neither transmission replaced the other"
    );
}

#[test]
fn anonymous_images_are_released_on_teardown_without_touching_other_panes() {
    // Spec: "there can exist multiple images with image id=0, placement id=0".
    for control in ["a=t", "a=T"] {
        let mut model = Model::new();
        let command = model.parse("a=t,f=32,s=1,v=1,i=7", &[255; 4]).unwrap();
        let mut other = KittyGrid::new(Rc::new(RefCell::new(Some(CELL))), model.store.clone());
        other
            .transmit(&command, command.image.clone().unwrap())
            .unwrap();
        let other_id = other.pane_image_id_map()[&7];
        for explicit_zero in ["", ",i=0", ""] {
            model.ok(&format!("{control},f=32,s=1,v=1{explicit_zero}"), &[255; 4]);
        }
        assert_eq!(model.image_count(), 4);
        // Soft deletion retains pixels even when no placement still points at the old id=0.
        model.ok("a=d,d=a", &[]);
        assert_eq!(model.image_count(), 4);
        model.kitty.teardown();
        model.kitty.teardown();
        assert_eq!(model.image_count(), 1);
        assert_eq!(model.store.borrow().total_bytes(), 4);
        assert!(model.store.borrow().get(other_id).is_some());
        other.teardown();
        assert_eq!(model.image_count(), 0);
    }
}

#[test]
fn anonymous_ownership_drops_evicted_ids_and_protects_older_completed_images() {
    let mut model = Model::new();
    *model.store.borrow_mut() = KittyImageStore::with_quota(8);
    for _ in 0..20 {
        model.ok("a=t,f=32,s=1,v=1", &[255; 4]);
        assert!(model.kitty.anonymous_image_ids.len() <= 4);
    }
    model.kitty.teardown();
    model.ok("a=T,f=32,s=1,v=1,C=1", &[255; 4]);
    let first = model.kitty.pane_image_id_map()[&0];
    model.ok("a=T,f=32,s=1,v=1,C=1", &[255; 4]);
    let completed = model.kitty.viewport_kitty_chunks(10, 0, 20, 0, 0);
    assert_eq!(completed.len(), 2);
    model.kitty.protect_completed_frame(&completed);
    model.ok("a=d,d=a", &[]);
    assert_eq!(
        model.err("a=t,f=32,s=1,v=1", &[0; 4]).code,
        KittyErrorCode::Enospc
    );
    assert!(model.store.borrow().get(first).is_some());
    assert_eq!(model.image_count(), 2);
    model.kitty.release_completed_frame();
    model.ok("a=t,f=32,s=1,v=1", &[0; 4]);
    assert_eq!(model.image_count(), 2);
    model.kitty.teardown();
    assert_eq!(model.store.borrow().total_bytes(), 0);
}

#[test]
fn replacing_an_image_cascades_relative_children_only_after_success() {
    // Spec: "If its parent is deleted, it is deleted as well."
    let mut model = Model::new();
    *model.store.borrow_mut() = KittyImageStore::with_quota(4096);
    model.ok("a=T,f=32,s=1,v=1,i=1,p=10", &[255; 4]);
    model.ok("a=T,f=32,s=1,v=1,i=2,p=20,P=1,Q=10", &[255; 4]);
    model.ok("a=T,f=32,s=1,v=1,i=3,p=30,P=2,Q=20", &[255; 4]);
    model.ok("a=T,f=32,s=1,v=1,i=4,p=40", &[255; 4]);
    let old = model.kitty.placements().to_vec();
    let bytes = model.store.borrow().total_bytes();
    assert_eq!(
        model
            .err("a=t,f=32,s=40,v=40,i=1", &rgba_block(40, 40))
            .code,
        KittyErrorCode::Enospc
    );
    assert_eq!(model.kitty.placements(), old);
    assert_eq!(model.store.borrow().total_bytes(), bytes);
    model.ok("a=t,f=32,s=1,v=1,i=1", &[0; 4]);
    assert_eq!(model.placement_count(), 1);
    assert_eq!(model.kitty.placements()[0].image_id, 4);
    assert_eq!(model.image_count(), 2);
    assert_eq!(model.store.borrow().total_bytes(), 8);
    assert!(!model.can_still_display_by_placing_it(2));
    assert!(!model.can_still_display_by_placing_it(3));
    assert!(model.can_still_display_by_placing_it(1));
}

#[test]
fn a_placement_id_is_ignored_for_an_image_with_no_id() {
    // Spec: "If you specify a placement id for an image that does not have an id (i.e. has id=0),
    // it will be ignored, i.e. the placement will not get an id." A placement is only addressable
    // through the pair.
    let mut model = Model::new();
    model.ok("a=T,f=24,s=10,v=20,p=7", &rgb(10, 20));
    assert_eq!(model.placement_ids(), vec![(0, 0)]);
}

// ---- image numbers ----

#[test]
fn each_transmission_with_an_image_number_creates_a_distinct_image() {
    // Spec: image numbers are "not unique" — each transmission makes a new image and the
    // terminal reports the id it assigned.
    let mut model = Model::new();
    let first = model.ok("a=t,f=24,s=10,v=20,I=1", &rgb(10, 20)).unwrap();
    let second = model.ok("a=t,f=24,s=10,v=20,I=1", &rgb(10, 20)).unwrap();

    assert_ne!(first, second, "a second transmission is a second image");
    assert_ne!(first, 0);
    assert_ne!(second, 0);
    assert_eq!(model.image_count(), 2);
}

#[test]
fn displaying_by_image_number_picks_the_most_recent_transmission() {
    // Spec: commands that refer to images by number "will act on only the newest image with that
    // number".
    let mut model = Model::new();
    model.ok("a=t,f=24,s=10,v=20,I=7", &rgb(10, 20));
    let newest = model.ok("a=t,f=24,s=20,v=40,I=7", &rgb(20, 40)).unwrap();

    model.ok("a=p,I=7", &[]);
    assert_eq!(model.placement_ids(), vec![(newest, 0)]);
}

#[test]
fn displaying_an_unknown_image_number_reports_that_it_does_not_exist() {
    let mut model = Model::new();
    assert_eq!(model.err("a=p,I=99", &[]).code, KittyErrorCode::Enoent);
}

#[test]
fn an_image_transmitted_by_number_is_still_addressable_by_its_assigned_id() {
    let mut model = Model::new();
    let assigned = model.ok("a=t,f=24,s=10,v=20,I=4", &rgb(10, 20)).unwrap();
    model.ok(&format!("a=p,i={}", assigned), &[]);
    assert_eq!(model.placement_ids(), vec![(assigned, 0)]);
}

// ---- placement geometry ----

#[test]
fn a_placement_with_no_geometry_keys_covers_the_whole_image() {
    let mut model = Model::new();
    model.ok("a=T,f=24,s=25,v=45,i=1", &rgb(25, 45));

    let placement = &model.kitty.placements()[0];
    assert_eq!(
        (placement.source_rect.width, placement.source_rect.height),
        (25, 45)
    );
    // 25x45 pixels over 10x20 cells needs 3 columns and 3 rows to cover it.
    assert_eq!(placement.dest_cells, (3, 3));
}

#[test]
fn the_source_rectangle_selects_a_region_of_the_image() {
    // Spec: the keys "`x, y, w, h` [...] specify the top-left corner, width and height of the
    // source rectangle", in pixels.
    let mut model = Model::new();
    model.ok("a=T,f=24,s=40,v=40,i=1,x=10,y=5,w=20,h=10", &rgb(40, 40));

    let source = model.kitty.placements()[0].source_rect;
    assert_eq!((source.x, source.y), (10, 5));
    assert_eq!((source.width, source.height), (20, 10));
}

#[test]
fn a_source_rectangle_larger_than_the_image_is_clipped_to_it() {
    // Spec: "The displayed area is the intersection of the specified rectangle with the source
    // image rectangle."
    let mut model = Model::new();
    model.ok("a=T,f=24,s=40,v=40,i=1,x=30,y=30,w=999,h=999", &rgb(40, 40));

    let source = model.kitty.placements()[0].source_rect;
    assert_eq!((source.width, source.height), (10, 10));
}

#[test]
fn a_source_rectangle_starting_outside_the_image_is_rejected() {
    let mut model = Model::new();
    model.ok("a=t,f=24,s=40,v=40,i=1", &rgb(40, 40));
    assert_eq!(model.err("a=p,i=1,x=40", &[]).code, KittyErrorCode::Einval);
    assert_eq!(model.err("a=p,i=1,y=40", &[]).code, KittyErrorCode::Einval);
}

#[test]
fn scaling_to_a_column_and_row_count_produces_exactly_that_many_cells() {
    // Spec: "`c` is the number of columns and `r` the number of rows. The image will be scaled
    // (enlarged/shrunk) as needed to fit the specified area."
    let mut model = Model::new();
    model.ok("a=T,f=24,s=40,v=40,i=1,c=3,r=2", &rgb(40, 40));

    let placement = &model.kitty.placements()[0];
    assert_eq!(placement.dest_cells, (3, 2));
    assert_eq!(
        (placement.display_rect.width, placement.display_rect.height),
        (3 * CELL.width, 2 * CELL.height)
    );
}

#[test]
fn scaling_by_columns_alone_derives_the_rows_from_the_aspect_ratio() {
    // Spec: "If only one of either `r` or `c` is specified, the other one is computed based on the
    // source image aspect ratio, so that the image is displayed without distortion." A 40x40 image
    // over 3 columns is 30px wide, so it is 30px tall: two 20px rows.
    let mut model = Model::new();
    model.ok("a=T,f=24,s=40,v=40,i=1,c=3", &rgb(40, 40));

    let placement = &model.kitty.placements()[0];
    assert_eq!(placement.dest_cells, (3, 2));
    assert_eq!(placement.display_rect.height, 30);
}

#[test]
fn scaling_by_rows_alone_derives_the_columns_from_the_aspect_ratio() {
    // A 40x40 image over 2 rows is 40px tall, so 40px wide: four 10px columns.
    let mut model = Model::new();
    model.ok("a=T,f=24,s=40,v=40,i=1,r=2", &rgb(40, 40));

    let placement = &model.kitty.placements()[0];
    assert_eq!(placement.dest_cells, (4, 2));
    assert_eq!(placement.display_rect.width, 40);
}

#[test]
fn scaling_by_columns_ignores_the_horizontal_cell_offset_when_deriving_rows() {
    // Spec: "Note that if you specify a start cell offset via the `X,Y` keys, it is not added to
    // the number of rows/columns." A square 40x40 image scaled to 4 columns is 40px wide, and by
    // aspect ratio 40px tall, which is exactly two 20px rows — a start offset within the first
    // cell does not change how many rows the image needs.
    let mut model = Model::new();
    model.ok("a=T,f=24,s=40,v=40,i=1,c=4", &rgb(40, 40));
    assert_eq!(
        model.kitty.placements()[0].dest_cells,
        (4, 2),
        "sanity: without an offset the derived row count is two"
    );

    let mut model = Model::new();
    model.ok("a=T,f=24,s=40,v=40,i=1,c=4,X=5", &rgb(40, 40));
    assert_eq!(
        model.kitty.placements()[0].dest_cells,
        (4, 2),
        "the X offset must not be added to the derived row count"
    );
}

#[test]
fn scaling_by_rows_ignores_the_vertical_cell_offset_when_deriving_columns() {
    // The mirror image: 40x40 scaled to 2 rows is 40px tall and 40px wide, four 10px columns.
    let mut model = Model::new();
    model.ok("a=T,f=24,s=40,v=40,i=1,r=2", &rgb(40, 40));
    assert_eq!(
        model.kitty.placements()[0].dest_cells,
        (4, 2),
        "sanity: without an offset the derived column count is four"
    );

    let mut model = Model::new();
    model.ok("a=T,f=24,s=40,v=40,i=1,r=2,Y=5", &rgb(40, 40));
    assert_eq!(
        model.kitty.placements()[0].dest_cells,
        (4, 2),
        "the Y offset must not be added to the derived column count"
    );
}

#[test]
fn the_cell_offsets_shift_the_image_within_its_first_cell() {
    // Spec: `X` and `Y` are "the x-offset/y-offset within the first cell at which to start
    // displaying the image", in pixels.
    let mut model = Model::new();
    model
        .at_cell(2, 1)
        .ok("a=T,f=24,s=10,v=20,i=1,X=3,Y=4", &rgb(10, 20));

    let placement = &model.kitty.placements()[0];
    assert_eq!(placement.cell_offset, (3, 4));
    assert_eq!(placement.display_rect.x, 2 * CELL.width + 3);
    assert_eq!(placement.display_rect.y, (CELL.height + 4) as isize);
}

#[test]
fn an_unscaled_image_pushed_by_a_cell_offset_covers_an_extra_cell() {
    // A 10x20 image exactly fills one cell; offsetting it by a pixel spills into the next.
    let mut model = Model::new();
    model.ok("a=T,f=24,s=10,v=20,i=1,X=5,Y=5", &rgb(10, 20));
    assert_eq!(model.kitty.placements()[0].dest_cells, (2, 2));
}

#[test]
fn re_placing_the_same_image_and_placement_id_moves_it_rather_than_duplicating_it() {
    // Spec: re-sending a placement with the same (image id, placement id) replaces it, which is
    // how clients move an image without it flickering.
    let mut model = Model::new();
    model.ok("a=T,f=24,s=10,v=20,i=1,p=4", &rgb(10, 20));
    model.at_cell(6, 3).ok("a=p,i=1,p=4", &[]);

    assert_eq!(model.placement_count(), 1);
    let placement = &model.kitty.placements()[0];
    assert_eq!(placement.display_rect.x, 6 * CELL.width);
    assert_eq!(placement.display_rect.y, (3 * CELL.height) as isize);
}

#[test]
fn moving_a_named_placement_preserves_its_id_and_rebuilds_an_edited_raster() {
    // Spec: "If you send two placements with the same image id and placement id the
    // second one will replace the first."
    let mut model = Model::new();
    *model.store.borrow_mut() = KittyImageStore::with_quota(808);
    model.ok("a=T,f=32,s=1,v=1,i=1,p=4,c=1,r=1", &[1, 2, 3, 255]);
    model.ok("a=T,f=32,s=1,v=1,i=2,p=4", &[4, 5, 6, 255]);
    let first = model.kitty.placements()[0].clone();
    let put = "a=p,i=1,p=4,c=1,r=1";
    model.at_cell(3, 1).ok(put, &[]);
    assert_eq!(model.placement_ids(), vec![(1, 4), (2, 4)]);
    assert_eq!(model.kitty.placements()[0].image_id, 2);
    let moved = model.kitty.placements()[1].clone();
    assert_eq!(moved.placement_uid, first.placement_uid);
    assert_eq!(moved.display_rect.x, 3 * CELL.width);
    assert_eq!(model.store.borrow().refcount(first.internal_id), Some(1));
    assert_eq!(
        model.err("a=p,i=1,p=4,c=2,r=1", &[]).code,
        KittyErrorCode::Enospc
    );
    assert_eq!(model.kitty.placements()[1], moved);
    let pixel = [8, 9, 10, 255];
    model.ok("a=f,f=32,s=1,v=1,i=1,r=1,X=1", &pixel);
    model.at_cell(5, 1).ok(put, &[]);
    let store = model.store.borrow();
    assert_eq!(store.refcount(first.internal_id), Some(1));
    assert_eq!(
        store
            .scaled_variant(first.internal_id, first.variant_key)
            .unwrap(),
        pixel.repeat(CELL.width * CELL.height)
    );
    assert_eq!(store.total_bytes(), 808);
}

#[test]
fn placements_with_different_placement_ids_coexist() {
    let mut model = Model::new();
    model.ok("a=T,f=24,s=10,v=20,i=1,p=1", &rgb(10, 20));
    model.at_cell(4, 0).ok("a=p,i=1,p=2", &[]);
    assert_eq!(model.placement_ids(), vec![(1, 1), (1, 2)]);
}

#[test]
fn the_z_index_is_recorded_on_the_placement() {
    // Negative values draw the image under the text, which the renderer needs to know.
    let mut model = Model::new();
    model.ok("a=T,f=24,s=10,v=20,i=1,z=-5", &rgb(10, 20));
    assert_eq!(model.kitty.placements()[0].z_index, -5);
}

// ---- deletion ----

/// Three placements: image 1 at the origin, image 2 at cell (5,2), image 3 at cell (10,4).
fn model_with_three_placements() -> Model {
    let mut model = Model::new();
    model.ok("a=T,f=24,s=10,v=20,i=1,p=1,z=0", &rgb(10, 20));
    model
        .at_cell(5, 2)
        .ok("a=T,f=24,s=10,v=20,i=2,p=1,z=3", &rgb(10, 20));
    model
        .at_cell(10, 4)
        .ok("a=T,f=24,s=10,v=20,i=3,p=1,z=-3", &rgb(10, 20));
    assert_eq!(model.placement_count(), 3);
    model
}

#[test]
fn deleting_everything_removes_all_visible_placements() {
    // Spec, d=a: "delete all placements visible on screen".
    let mut model = model_with_three_placements();
    model.ok("a=d,d=a", &[]);
    assert_eq!(model.placement_count(), 0);
}

#[test]
fn the_default_delete_specifier_is_all_visible_placements() {
    // Spec: d defaults to 'a'.
    let mut model = model_with_three_placements();
    model.ok("a=d", &[]);
    assert_eq!(model.placement_count(), 0);
}

#[test]
fn deleting_by_image_id_removes_only_that_images_placements() {
    let mut model = model_with_three_placements();
    model.ok("a=d,d=i,i=2", &[]);
    assert_eq!(model.placement_ids(), vec![(1, 1), (3, 1)]);
}

#[test]
fn deleting_by_image_id_and_placement_id_ignores_other_placements_of_that_image() {
    let mut model = Model::new();
    model.ok("a=T,f=24,s=10,v=20,i=1,p=1", &rgb(10, 20));
    model.at_cell(4, 0).ok("a=p,i=1,p=2", &[]);

    model.ok("a=d,d=i,i=1,p=2", &[]);
    assert_eq!(model.placement_ids(), vec![(1, 1)]);
}

#[test]
fn deleting_by_image_id_with_a_placement_id_that_matches_nothing_is_a_no_op() {
    let mut model = model_with_three_placements();
    model.ok("a=d,d=i,i=1,p=99", &[]);
    assert_eq!(model.placement_count(), 3);
}

#[test]
fn deleting_by_image_number_targets_the_newest_image_with_that_number() {
    // Spec, d=n: "delete newest image with the specified number".
    let mut model = Model::new();
    let older = model.ok("a=T,f=24,s=10,v=20,I=5", &rgb(10, 20)).unwrap();
    let newer = model
        .at_cell(4, 0)
        .ok("a=T,f=24,s=10,v=20,I=5", &rgb(10, 20))
        .unwrap();

    model.ok("a=d,d=n,I=5", &[]);
    assert_eq!(model.placement_ids(), vec![(older, 0)]);
    assert_ne!(older, newer);
}

#[test]
fn deleting_by_an_unknown_image_number_is_a_silent_no_op() {
    let mut model = model_with_three_placements();
    model.ok("a=d,d=n,I=77", &[]);
    assert_eq!(model.placement_count(), 3);
}

#[test]
fn deleting_at_the_cursor_removes_only_placements_under_it() {
    // Spec, d=c: "delete all placements that intersect with the current cursor position".
    let mut model = model_with_three_placements();
    model.at_cell(5, 2).ok("a=d,d=c", &[]);
    assert_eq!(model.placement_ids(), vec![(1, 1), (3, 1)]);
}

#[test]
fn deleting_at_a_named_cell_uses_one_based_coordinates() {
    // Spec, d=p: "delete all placements that intersect the specified cell", with x and y
    // one-based, matching the cursor-positioning convention.
    let mut model = model_with_three_placements();
    model.ok("a=d,d=p,x=6,y=3", &[]);
    assert_eq!(model.placement_ids(), vec![(1, 1), (3, 1)]);
}

#[test]
fn deleting_at_a_named_cell_with_a_z_index_requires_both_to_match() {
    // Spec, d=q: the cell and the z-index.
    let mut model = model_with_three_placements();
    model.ok("a=d,d=q,x=6,y=3,z=999", &[]);
    assert_eq!(model.placement_count(), 3, "the z-index did not match");

    model.ok("a=d,d=q,x=6,y=3,z=3", &[]);
    assert_eq!(model.placement_ids(), vec![(1, 1), (3, 1)]);
}

#[test]
fn deleting_a_column_removes_every_placement_crossing_it() {
    // Spec, d=x: "delete all placements that intersect the specified column".
    let mut model = model_with_three_placements();
    model.ok("a=d,d=x,x=6", &[]);
    assert_eq!(model.placement_ids(), vec![(1, 1), (3, 1)]);
}

#[test]
fn deleting_a_row_removes_every_placement_crossing_it() {
    // Spec, d=y.
    let mut model = model_with_three_placements();
    model.ok("a=d,d=y,y=3", &[]);
    assert_eq!(model.placement_ids(), vec![(1, 1), (3, 1)]);
}

#[test]
fn deleting_by_z_index_removes_every_placement_at_that_depth() {
    // Spec, d=z.
    let mut model = model_with_three_placements();
    model.ok("a=d,d=z,z=-3", &[]);
    assert_eq!(model.placement_ids(), vec![(1, 1), (2, 1)]);
}

#[test]
fn deleting_an_image_id_range_covers_both_endpoints() {
    // Spec, d=r: "delete all images with ids in the range x to y, inclusive".
    let mut model = model_with_three_placements();
    model.ok("a=d,d=r,x=2,y=3", &[]);
    assert_eq!(model.placement_ids(), vec![(1, 1)]);
}

#[test]
fn an_image_id_range_with_no_lower_bound_starts_at_the_first_image() {
    let mut model = model_with_three_placements();
    model.ok("a=d,d=r,y=2", &[]);
    assert_eq!(model.placement_ids(), vec![(3, 1)]);
}

// ---- the lowercase/uppercase data lifetime rule ----

#[test]
fn a_lowercase_delete_keeps_the_image_so_it_can_be_displayed_again() {
    // Spec: "The lowercase variant only deletes the images without necessarily freeing up the
    // stored image data, so that the images can be re-displayed without needing to resend the
    // data. The uppercase variants will delete the image data as well." This is what lets a client
    // hide and re-show an image without re-uploading it.
    let mut model = Model::new();
    model.ok("a=T,f=24,s=10,v=20,i=1", &rgb(10, 20));
    model.ok("a=d,d=i,i=1", &[]);

    assert_eq!(model.placement_count(), 0);
    assert!(
        model.can_still_display_by_placing_it(1),
        "the image data must survive"
    );
}

#[test]
fn an_uppercase_delete_frees_the_image_so_it_can_no_longer_be_displayed() {
    let mut model = Model::new();
    model.ok("a=T,f=24,s=10,v=20,i=1", &rgb(10, 20));
    model.ok("a=d,d=I,i=1", &[]);

    assert_eq!(
        model.err("a=p,i=1", &[]).code,
        KittyErrorCode::Enoent,
        "the image data is gone"
    );
    assert_eq!(model.image_count(), 0);
}

#[test]
fn the_lowercase_and_uppercase_rule_holds_for_image_numbers() {
    let mut model = Model::new();
    let id = model.ok("a=T,f=24,s=10,v=20,I=5", &rgb(10, 20)).unwrap();
    model.ok("a=d,d=n,I=5", &[]);
    assert!(model.can_still_display_by_placing_it(id));

    model.ok("a=d,d=N,I=5", &[]);
    assert_eq!(
        model.err(&format!("a=p,i={}", id), &[]).code,
        KittyErrorCode::Enoent
    );
}

#[test]
fn the_lowercase_and_uppercase_rule_holds_for_the_delete_everything_specifier() {
    let mut model = Model::new();
    model.ok("a=T,f=24,s=10,v=20,i=1", &rgb(10, 20));
    model.ok("a=d,d=a", &[]);
    assert!(model.can_still_display_by_placing_it(1));

    model.ok("a=d,d=A", &[]);
    assert_eq!(model.err("a=p,i=1", &[]).code, KittyErrorCode::Enoent);
}

#[test]
fn the_lowercase_and_uppercase_rule_holds_for_id_ranges() {
    let mut model = model_with_three_placements();
    model.ok("a=d,d=r,x=1,y=3", &[]);
    assert!(model.can_still_display_by_placing_it(2));

    model.ok("a=d,d=a", &[]);
    model.ok("a=d,d=R,x=1,y=3", &[]);
    assert_eq!(model.err("a=p,i=2", &[]).code, KittyErrorCode::Enoent);
}

#[test]
fn deleting_placements_of_one_image_leaves_other_images_alone() {
    let mut model = model_with_three_placements();
    model.ok("a=d,d=I,i=2", &[]);

    assert!(model.can_still_display_by_placing_it(1));
    assert!(model.can_still_display_by_placing_it(3));
}

#[test]
fn pending_virtual_placements_preserve_omitted_axes_replacement_and_deletion() {
    // Spec: virtual placements are "prototypes for real images"; their dimensions may be
    // omitted. Learning the host geometry must produce the same prototype as knowing it early.
    for axes in ["", ",c=3", ",r=2", ",c=3,r=2"] {
        let mut known = Model::new();
        let mut delayed = Model::new();
        *delayed.kitty.character_cell_size.borrow_mut() = None;
        delayed.kitty.previous_cell_size = None;
        for model in [&mut known, &mut delayed] {
            model.ok("a=t,i=42,f=32,s=20,v=40", &[255; 20 * 40 * 4]);
            model.ok(&format!("a=p,i=42,p=1,U=1{axes}"), &[]);
            model.ok(
                &format!("a=p,i=42,p=1,U=1,x=2,y=3,w=10,h=20,z=-1{axes}"),
                &[],
            );
            model.ok("a=p,i=42,p=2,U=1,c=1,r=1", &[]);
            model.ok("a=d,d=i,i=42,p=2", &[]);
        }
        *delayed.kitty.character_cell_size.borrow_mut() = Some(CELL);
        delayed.kitty.character_cell_size_possibly_changed();
        assert_eq!(
            delayed.kitty.virtual_placements(),
            known.kitty.virtual_placements()
        );
        delayed.kitty.teardown();
        delayed.kitty.teardown();
        assert_eq!(delayed.store.borrow().image_count(), 0);
        assert_eq!(delayed.store.borrow().total_bytes(), 0);
    }
}

#[test]
fn raster_keys_distinguish_crops_and_virtual_fits_and_share_identical_pixels() {
    // Spec: "The image will eventually be fit to the specified rectangle, its aspect ratio preserved".
    let mut model = Model::new();
    let pixels: Vec<u8> = (0..8).flat_map(|i| [i, 0, 0, 255]).collect();
    model.ok("a=t,f=32,s=4,v=2,i=1", &pixels);
    model.ok("a=p,i=1,p=1,x=0,y=0,w=2,h=2,c=1,r=1", &[]);
    model.ok("a=p,i=1,p=2,x=2,y=0,w=2,h=2,c=1,r=1", &[]);
    model.ok("a=p,i=1,p=3,x=0,y=0,w=2,h=2,c=1,r=1", &[]);
    model.ok("a=p,i=1,p=4,U=1,x=0,y=0,w=2,h=2,c=1,r=1", &[]);
    let placements = model.kitty.placements();
    let id = placements[0].internal_id;
    let a = placements[0].variant_key;
    let b = placements[1].variant_key;
    assert_ne!(a, b);
    assert_eq!(a, placements[2].variant_key);
    let virtual_key = model.kitty.virtual_placements()[0].variant_key();
    assert_ne!(a, virtual_key);
    let store = model.store.borrow();
    assert_eq!(store.get(id).unwrap().scaled_variants.len(), 3);
    assert_eq!(&store.scaled_variant(id, a).unwrap()[..4], &[0, 0, 0, 255]);
    assert_eq!(&store.scaled_variant(id, b).unwrap()[..4], &[2, 0, 0, 255]);
    assert_eq!(virtual_key.size, (10, 10));
}

#[test]
fn resize_replaces_variants_with_quota_credit_and_commits_geometry_only_on_success() {
    let mut model = Model::new();
    *model.store.borrow_mut() = KittyImageStore::with_quota(4 * 2 * 4 + 2 * 12 * 24 * 4);
    model.ok("a=t,f=32,s=4,v=2,i=1", &rgba_block(4, 2));
    model.at_cell(2, 2).ok("a=p,i=1,p=1,c=1,r=1", &[]);
    model.ok("a=p,i=1,p=2,U=1,c=1,r=1", &[]);
    let id = model.kitty.placements()[0].internal_id;
    for width in [12, 10, 12] {
        *model.kitty.character_cell_size.borrow_mut() = Some(SizeInPixels {
            width,
            height: width * 2,
        });
        model.kitty.character_cell_size_possibly_changed();
        let p = model.kitty.iter_placements().next().unwrap();
        assert_eq!(p.variant_key.size, (width, width * 2));
        assert_eq!(p.display_rect.x, 2 * width);
        let virtual_key = model.kitty.virtual_placements()[0].variant_key();
        let mut store = model.store.borrow_mut();
        assert_eq!(store.get(id).unwrap().scaled_variants.len(), 2);
        let expected = 32 + width * width * 2 * 4 + width * (width / 2) * 4;
        assert_eq!(store.total_bytes(), expected);
        store.zlib_base64_for(id, Some(p.variant_key)).unwrap();
        store.zlib_base64_for(id, Some(virtual_key)).unwrap();
    }
    let old = model.kitty.placements().to_vec();
    let old_virtual = model.kitty.virtual_placements().to_vec();
    *model.kitty.character_cell_size.borrow_mut() = Some(SizeInPixels {
        width: 100,
        height: 200,
    });
    model.kitty.character_cell_size_possibly_changed();
    assert_eq!(model.kitty.placements(), old);
    assert_eq!(model.kitty.virtual_placements(), old_virtual);
    assert!(model
        .store
        .borrow()
        .scaled_variant(id, old[0].variant_key)
        .is_some());
}

#[test]
fn repeated_crop_replacement_reclaims_rasters_for_ordinary_and_virtual_placements() {
    // Spec: "If an image with the same id and placement id already exists, it must be replaced."
    for virtual_placement in [false, true] {
        let mut model = Model::new();
        *model.store.borrow_mut() = KittyImageStore::with_quota(32 + 800);
        let pixels: Vec<u8> = (0..8).flat_map(|i| [i, 0, 0, 255]).collect();
        model.ok("a=t,f=32,s=4,v=2,i=1", &pixels);
        let id = model.kitty.pane_image_id_map()[&1];
        for x in [0, 1, 2, 3, 0, 2, 1] {
            model.ok(
                &format!(
                    "a=p,i=1,p=1,U={},x={x},w=1,h=2,c=1,r=1",
                    u8::from(virtual_placement)
                ),
                &[],
            );
            let key = if virtual_placement {
                model.kitty.virtual_placements()[0].variant_key()
            } else {
                model.kitty.placements()[0].variant_key
            };
            let store = model.store.borrow();
            assert_eq!(store.total_bytes(), 832);
            assert_eq!(store.get(id).unwrap().scaled_variants.len(), 1);
            assert_eq!(
                &store.scaled_variant(id, key).unwrap()[..4],
                &[x, 0, 0, 255]
            );
            assert_eq!(store.refcount(id), Some(1));
        }
    }
}

#[test]
fn shared_crop_survives_until_its_last_ordinary_or_virtual_owner_is_deleted() {
    let mut model = Model::new();
    *model.store.borrow_mut() = KittyImageStore::with_quota(32 + 1600);
    model.ok("a=t,f=32,s=4,v=2,i=1", &rgba_block(4, 2));
    for placement in ["p=1", "p=2", "p=3,U=1"] {
        model.ok(&format!("a=p,i=1,{placement},w=1,h=2,c=1,r=1"), &[]);
    }
    let id = model.kitty.placements()[0].internal_id;
    let old_key = model.kitty.placements()[0].variant_key;
    model.ok("a=p,i=1,p=1,x=1,w=1,h=2,c=1,r=1", &[]);
    for placement in [2, 3] {
        assert!(model.store.borrow().scaled_variant(id, old_key).is_some());
        model.ok(&format!("a=d,d=i,i=1,p={placement}"), &[]);
    }
    assert!(model.store.borrow().scaled_variant(id, old_key).is_none());
    assert_eq!(model.store.borrow().total_bytes(), 832);
    model.ok("a=d,d=i,i=1,p=1", &[]);
    assert_eq!(model.store.borrow().total_bytes(), 32);
    assert_eq!(model.store.borrow().refcount(id), Some(0));
}

#[test]
fn virtual_replacement_discards_old_placeholder_slices_and_keeps_the_new_prototype() {
    let mut model = Model::new();
    *model.store.borrow_mut() = KittyImageStore::with_quota(32 + 800);
    model.ok("a=t,f=32,s=4,v=2,i=1", &rgba_block(4, 2));
    model.ok("a=p,i=1,p=1,w=1,h=2,c=1,r=1", &[]);
    let mut slice = model.kitty.placements()[0].clone();
    model.ok("a=p,i=1,p=2,U=1,w=1,h=2,c=1,r=1", &[]);
    model.ok("a=d,d=i,i=1,p=1", &[]);
    slice.placement_id = 2;
    slice.is_placeholder = true;
    model.kitty.set_placeholder_placements(vec![slice.clone()]);
    let id = slice.internal_id;
    let old_key = slice.variant_key;
    let prototypes = model.kitty.virtual_placements().to_vec();
    assert_eq!(
        model.err("a=p,i=1,p=2,U=1,x=1,w=1,h=2,c=2,r=2", &[]).code,
        KittyErrorCode::Enospc
    );
    assert_eq!(model.kitty.placements(), &[slice.clone()]);
    assert_eq!(model.kitty.virtual_placements(), prototypes);
    model.ok("a=p,i=1,p=2,U=1,x=1,w=1,h=2,c=1,r=1", &[]);
    assert!(model.kitty.placements().is_empty());
    assert!(model.store.borrow().scaled_variant(id, old_key).is_none());
    slice.variant_key = model.kitty.virtual_placements()[0].variant_key();
    model.kitty.set_placeholder_placements(vec![slice.clone()]);
    model.kitty.set_placeholder_placements(Vec::new());
    assert!(model
        .store
        .borrow()
        .scaled_variant(id, slice.variant_key)
        .is_some());
    assert_eq!(model.store.borrow().total_bytes(), 832);
    assert_eq!(model.store.borrow().refcount(id), Some(1));
}

#[test]
fn failed_crop_replacement_preserves_placements_pixels_and_accounting() {
    for virtual_placement in [false, true] {
        let mut model = Model::new();
        *model.store.borrow_mut() = KittyImageStore::with_quota(32 + 800 + 100);
        model.ok("a=t,f=32,s=4,v=2,i=1", &rgba_block(4, 2));
        model.ok(
            &format!(
                "a=p,i=1,p=1,U={},w=1,h=2,c=1,r=1",
                u8::from(virtual_placement)
            ),
            &[],
        );
        let old = model.kitty.placements().to_vec();
        let prototypes = model.kitty.virtual_placements().to_vec();
        let id = model.kitty.pane_image_id_map()[&1];
        let key = if virtual_placement {
            prototypes[0].variant_key()
        } else {
            old[0].variant_key
        };
        let encoded = model
            .store
            .borrow_mut()
            .zlib_base64_for(id, Some(key))
            .unwrap()
            .unwrap();
        let total = model.store.borrow().total_bytes();
        let pixels = model
            .store
            .borrow()
            .scaled_variant(id, key)
            .unwrap()
            .to_vec();
        let error = model.at_cell(3, 2).err(
            &format!(
                "a=p,i=1,p=1,U={},x=1,w=1,h=2,c=2,r=2",
                u8::from(virtual_placement)
            ),
            &[],
        );
        assert_eq!(error.code, KittyErrorCode::Enospc);
        assert_eq!(model.kitty.placements(), old);
        assert_eq!(model.kitty.virtual_placements(), prototypes);
        assert_eq!(
            model.store.borrow().scaled_variant(id, key).unwrap(),
            pixels
        );
        assert_eq!(model.store.borrow().total_bytes(), total);
        assert!(Rc::ptr_eq(
            &encoded,
            &model
                .store
                .borrow_mut()
                .zlib_base64_for(id, Some(key))
                .unwrap()
                .unwrap()
        ));
    }
}

#[test]
fn scaled_to_unscaled_replacement_releases_pixels_and_compressed_cache() {
    let mut model = Model::new();
    model.ok("a=t,f=32,s=4,v=2,i=1", &rgba_block(4, 2));
    model.ok("a=p,i=1,p=1,c=1,r=1", &[]);
    let old = model.kitty.placements()[0].clone();
    let encoded = model
        .store
        .borrow_mut()
        .zlib_base64_for(old.internal_id, Some(old.variant_key))
        .unwrap()
        .unwrap();
    assert_eq!(model.store.borrow().total_bytes(), 832 + encoded.len());
    model.ok("a=p,i=1,p=1,x=1,w=1,h=2", &[]);
    assert_eq!(model.kitty.placements()[0].placement_uid, old.placement_uid);
    assert_eq!(model.store.borrow().total_bytes(), 32);
    assert!(model
        .store
        .borrow_mut()
        .zlib_base64_for(old.internal_id, Some(old.variant_key))
        .unwrap()
        .is_none());
}

#[test]
fn unlock_keeps_only_the_remaining_sizes_of_each_image() {
    // Spec: "Every placement is uniquely identified by the pair of the
    // image id and the placement id."
    let mut model = Model::new();
    for id in 1..=2 {
        model.ok(&format!("a=t,f=32,s=4,v=2,i={id}"), &rgba_block(4, 2));
        for size in 1..=2 {
            model
                .at_cell(size * 3, id * 2)
                .ok(&format!("a=p,i={id},p={size},c={size},r=1"), &[]);
        }
    }
    let old = model.kitty.placements().to_vec();
    let completed = model.kitty.viewport_kitty_chunks(10, 0, 20, 0, 0);
    model.kitty.protect_completed_frame(&completed);
    model
        .kitty
        .retain_placements(|p| p.placement_id == p.image_id);
    for p in &old {
        assert!(model
            .store
            .borrow()
            .has_scaled_variant(p.internal_id, p.variant_key));
    }
    model.kitty.release_completed_frame();
    for p in &old {
        assert_eq!(
            model
                .store
                .borrow()
                .has_scaled_variant(p.internal_id, p.variant_key),
            p.placement_id == p.image_id
        );
    }
}

#[test]
fn scroll_clear_and_retain_release_only_the_removed_placements_variants() {
    for removal in 0..6 {
        let mut model = Model::new();
        model.ok("a=t,f=32,s=4,v=2,i=1", &rgba_block(4, 2));
        model.ok("a=p,i=1,p=1,w=1,h=2,c=1,r=1", &[]);
        model
            .at_cell(0, 3)
            .ok("a=p,i=1,p=2,x=1,w=1,h=2,c=1,r=1", &[]);
        let old = model.kitty.placements()[0].clone();
        model
            .store
            .borrow_mut()
            .zlib_base64_for(old.internal_id, Some(old.variant_key))
            .unwrap();
        match removal {
            0 => model.kitty.offset_grid_top(),
            1 => model.kitty.drop_scrollback_rows(1),
            2 => model.kitty.apply_region_scroll(0, 40, 20, 0, 0, false),
            3 => model.kitty.retain_placements(|p| p.placement_id == 2),
            4 => {
                model.kitty.placements[0].display_rect.y = 100;
                model.kitty.placements[1].display_rect.y = 0;
                model.kitty.clear_visible_placements(3);
            },
            _ => model.kitty.clear_all_placements(),
        }
        let store = model.store.borrow();
        assert!(store
            .scaled_variant(old.internal_id, old.variant_key)
            .is_none());
        if removal == 5 {
            assert!(store.get(old.internal_id).is_none());
        } else {
            assert_eq!(store.total_bytes(), 832);
            assert_eq!(store.get(old.internal_id).unwrap().scaled_variants.len(), 1);
        }
    }
}

#[test]
fn relative_delete_cascade_reclaims_the_child_variant_without_freeing_its_image() {
    let mut model = Model::new();
    model.ok("a=t,f=32,s=4,v=2,i=1", &rgba_block(4, 2));
    model.ok("a=p,i=1,p=1,c=1,r=1", &[]);
    model.ok("a=p,i=1,p=2,P=1,Q=1,x=1,w=1,h=2,c=1,r=1", &[]);
    model.ok("a=d,d=i,i=1,p=1", &[]);
    assert!(model.kitty.placements().is_empty());
    assert_eq!(model.store.borrow().total_bytes(), 32);
    assert_eq!(model.image_count(), 1);
}

#[test]
fn resize_retry_uses_each_placements_position_basis() {
    let mut model = Model::new();
    *model.store.borrow_mut() = KittyImageStore::with_quota(32 + 12800 + 3200);
    model.ok("a=t,f=32,s=4,v=2,i=1", &rgba_block(4, 2));
    model.at_cell(2, 2).ok("a=p,i=1,p=1,c=2,r=2", &[]);
    model.ok("a=p,i=1,p=2", &[]);
    model.ok("a=T,f=32,s=50,v=20,i=2", &rgba_block(50, 20));
    let target = SizeInPixels {
        width: 20,
        height: 40,
    };
    *model.kitty.character_cell_size.borrow_mut() = Some(target);
    for _ in 0..2 {
        model.kitty.character_cell_size_possibly_changed();
        assert_eq!(model.kitty.placements()[0].display_rect.x, 20);
        assert_eq!(model.kitty.previous_cell_size, Some(CELL));
    }
    model.cursor_px = (40, 80);
    model.ok("a=p,i=1,p=3,c=1,r=1", &[]);
    model.ok("a=p,i=1,p=4,X=3,Y=7", &[]);
    let before = model.kitty.placements().to_vec();
    for _ in 0..2 {
        model.kitty.character_cell_size_possibly_changed();
        assert_eq!(model.kitty.placements(), before);
    }
    model.ok("a=d,d=I,i=2", &[]);
    model.kitty.character_cell_size_possibly_changed();
    for placement in model.kitty.placements() {
        let expected = if placement.placement_id == 4 {
            (43, 87)
        } else {
            (40, 80)
        };
        assert_eq!(
            (placement.display_rect.x, placement.display_rect.y),
            expected
        );
        assert_eq!(placement.position_cell_size, target);
    }
    assert_eq!(model.kitty.previous_cell_size, Some(target));
    *model.kitty.character_cell_size.borrow_mut() = Some(CELL);
    model.kitty.character_cell_size_possibly_changed();
    for placement in model.kitty.placements() {
        let expected = if placement.placement_id == 4 {
            (23, 47)
        } else {
            (20, 40)
        };
        assert_eq!(
            (placement.display_rect.x, placement.display_rect.y),
            expected
        );
        assert_eq!(placement.position_cell_size, CELL);
    }
}

#[test]
fn resize_accounts_for_completed_rasters_until_the_frame_is_released() {
    for quota in [3232, 4032] {
        let mut model = Model::new();
        *model.store.borrow_mut() = KittyImageStore::with_quota(quota);
        model.ok("a=T,f=32,s=4,v=2,i=1,p=1,c=1,r=1", &rgba_block(4, 2));
        let completed = model.kitty.viewport_kitty_chunks(10, 0, 20, 0, 0);
        let id = completed[0].internal_image_id;
        let key = completed[0].variant_key;
        let old = model.kitty.placements().to_vec();
        model.kitty.protect_completed_frame(&completed);
        *model.kitty.character_cell_size.borrow_mut() = Some(SizeInPixels {
            width: 20,
            height: 40,
        });
        for _ in 0..2 {
            model.kitty.character_cell_size_possibly_changed();
            assert!(model.store.borrow().scaled_variant(id, key).is_some());
            if quota == 3232 {
                assert_eq!(model.kitty.placements(), old);
                assert_eq!(model.store.borrow().total_bytes(), 832);
            } else {
                assert_eq!(model.store.borrow().total_bytes(), 4032);
                assert_eq!(model.kitty.placements()[0].variant_key.size, (20, 40));
            }
        }
        model.kitty.release_completed_frame();
        model.kitty.character_cell_size_possibly_changed();
        assert_eq!(model.kitty.placements()[0].variant_key.size, (20, 40));
        assert!(model.store.borrow().scaled_variant(id, key).is_none());
        assert_eq!(model.store.borrow().total_bytes(), 3232);
        model.kitty.teardown();
        assert_eq!(model.store.borrow().total_bytes(), 0);
    }
}

#[test]
fn padded_rgba_uploads_retain_only_the_pixels_charged_to_quota() {
    // Spec: O is "the offset from which to read". Without S each read includes later tiles.
    let file = unmarked_temp_file(&[1, 2, 3, 255, 4, 5, 6, 0, 7, 8, 9, 255]);
    let mut model = Model::new();
    *model.store.borrow_mut() = KittyImageStore::with_quota(8);
    model.ok("a=T,i=1,t=f,f=32,s=1,v=1,C=1", &file.payload());
    model.ok("a=f,i=1,t=f,f=32,s=1,v=1,O=4,X=1", &file.payload());
    assert_eq!(model.store.borrow().total_bytes(), 8);
    let id = model.kitty.pane_image_id_map()[&1];
    let mut image = model.store.borrow().get(id).unwrap().clone();
    // Converting unique Bytes back to Vec exposes the retained capacity without copying.
    drop(model);
    let frame = image.frames.pop().unwrap();
    for (rgba, pixel) in [(image.rgba, [1, 2, 3, 255]), (frame.rgba, [4, 5, 6, 0])] {
        assert!(rgba.is_unique());
        let bytes = Vec::from(rgba);
        assert_eq!(bytes, pixel);
        assert_eq!(bytes.capacity(), pixel.len());
    }
}

#[test]
fn overwriting_a_whole_frame_still_checks_its_base_and_bounds() {
    // "Transferring animation frame data": c names the base frame and X=1
    // replaces the pixels, including those with transparent source alpha.
    let mut model = Model::new();
    model.ok("a=t,f=32,s=2,v=2,i=1", &[255; 16]);
    let pixels = [12, 23, 34, 0].repeat(4);
    let edit = "a=f,f=32,s=2,v=2,i=1,r=1,X=1";
    assert_eq!(
        model.err(&format!("{edit},c=2"), &pixels).code,
        KittyErrorCode::Enoent
    );
    assert_eq!(
        model.err(&format!("{edit},x=1"), &pixels).code,
        KittyErrorCode::Einval
    );
    let id = model.kitty.pane_image_id_map()[&1];
    assert_eq!(
        model.store.borrow().get(id).unwrap().displayed_rgba(),
        &[255; 16]
    );
    model.ok(&format!("{edit},c=1"), &pixels);
    assert_eq!(
        model.store.borrow().get(id).unwrap().displayed_rgba(),
        pixels
    );
}

#[test]
fn frame_patches_blend_or_overwrite_only_the_requested_rectangle() {
    // "Transferring animation frame data": x and y locate the frame data,
    // and the default composition mode alpha-blends onto the base.
    let mut model = Model::new();
    let base = [0, 0, 255, 255].repeat(6);
    model.ok("a=t,f=32,s=3,v=2,i=1", &base);
    let id = model.kitty.pane_image_id_map()[&1];
    let data = [
        255, 0, 0, 128, 7, 8, 9, 255, 10, 20, 30, 0, 255, 255, 0, 128,
    ];
    let patch = "a=f,f=32,i=1,s=2,v=2,x=1,c=1";
    model.ok(patch, &data);
    model.ok(&format!("{patch},X=1"), &data);
    let store = model.store.borrow();
    let image = store.get(id).unwrap();
    assert_eq!(image.displayed_rgba(), base);
    let mut blended = base.clone();
    blended[4..12].copy_from_slice(&[128, 0, 127, 255, 7, 8, 9, 255]);
    blended[20..24].copy_from_slice(&[128, 128, 127, 255]);
    assert_eq!(image.frame_rgba(2).unwrap(), blended);
    let mut overwritten = base;
    overwritten[4..12].copy_from_slice(&data[..8]);
    overwritten[16..24].copy_from_slice(&data[8..]);
    assert_eq!(image.frame_rgba(3).unwrap(), overwritten);
}

#[test]
fn a_displayed_patch_reuses_the_canvas_and_skips_unchanged_pixels() {
    // "Transferring animation frame data": "the frame number to edit"
    // selects an existing frame and alpha blending is the default.
    let mut model = Model::new();
    let base = [0, 0, 255, 255].repeat(6);
    model.ok("a=t,f=32,s=3,v=2,i=1", &base);
    let id = model.kitty.pane_image_id_map()[&1];
    let pixels = model.store.borrow().get(id).unwrap().rgba.as_ptr();
    let patch = "a=f,f=32,i=1,s=1,v=1,x=1,y=1,r=1";
    model.ok(patch, &[255, 0, 0, 0]);
    model.ok(&format!("{patch},X=1,z=50"), &[0, 0, 255, 255]);
    assert_eq!(model.store.borrow().raster_revision(id), Some(0));
    assert_eq!(model.store.borrow().get(id).unwrap().root_frame_gap_ms, 50);
    model.ok(patch, &[255, 0, 0, 128]);
    let store = model.store.borrow();
    assert_eq!(store.raster_revision(id), Some(1));
    let image = store.get(id).unwrap();
    assert_eq!(image.rgba.as_ptr(), pixels);
    let mut changed = base;
    changed[16..20].copy_from_slice(&[128, 0, 127, 255]);
    assert_eq!(image.displayed_rgba(), changed);
}

#[test]
fn composition_uses_c_for_overwrite_and_x_for_the_source_offset() {
    // "Composing animation frames": "With `C=1` it will be a simple replacement
    // of pixels." The default is to alpha blend, even with an X offset of 1.
    let mut model = Model::new();
    let blue = [0, 0, 255, 255];
    let red = [255, 0, 0, 128];
    let base = [blue, blue, blue, [0; 4], [0, 0, 255, 128]];
    let source = [[9, 8, 7, 0], red, red, blue, blue];
    model.ok("a=t,f=32,s=5,v=1,i=1", base.as_flattened());
    model.ok("a=f,f=32,s=5,v=1,i=1,X=1", source.as_flattened());
    let id = model.kitty.pane_image_id_map()[&1];
    model.ok("a=c,i=1,r=2,c=1,w=1,C=1", &[]);
    model.ok("a=c,i=1,r=2,c=1,w=1,X=1,x=1", &[]);
    model.ok("a=c,i=1,r=2,c=1,w=1,X=1,x=2,C=1", &[]);
    // Straight RGBA keeps the source red over transparent black. A
    // half-transparent blue destination contributes about a third of the color.
    model.ok("a=c,i=1,r=2,c=1,w=2,X=1,x=3,C=0", &[]);
    let store = model.store.borrow();
    let image = store.get(id).unwrap();
    assert_eq!(image.frame_rgba(2).unwrap(), source.as_flattened());
    assert_eq!(
        image.displayed_rgba(),
        [
            [9, 8, 7, 0],
            [128, 0, 127, 255],
            red,
            red,
            [170, 0, 85, 192]
        ]
        .as_flattened()
    );
}

#[test]
fn same_frame_composition_requires_disjoint_rectangles_and_preserves_snapshots() {
    // "If the source and destination frames are the same and the rectangles
    // overlap, the terminal must respond with EINVAL."
    let mut model = Model::new();
    let first: Vec<_> = (1..=5).flat_map(|value| [value, 0, 0, 255]).collect();
    model.ok("a=t,f=32,s=5,v=1,i=1", &first);
    model.ok("a=f,f=32,s=5,v=1,i=1,X=1", &first);
    let id = model.kitty.pane_image_id_map()[&1];
    let previous = model.store.borrow().get(id).unwrap().clone();
    let error = model.err("a=c,i=1,r=2,c=2,x=1,w=4,h=1", &[]);
    assert_eq!(error.code, KittyErrorCode::Einval);
    model.ok("a=c,i=1,r=2,c=2,x=2,w=2,h=1", &[]);
    let store = model.store.borrow();
    let image = store.get(id).unwrap();
    assert_eq!(previous.frame_rgba(2).unwrap(), first);
    assert_eq!(image.frame_rgba(1).unwrap(), first);
    assert_eq!(
        image.frame_rgba(2).unwrap(),
        [&first[..8], &first[..8], &first[16..]].concat()
    );
    assert_eq!(store.total_bytes(), 40);
}

#[test]
fn full_width_frame_composition_respects_row_offsets_and_reuses_a_unique_canvas() {
    // Spec: "The offset of the rectangle from the top-left corner for the source frame
    // is specified by the X,Y keys and the destination frame by the x,y keys."
    // "With C=1 it will be a simple replacement of pixels."
    let mut model = Model::new();
    let pixels: Vec<_> = (1..=12).flat_map(|n| [n, 0, 0, 255]).collect();
    model.ok("a=t,f=32,s=2,v=6,i=1", &pixels);
    let id = model.kitty.pane_image_id_map()[&1];
    let before = model
        .store
        .borrow()
        .get(id)
        .unwrap()
        .displayed_rgba()
        .as_ptr();
    model.ok("a=c,i=1,c=1,r=1,Y=4,y=1,w=2,h=2,C=1", &[]);
    let mut expected = pixels.clone();
    expected[8..24].copy_from_slice(&pixels[32..48]);
    {
        let store = model.store.borrow();
        let image = store.get(id).unwrap().displayed_rgba();
        assert_eq!(image, expected);
        assert_eq!(image.as_ptr(), before);
    }
    model.ok("a=f,f=32,s=2,v=6,i=1,X=1", &pixels);
    model.ok("a=c,i=1,c=1,r=2,Y=1,y=2,w=2,h=4,C=1", &[]);
    expected[16..48].copy_from_slice(&pixels[8..40]);
    assert_eq!(
        model.store.borrow().get(id).unwrap().displayed_rgba(),
        expected
    );
}

#[test]
fn editing_and_composing_the_displayed_frame_refreshes_the_same_crop() {
    // Spec: "If an image with the same id and placement id already exists, it must be replaced."
    for displayed in [1, 2] {
        for compose in [false, true] {
            let mut model = Model::new();
            model.ok("a=t,f=32,s=2,v=1,i=1", &[255; 8]);
            model.ok("a=f,f=32,s=2,v=1,i=1", &[255; 8]);
            model.ok(&format!("a=a,i=1,c={displayed}"), &[]);
            let placement = "a=p,i=1,p=1,x=1,w=1,h=1,c=1,r=1";
            model.ok(placement, &[]);
            let id = model.kitty.placements()[0].internal_id;
            let key = model.kitty.placements()[0].variant_key;
            model
                .store
                .borrow_mut()
                .zlib_base64_for(id, Some(key))
                .unwrap();
            let pixels = [10, 20, 30, 255].repeat(2);
            if compose {
                model.ok(
                    &format!("a=f,f=32,s=2,v=1,i=1,r={}", 3 - displayed),
                    &pixels,
                );
                assert!(model.store.borrow().scaled_variant(id, key).is_some());
                model.ok(&format!("a=c,i=1,r={},c={displayed}", 3 - displayed), &[]);
            } else {
                model.ok(&format!("a=f,f=32,s=2,v=1,i=1,r={displayed}"), &pixels);
            }
            assert!(model.store.borrow().scaled_variant(id, key).is_none());
            assert_eq!(model.store.borrow().total_bytes(), 16);
            model.ok(placement, &[]);
            assert_eq!(model.kitty.placements()[0].variant_key, key);
            assert_eq!(
                model.store.borrow().scaled_variant(id, key).unwrap(),
                [10, 20, 30, 255].repeat(200)
            );
            assert_eq!(model.store.borrow().total_bytes(), 816);
        }
    }
}

#[test]
fn resize_deduplicates_shared_rasters_and_rejects_unallocatable_geometry() {
    let mut model = Model::new();
    *model.store.borrow_mut() = KittyImageStore::with_quota(4 + 12 * 24 * 4);
    model.ok("a=T,f=32,s=1,v=1,i=1,p=1,c=1,r=1", &[255; 4]);
    model.ok("a=p,i=1,p=2,c=1,r=1", &[]);
    *model.kitty.character_cell_size.borrow_mut() = Some(SizeInPixels {
        width: 12,
        height: 24,
    });
    model.kitty.character_cell_size_possibly_changed();
    assert_eq!(model.store.borrow().total_bytes(), 4 + 12 * 24 * 4);
    let before = model.kitty.placements().to_vec();
    assert_eq!(before[0].variant_key, before[1].variant_key);
    for width in [usize::MAX / 4, usize::MAX] {
        *model.kitty.character_cell_size.borrow_mut() = Some(SizeInPixels { width, height: 1 });
        model.kitty.character_cell_size_possibly_changed();
        assert_eq!(model.kitty.placements(), before);
        assert_eq!(model.store.borrow().total_bytes(), 4 + 12 * 24 * 4);
    }
}

/// Not from the specification: a grid whose cells differ from those of the frame that draws it
/// keeps the frame's rasters alone, and drops them when either cell changes.
#[test]
fn only_the_rasters_of_the_frame_are_stored() {
    let sized = |width, height| Rc::new(RefCell::new(Some(SizeInPixels { width, height })));
    let mut model = Model::new();
    let frame = sized(5, 10);
    model.kitty =
        KittyGrid::new(sized(10, 20), model.store.clone()).with_frame_cell_size(frame.clone());
    model.ok("a=t,i=1,f=32,s=20,v=20", &rgba_block(20, 20));
    model.ok("a=p,i=1,p=1,c=3,r=2", &[]);
    model.at_cell(4, 0).ok("a=p,i=1,p=2", &[]);
    model.ok("a=p,U=1,i=1,p=3,c=4,r=4", &[]);
    let internal = model.kitty.pane_image_id_map()[&1];
    let stored = |model: &Model| {
        let store = model.store.borrow();
        let image = store.get(internal).unwrap();
        let mut sizes: Vec<_> = image.scaled_variants.iter().collect();
        sizes.sort_by_key(|(key, _)| key.size);
        sizes
            .into_iter()
            .map(|(key, pixels)| {
                assert_eq!(pixels.len(), key.size.0 * key.size.1 * 4);
                key.size
            })
            .collect::<Vec<_>>()
    };
    // The second placement needs no raster, and gets one only while it is in view.
    let fitted = |model: &Model, size| {
        let key = ScaledImageKey {
            source: PixelRect::new(0, 0, 20, 20),
            size,
        };
        let store = model.store.borrow();
        store.scaled_variant(internal, key).map(<[u8]>::len)
    };
    assert_eq!(stored(&model), [(15, 20), (20, 20)]);
    let bytes = model.store.borrow().total_bytes();
    let chunks = model.kitty.viewport_kitty_chunks(10, 0, 20, 0, 0);
    assert_eq!(fitted(&model, (10, 10)), Some(400));
    assert_eq!(model.store.borrow().total_bytes(), bytes);
    let mut drawn: Vec<_> = chunks
        .iter()
        .map(|chunk| (chunk.cell_x, chunk.source_px_width, chunk.source_px_height))
        .collect();
    drawn.sort_unstable();
    assert_eq!(drawn, [(0, 15, 20), (4, 10, 10)]);

    *frame.borrow_mut() = Some(SizeInPixels {
        width: 20,
        height: 40,
    });
    model.kitty.character_cell_size_possibly_changed();
    model.kitty.viewport_kitty_chunks(10, 0, 20, 0, 0);
    assert_eq!(stored(&model), [(60, 80), (80, 80)]);
    assert_eq!(fitted(&model, (10, 10)), None);
    assert_eq!(fitted(&model, (40, 40)), Some(6400));
    // Scrolled out of view.
    model.kitty.viewport_kitty_chunks(10, 5, 20, 0, 0);
    assert_eq!(fitted(&model, (40, 40)), None);

    // With the frame's cells the second placement draws the image as it is.
    model.kitty.viewport_kitty_chunks(10, 0, 20, 0, 0);
    model.kitty.set_character_cell_size(frame);
    model.kitty.viewport_kitty_chunks(10, 0, 20, 0, 0);
    assert_eq!(stored(&model), [(60, 80), (80, 80)]);
    assert_eq!(fitted(&model, (40, 40)), None);
}

/// Not from the specification: drawing in other cells crops the same source.
#[test]
fn a_source_rectangle_is_cropped_once_when_the_frame_has_other_cells() {
    let sized = |width, height| Rc::new(RefCell::new(Some(SizeInPixels { width, height })));
    let mut model = Model::new();
    model.kitty =
        KittyGrid::new(sized(10, 20), model.store.clone()).with_frame_cell_size(sized(5, 10));
    model.ok("a=t,i=1,f=32,s=40,v=40", &rgba_block(40, 40));
    model.ok("a=p,i=1,p=1,x=10,y=20,w=20,h=20,X=6,Y=9", &[]);
    let chunks = model.kitty.viewport_kitty_chunks(10, 0, 20, 0, 0);
    let [chunk] = chunks[..] else {
        panic!("{chunks:?}");
    };
    assert_eq!((chunk.source_px_x, chunk.source_px_y), (0, 0));
    assert_eq!((chunk.source_px_width, chunk.source_px_height), (10, 10));
    assert_eq!((chunk.cell_offset_x, chunk.cell_offset_y), (3, 4));
    let source = chunk.variant_key.source;
    assert_eq!((source.x, source.y), (10, 20));
    assert_eq!((source.width, source.height), (20, 20));
}

/// Spec, on `X` and `Y`: "Note that the offsets must be smaller than the size of the cell." An
/// offset that fitted the cell it was given for keeps its place in one of another size.
#[test]
fn a_cell_offset_stays_inside_a_cell_of_another_size() {
    let sized = |width, height| SizeInPixels { width, height };
    let mut model = Model::new();
    let grid = Rc::new(RefCell::new(Some(sized(30, 60))));
    let frame = Rc::new(RefCell::new(Some(sized(10, 20))));
    model.kitty = KittyGrid::new(grid, model.store.clone()).with_frame_cell_size(frame.clone());
    model.ok("a=t,i=1,f=32,s=30,v=60", &rgba_block(30, 60));
    model.ok("a=p,i=1,p=1,X=21,Y=48", &[]);
    let mut offset = |cell| {
        let handle = Rc::new(RefCell::new(Some(cell)));
        model.kitty.set_character_cell_size(handle);
        let chunks = model.kitty.viewport_kitty_chunks(10, 0, 20, 0, 0);
        let [chunk] = chunks[..] else {
            panic!("{chunks:?}");
        };
        let placed = model.kitty.placements()[0].cell_offset;
        (placed, (chunk.cell_offset_x, chunk.cell_offset_y))
    };
    assert_eq!(offset(sized(30, 60)), ((21, 48), (7, 16)));
    assert_eq!(offset(sized(10, 20)), ((7, 16), (7, 16)));
    assert_eq!(offset(sized(5, 10)), ((3, 8), (6, 16)));
}

/// Not from the specification: the grids of all panes share the room for rasters that fit images
/// to the frame's cells. A grid that nobody sees gives its own up, but only if that is enough.
#[test]
fn hidden_grids_leave_the_room_for_fitted_rasters_to_shown_ones() {
    let sized = |width, height| Rc::new(RefCell::new(Some(SizeInPixels { width, height })));
    let store = Model::new().store;
    // Room for two of these images at twice their size.
    *store.borrow_mut() = KittyImageStore::with_quota(2 * 2 * 40 * 40 * 4);
    let grids: Vec<_> = (0..3)
        .map(|_| {
            let mut model = Model::new();
            model.store = store.clone();
            model.kitty =
                KittyGrid::new(sized(5, 10), store.clone()).with_frame_cell_size(sized(10, 20));
            model.ok("a=T,i=1,f=32,s=20,v=20", &rgba_block(20, 20));
            model.kitty
        })
        .collect();
    let draws_fitted = |grid: usize| {
        let chunks = grids[grid].viewport_kitty_chunks(10, 0, 20, 0, 0);
        assert_eq!(chunks.len(), 1);
        chunks[0].scaled_px.is_some()
    };
    assert!(draws_fitted(0) && draws_fitted(1));
    assert!(!draws_fitted(2), "both other images are on screen");
    grids[0].hide_images();
    assert!(draws_fitted(2));
    assert!(draws_fitted(1), "it was not hidden");
    // Back on screen, it has to wait for room like any other.
    assert!(!draws_fitted(0));
    grids[1].hide_images();
    grids[2].hide_images();
    assert!(draws_fitted(1));
    assert!(draws_fitted(0));
    assert!(draws_fitted(1), "drawing it took it back");
    assert_eq!(store.borrow().image_count(), 3);
}

/// Not from the specification: a pane that goes through the text sizes and back shows its images
/// where they were. Rounding the offset at every size would move them towards the cell's corner.
#[test]
fn a_cell_offset_survives_a_walk_through_other_cell_sizes() {
    let sized = |width, height| SizeInPixels { width, height };
    let normal = sized(10, 20);
    let mut model = Model::new();
    let cell = Rc::new(RefCell::new(Some(normal)));
    let frame = Rc::new(RefCell::new(Some(normal)));
    model.kitty =
        KittyGrid::new(cell.clone(), model.store.clone()).with_frame_cell_size(frame.clone());
    model.ok("a=t,i=1,f=32,s=30,v=60", &rgba_block(30, 60));
    model.ok("a=p,i=1,p=1,X=7,Y=13", &[]);
    let mut resize = |grid, drawn| {
        cell.replace(Some(grid));
        frame.replace(Some(drawn));
        model.kitty.character_cell_size_possibly_changed();
        model.kitty.placements()[0].cell_offset
    };
    for width in [9, 8, 7, 6, 5, 6, 7, 8, 9] {
        resize(sized(width, 2 * width), normal);
    }
    assert_eq!(resize(normal, normal), (7, 13));
    // Another font size keeps the pixels too, whatever the pane's own cell was meanwhile.
    resize(sized(5, 10), normal);
    resize(sized(7, 14), sized(15, 30));
    assert_eq!(resize(sized(15, 30), sized(15, 30)), (7, 13));
}

/// Not from the specification: the pixels that `X` and `Y` leave free are part of where the image
/// is. They still scroll off the top before its first row does after the cells changed.
#[test]
fn a_resized_grid_still_scrolls_the_cell_offset_away_before_the_image() {
    let sized = |width, height| SizeInPixels { width, height };
    let mut model = Model::new();
    let cell = Rc::new(RefCell::new(Some(CELL)));
    model.kitty = KittyGrid::new(cell.clone(), model.store.clone());
    model.ok("a=t,i=1,f=32,s=30,v=60", &rgba_block(30, 60));
    model.at_cell(2, 3).ok("a=p,i=1,p=1,X=7,Y=13", &[]);
    // The position, and the first image row and its offset with four rows scrolled off the top.
    let placed = |model: &Model| {
        let rect = model.kitty.iter_placements().next().unwrap().display_rect;
        let chunk = &model.kitty.viewport_kitty_chunks(10, 4, 20, 0, 0)[0];
        ((rect.x, rect.y), chunk.source_px_y, chunk.cell_offset_y)
    };
    assert_eq!(placed(&model), ((27, 73), 7, 0));
    for (size, expected) in [
        (sized(20, 40), ((47, 133), 27, 0)),
        (CELL, ((27, 73), 7, 0)),
    ] {
        cell.replace(Some(size));
        model.kitty.character_cell_size_possibly_changed();
        assert_eq!(placed(&model), expected);
    }
}

/// Not from the specification: a smaller font can leave a cell with fewer pixels than the offset
/// in it. The image keeps its cell and its offset, and is back in place with the old font.
#[test]
fn a_cell_offset_past_a_smaller_cell_leaves_the_image_in_its_cell() {
    let sized = |width, height| SizeInPixels { width, height };
    let mut model = Model::new();
    let cell = Rc::new(RefCell::new(Some(CELL)));
    model.kitty = KittyGrid::new(cell.clone(), model.store.clone());
    model.ok("a=t,i=1,f=32,s=30,v=60", &rgba_block(30, 60));
    model.at_cell(2, 3).ok("a=p,i=1,p=1,X=7,Y=13", &[]);
    for (size, position) in [
        (sized(5, 10), (14, 39)),
        (sized(4, 8), (11, 31)),
        (CELL, (27, 73)),
    ] {
        cell.replace(Some(size));
        model.kitty.character_cell_size_possibly_changed();
        let placement = &model.kitty.placements()[0];
        let rect = placement.display_rect;
        assert_eq!((rect.x, rect.y), position);
        assert_eq!((rect.x / size.width, rect.y / size.height as isize), (2, 3));
        assert_eq!(placement.cell_offset, (7, 13));
    }
}

/// Not from the specification: a relative placement is where its parent is, and its own `X` and
/// `Y` are added only as it is drawn. They stay when the parent's corner is scrolled off.
#[test]
fn a_relative_placement_keeps_its_offset_when_its_corner_is_scrolled_off() {
    let mut model = Model::new();
    model.ok("a=t,i=1,f=32,s=30,v=60", &rgba_block(30, 60));
    model.at_cell(2, 3).ok("a=p,i=1,p=1", &[]);
    model.ok("a=p,i=1,p=2,P=1,Q=1,Y=13", &[]);
    let chunks = model.kitty.viewport_kitty_chunks(10, 4, 20, 0, 0);
    let drawn: Vec<_> = chunks
        .iter()
        .map(|chunk| (chunk.source_px_y, chunk.cell_offset_y))
        .collect();
    assert_eq!(drawn, [(20, 0), (20, 13)]);
}

/// Not from the specification: fitting an image to the frame's cells is worth less than the next
/// image. A quota that holds ten images at normal text holds ten at any text size, and an image
/// without room for its raster is drawn from its own pixels, over no more cells.
#[test]
fn rasters_for_the_frame_never_cost_an_image_its_place() {
    let sized = |width, height| Rc::new(RefCell::new(Some(SizeInPixels { width, height })));
    // A 20x20 image, at half and at three times the frame's cell of 10x20.
    for (cell, fitted, unfitted) in [
        (sized(5, 10), (40, 40), (20, 20)),
        (sized(30, 60), (7, 7), (7, 7)),
    ] {
        let mut model = Model::new();
        *model.store.borrow_mut() = KittyImageStore::with_quota(10 * 20 * 20 * 4);
        model.kitty = KittyGrid::new(cell, model.store.clone()).with_frame_cell_size(sized(10, 20));
        for id in 1..=10 {
            model.ok(&format!("a=T,i={id},f=32,s=20,v=20"), &rgba_block(20, 20));
            model.kitty.viewport_kitty_chunks(10, 0, 20, 0, 0);
        }
        let chunks = model.kitty.viewport_kitty_chunks(10, 0, 20, 0, 0);
        assert_eq!(chunks.len(), 10);
        for chunk in &chunks {
            let drawn = (chunk.source_px_width, chunk.source_px_height);
            match chunk.scaled_px {
                Some(size) => assert_eq!((size, drawn), (fitted, fitted)),
                None => assert_eq!(drawn, unfitted),
            }
        }
        let has_raster = |chunks: &[KittyImageChunk]| {
            let fitted = chunks.iter().filter(|chunk| chunk.scaled_px.is_some());
            fitted
                .map(|chunk| chunk.internal_image_id)
                .collect::<Vec<_>>()
        };
        // Half the quota is room for one of the larger rasters. It stays with its image.
        let before = has_raster(&chunks);
        assert_eq!(before.len(), if fitted.0 > 20 { 1 } else { 10 });
        let again = model.kitty.viewport_kitty_chunks(10, 0, 20, 0, 0);
        assert_eq!(has_raster(&again), before);
        // Room that an image gives up goes to the next one.
        model.ok("a=d,d=I,i=1", &[]);
        let after = has_raster(&model.kitty.viewport_kitty_chunks(10, 0, 20, 0, 0));
        assert_eq!(after.len(), if fitted.0 > 20 { 1 } else { 9 });
        model.kitty.teardown();
        assert_eq!(model.store.borrow().total_bytes(), 0);
    }
}

/// Not from the specification: the rows of an image drawn from its own pixels still follow the
/// cells of the frame when its top is scrolled out.
#[test]
fn an_image_without_a_raster_is_cropped_in_the_frames_pixels() {
    let sized = |width, height| Rc::new(RefCell::new(Some(SizeInPixels { width, height })));
    let mut model = Model::new();
    // Room for the image, but not for a raster of four times its size.
    *model.store.borrow_mut() = KittyImageStore::with_quota(60 * 60 * 4);
    model.kitty =
        KittyGrid::new(sized(5, 10), model.store.clone()).with_frame_cell_size(sized(10, 20));
    model.ok(
        "a=T,i=1,f=32,s=60,v=60,x=10,y=10,w=50,h=50",
        &rgba_block(60, 60),
    );
    let rows = |scrollback| {
        let chunks = model.kitty.viewport_kitty_chunks(10, scrollback, 20, 0, 0);
        let chunk = chunks.first()?;
        assert_eq!(chunk.scaled_px, None);
        assert_eq!((chunk.source_px_x, chunk.source_px_width), (10, 50));
        Some((chunk.source_px_y, chunk.source_px_height))
    };
    assert_eq!(rows(0), Some((10, 50)));
    assert_eq!(rows(2), Some((50, 10)));
    // The raster would still show here, but the image has ended.
    assert_eq!(rows(3), None);
}
