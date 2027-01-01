use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use sixel_image::{Pixel, SixelDeserializer, SixelImage};
use sixel_tokenizer::SixelEvent;

use std::fmt::Debug;

use crate::frame_scale::FrameScale;
use yinz_core::pane_size::SizeInPixels;

mod encode;
use encode::Raster;

const MAX_SIXEL_PIXELS: usize = 64 * 1024 * 1024;
const MAX_SIXEL_DIMENSION: usize = 16_384;

#[derive(Debug, Clone)]
struct SixelBounds {
    width: usize,
    height: usize,
    x: usize,
    y: usize,
    max_height: Option<usize>,
    transparent: bool,
    clipped: bool,
}

impl SixelBounds {
    fn new(max_height: Option<usize>) -> Self {
        Self {
            width: 0,
            height: 1,
            x: 0,
            y: 0,
            max_height,
            transparent: false,
            clipped: false,
        }
    }

    // Check before decoding: sixel-image's height limit does not cover raster allocation.
    fn advance(&mut self, event: SixelEvent) -> Option<()> {
        if self.clipped {
            return Some(());
        }
        match event {
            SixelEvent::RasterAttribute { ph, pv, .. } => {
                if ph.unwrap_or(0) > MAX_SIXEL_DIMENSION || pv.unwrap_or(0) > MAX_SIXEL_DIMENSION {
                    return None;
                }
                if !self.transparent {
                    if let Some(pv) = pv.filter(|pv| *pv > self.height) {
                        // sixel-image 0.2.1 pads new rows to pv pixels wide, even without ph.
                        self.width = self.width.max(pv);
                        self.height = pv;
                    }
                    self.width = self.width.max(ph.unwrap_or(0));
                }
            },
            SixelEvent::Data { .. } | SixelEvent::Repeat { .. } => {
                let count = match event {
                    SixelEvent::Repeat { repeat_count, .. } => repeat_count,
                    _ => 1,
                };
                self.x = self.x.checked_add(count)?;
                self.width = self.width.max(self.x);
                self.height = self.height.max(self.y.checked_add(6)?);
            },
            SixelEvent::GotoBeginningOfLine => self.x = 0,
            SixelEvent::GotoNextLine => {
                let bottom = self.y.checked_add(12)?;
                if self
                    .max_height
                    .is_some_and(|max_height| bottom > max_height)
                {
                    self.clipped = true;
                    return Some(());
                }
                if bottom > MAX_SIXEL_DIMENSION {
                    return None;
                }
                self.y = self.y.checked_add(6)?;
                self.x = 0;
            },
            SixelEvent::Dcs {
                transparent_background,
                ..
            } => self.transparent |= transparent_background == Some(1),
            _ => {},
        }
        (self.width <= MAX_SIXEL_DIMENSION
            && self.height <= MAX_SIXEL_DIMENSION
            && self.width.checked_mul(self.height)? <= MAX_SIXEL_PIXELS)
            .then_some(())
    }
}

#[derive(Debug, Clone)]
struct BoundedSixelDecoder {
    decoder: SixelDeserializer,
    bounds: SixelBounds,
}

impl BoundedSixelDecoder {
    fn handle_event(current: &mut Option<Self>, event: SixelEvent) {
        if let Some(currently_parsing) = current.as_mut() {
            if currently_parsing.bounds.advance(event).is_none() {
                *current = None;
            } else {
                let _ = currently_parsing.decoder.handle_event(event);
            }
        }
    }
}

/// The pixel rectangle of a stored sixel image to draw at a viewport cell, as
/// [`SixelGrid::changed_sixel_chunks_in_viewport`] hands it to `yinz-terminal`'s output. Lives
/// here rather than in the output so this crate needs nothing from the terminal emulator.
#[derive(Debug, Clone, Copy, Default)]
pub struct SixelImageChunk {
    pub cell_x: usize,
    pub cell_y: usize,
    pub sixel_image_pixel_x: usize,
    pub sixel_image_pixel_y: usize,
    pub sixel_image_pixel_width: usize,
    pub sixel_image_pixel_height: usize,
    pub sixel_image_id: usize,
    /// The size the whole image is drawn at, which the pixels above refer to. `None` for its own.
    pub drawn_size: Option<SizeInPixels>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct PixelRect {
    pub x: usize,
    pub y: isize, // this can potentially be negative (eg. when the image top has scrolled past the edge of the scrollbuffer)
    pub width: usize,
    pub height: usize,
}

impl PixelRect {
    pub fn new(x: usize, y: usize, height: usize, width: usize) -> Self {
        PixelRect {
            x,
            y: y as isize,
            width,
            height,
        }
    }
    pub fn intersecting_rect(&self, other: &PixelRect) -> Option<PixelRect> {
        // if the two rects intersect, this returns a PixelRect *relative to self*
        let self_top_edge = self.y;
        let self_bottom_edge = self.y + self.height as isize;
        let self_left_edge = self.x;
        let self_right_edge = self.x + self.width;
        let other_top_edge = other.y;
        let other_bottom_edge = other.y + other.height as isize;
        let other_left_edge = other.x;
        let other_right_edge = other.x + other.width;

        let absolute_x = std::cmp::max(self_left_edge, other_left_edge);
        let absolute_y = std::cmp::max(self_top_edge, other_top_edge);
        let absolute_right_edge = std::cmp::min(self_right_edge, other_right_edge);
        let absolute_bottom_edge = std::cmp::min(self_bottom_edge, other_bottom_edge);
        let width = absolute_right_edge.saturating_sub(absolute_x);
        let height = absolute_bottom_edge.saturating_sub(absolute_y);
        let x = absolute_x - self.x;
        let y = absolute_y - self.y;
        if width > 0 && height > 0 {
            Some(PixelRect {
                x,
                y,
                width,
                height: height as usize,
            })
        } else {
            None
        }
    }
}

#[derive(Debug, Default)]
pub struct SixelGrid {
    sixel_image_locations: HashMap<usize, PixelRect>,
    previous_cell_size: Option<SizeInPixels>,
    character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
    /// The cell of the frame that draws the images; see [`FrameScale`].
    frame_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
    currently_parsing: Option<BoundedSixelDecoder>,
    image_ids_to_reap: Vec<usize>,
    images_to_check_for_emptiness: HashSet<usize>,
    sixel_parser: Option<sixel_tokenizer::Parser>,
    pub sixel_image_store: Rc<RefCell<SixelImageStore>>,
}

impl SixelGrid {
    pub fn new(
        character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
        sixel_image_store: Rc<RefCell<SixelImageStore>>,
    ) -> Self {
        let previous_cell_size = *character_cell_size.borrow();
        SixelGrid {
            previous_cell_size,
            frame_cell_size: character_cell_size.clone(),
            character_cell_size,
            sixel_image_store,
            sixel_image_locations: HashMap::new(),
            currently_parsing: None,
            image_ids_to_reap: Vec::new(),
            images_to_check_for_emptiness: HashSet::new(),
            sixel_parser: None,
        }
    }
    /// A copy for output that this grid is yet to be given as well, with cells of the size in
    /// `cell` and a store of its own. It goes on with an image that this grid has the start of,
    /// but has none of the complete ones: nothing in the output can refer to those.
    pub fn read_ahead(&self, cell: Rc<RefCell<Option<SizeInPixels>>>) -> Self {
        let mut copy = SixelGrid::new(cell, Default::default());
        copy.currently_parsing = self.currently_parsing.clone();
        copy.sixel_parser = self.sixel_parser.clone();
        copy
    }
    /// For a new grid whose cells can differ from those of the frame that draws its images.
    pub fn with_frame_cell_size(mut self, handle: Rc<RefCell<Option<SizeInPixels>>>) -> Self {
        self.frame_cell_size = handle;
        self
    }
    pub fn handle_byte(&mut self, byte: u8) {
        self.sixel_parser
            .as_mut()
            .unwrap()
            .advance(&byte, |sixel_event| {
                BoundedSixelDecoder::handle_event(&mut self.currently_parsing, sixel_event);
            });
    }
    pub fn handle_event(&mut self, sixel_event: SixelEvent) {
        BoundedSixelDecoder::handle_event(&mut self.currently_parsing, sixel_event);
    }
    pub fn is_parsing(&self) -> bool {
        self.sixel_parser.is_some()
    }
    /// Abandon the open DCS without displaying a truncated image.
    pub fn cancel_image(&mut self) {
        self.sixel_parser = None;
        self.currently_parsing = None;
    }
    pub fn start_image(
        &mut self,
        max_height_in_pixels: Option<usize>,
        dcs_intermediates: Vec<&u8>,
        dcs_params: Vec<&[u16]>,
    ) {
        self.sixel_parser = Some(sixel_tokenizer::Parser::new());
        let decoder = SixelDeserializer::new();
        self.currently_parsing = Some(BoundedSixelDecoder {
            decoder: match max_height_in_pixels {
                Some(max_height) => decoder.max_height(max_height),
                None => decoder,
            },
            bounds: SixelBounds::new(max_height_in_pixels),
        });

        self.handle_byte(27);
        self.handle_byte(b'P');

        for byte in dcs_intermediates {
            self.handle_byte(*byte);
        }

        // send DCS event to parser
        for (i, param) in dcs_params.iter().enumerate() {
            if i != 0 {
                self.handle_byte(b';');
            }
            for subparam in param.iter() {
                let mut b = [0; 4];
                for digit in subparam.to_string().chars() {
                    let len = digit.encode_utf8(&mut b).len();
                    for byte in b.iter().take(len) {
                        self.handle_byte(*byte);
                    }
                }
            }
        }
        self.handle_byte(b'q');
    }
    /// Finish and store the current image, returning its pixel (height, width).
    pub fn end_image(
        &mut self,
        x_pixel_coordinates: usize,
        y_pixel_coordinates: usize,
    ) -> Option<(usize, usize)> {
        self.sixel_parser = None;
        let sixel_image = self.currently_parsing.take()?.decoder.create_image().ok()?;
        let image_pixel_size = sixel_image.pixel_size();
        let image_size_and_coordinates = PixelRect::new(
            x_pixel_coordinates,
            y_pixel_coordinates,
            image_pixel_size.0,
            image_pixel_size.1,
        );

        let ids = std::mem::take(&mut self.image_ids_to_reap);
        self.reap_images(ids);
        // Preflight replacements before removing them; a rejected image must preserve old pixels.
        let mut replaced = vec![];
        for (image_id, pixel_rect) in &self.sixel_image_locations {
            if let Some(intersecting_rect) =
                pixel_rect.intersecting_rect(&image_size_and_coordinates)
                && intersecting_rect.x == 0
                && intersecting_rect.y == 0
                && intersecting_rect.height == pixel_rect.height
                && intersecting_rect.width == pixel_rect.width
            {
                replaced.push(*image_id);
            }
        }
        let image_id = self.new_sixel_image(sixel_image, &replaced)?;
        for image_id in &replaced {
            self.sixel_image_locations.remove(image_id);
            self.images_to_check_for_emptiness.remove(image_id);
        }
        self.sixel_image_locations
            .insert(image_id, image_size_and_coordinates);
        Some(image_pixel_size)
    }
    pub fn image_coordinates(&self) -> impl Iterator<Item = (usize, &PixelRect)> {
        self.sixel_image_locations
            .iter()
            .map(|(image_id, pixel_rect)| (*image_id, pixel_rect))
    }
    pub fn cut_off_rect_from_images(
        &mut self,
        rect_to_cut_out: PixelRect,
    ) -> Option<Vec<(usize, PixelRect)>> {
        // if there is an image at this cursor location, this returns the image ID and the PixelRect inside the image to be removed
        let mut ret = None;
        for (image_id, pixel_rect) in &self.sixel_image_locations {
            if let Some(intersecting_rect) = pixel_rect.intersecting_rect(&rect_to_cut_out) {
                let ret = ret.get_or_insert(vec![]);
                ret.push((*image_id, intersecting_rect));
            }
        }
        ret
    }
    pub fn offset_grid_top(&mut self) {
        if let Some(character_cell_size) = *self.character_cell_size.borrow() {
            let height_to_reduce = character_cell_size.height as isize;
            for (sixel_image_id, pixel_rect) in self.sixel_image_locations.iter_mut() {
                pixel_rect.y -= height_to_reduce;
                if pixel_rect.y + pixel_rect.height as isize <= 0 {
                    self.image_ids_to_reap.push(*sixel_image_id);
                }
            }
            for image_id in &self.image_ids_to_reap {
                self.sixel_image_locations.remove(image_id);
            }
        }
    }
    pub fn drain_image_ids_to_reap(&mut self) -> Option<Vec<usize>> {
        self.drain_image_ids_to_reap_impl(false)
    }
    fn drain_image_ids_to_reap_impl(&mut self, admission_only: bool) -> Option<Vec<usize>> {
        let store = self.sixel_image_store.borrow();
        self.images_to_check_for_emptiness.retain(|image_id| {
            let stored = store.sixel_images.get(image_id);
            // Retained frames keep the reservation alive, so scanning cannot help admission.
            if admission_only
                && stored.is_some_and(|stored| store.sixel_images.contains_key(&stored.retained_id))
            {
                return true;
            }
            let has_lit_pixels = stored.is_some_and(|stored| {
                !stored.initially_empty
                    && stored.image.pixels.iter().flatten().any(|pixel| pixel.on)
            });
            if !has_lit_pixels && self.sixel_image_locations.remove(image_id).is_some() {
                self.image_ids_to_reap.push(*image_id);
            }
            false
        });
        let images_to_reap = self.image_ids_to_reap.drain(..);
        if images_to_reap.len() > 0 {
            Some(images_to_reap.collect())
        } else {
            None
        }
    }
    /// Read the cell size from `handle` from now on, rescaling what is already placed.
    pub fn set_character_cell_size(&mut self, handle: Rc<RefCell<Option<SizeInPixels>>>) {
        self.character_cell_size = handle;
        self.character_cell_size_possibly_changed();
    }
    pub fn character_cell_size_possibly_changed(&mut self) {
        if let (Some(previous_cell_size), Some(character_cell_size)) =
            (self.previous_cell_size, *self.character_cell_size.borrow())
            && previous_cell_size != character_cell_size
        {
            for pixel_rect in self.sixel_image_locations.values_mut() {
                pixel_rect.x =
                    (pixel_rect.x / previous_cell_size.width) * character_cell_size.width;
                pixel_rect.y = (pixel_rect.y / previous_cell_size.height as isize)
                    * character_cell_size.height as isize;
            }
        }
        self.previous_cell_size = *self.character_cell_size.borrow();
    }
    pub fn clear(&mut self) -> Option<Vec<usize>> {
        // returns image ids to reap
        let mut image_ids: Vec<usize> = self
            .sixel_image_locations
            .drain()
            .map(|(image_id, _image_rect)| image_id)
            .collect();
        image_ids.append(&mut self.image_ids_to_reap);
        self.images_to_check_for_emptiness.clear();
        if !image_ids.is_empty() {
            Some(image_ids)
        } else {
            None
        }
    }
    fn new_sixel_image(&mut self, sixel_image: SixelImage, replaced: &[usize]) -> Option<usize> {
        let bytes = image_storage_bytes(&sixel_image)?.checked_mul(2)?;
        let needs_capacity = self
            .sixel_image_store
            .borrow()
            .reservations_after_insert(bytes, replaced)
            .is_none();
        // Coalesce pixel scans until rendering unless admission needs the space.
        if needs_capacity && let Some(ids) = self.drain_image_ids_to_reap_impl(true) {
            self.reap_images(ids);
        }
        self.sixel_image_store
            .borrow_mut()
            .insert_image(sixel_image, replaced)
    }
    pub fn remove_pixels_from_image(&mut self, image_id: usize, pixel_rect: PixelRect) {
        if self
            .sixel_image_store
            .borrow_mut()
            .remove_pixels_from_image(image_id, pixel_rect)
        {
            self.images_to_check_for_emptiness.insert(image_id);
        }
    }
    pub fn reap_images(&mut self, ids_to_reap: Vec<usize>) {
        for id in ids_to_reap {
            self.images_to_check_for_emptiness.remove(&id);
            self.sixel_image_store.borrow_mut().remove_image(id);
        }
    }
    pub fn image_cell_coordinates_in_viewport(
        &self,
        viewport_height: usize,
        scrollback_height: usize,
    ) -> Vec<(usize, usize, usize, usize)> {
        match *self.character_cell_size.borrow() {
            Some(character_cell_size) => self
                .sixel_image_locations
                .values()
                .filter_map(|pixel_rect| {
                    let scrollback_size_in_pixels = scrollback_height * character_cell_size.height;
                    let top = pixel_rect.y - scrollback_size_in_pixels as isize;
                    let bottom = (top + pixel_rect.height as isize).max(0) as usize;
                    let top = top.max(0) as usize;
                    let bottom = bottom.min(viewport_height * character_cell_size.height);
                    (top < bottom).then(|| {
                        (
                            top / character_cell_size.height,
                            bottom.div_ceil(character_cell_size.height),
                            pixel_rect.x / character_cell_size.width,
                            (pixel_rect.x + pixel_rect.width).div_ceil(character_cell_size.width),
                        )
                    })
                })
                .collect(),
            None => vec![],
        }
    }
    pub fn changed_sixel_chunks_in_viewport(
        &self,
        changed_rects: HashMap<usize, usize>,
        scrollback_size_in_lines: usize,
        viewport_width_in_cells: usize,
        viewport_x_offset: usize,
        viewport_y_offset: usize,
    ) -> Vec<SixelImageChunk> {
        let mut changed_sixel_image_chunks = vec![];
        let character_cell_size = *self.character_cell_size.borrow();
        let scale = FrameScale::new(character_cell_size, *self.frame_cell_size.borrow());
        if let Some(character_cell_size) = character_cell_size {
            for (sixel_image_id, sixel_image_pixel_rect) in self.image_coordinates() {
                let drawn_size = scale.map(|scale| {
                    let PixelRect { width, height, .. } = *sixel_image_pixel_rect;
                    let (width, height) = scale.size((width, height));
                    SizeInPixels { width, height }
                });
                for (line_index, line_count) in &changed_rects {
                    let changed_rect = PixelRect::new(
                        0,
                        (line_index + scrollback_size_in_lines) * character_cell_size.height,
                        line_count * character_cell_size.height,
                        viewport_width_in_cells * character_cell_size.width,
                    );
                    let Some(intersection) =
                        sixel_image_pixel_rect.intersecting_rect(&changed_rect)
                    else {
                        continue;
                    };
                    // Clip while coordinates are signed: an image can extend above scrollback.
                    let visible_top = (sixel_image_pixel_rect.y + intersection.y) as usize;
                    let mut columns = (intersection.x, intersection.width);
                    let mut rows = (intersection.y as usize, intersection.height);
                    if let Some(scale) = scale {
                        let (Some(scaled_columns), Some(scaled_rows)) = (
                            scale.columns(columns.0, columns.1),
                            scale.rows(rows.0, rows.1),
                        ) else {
                            continue;
                        };
                        (columns, rows) = (scaled_columns, scaled_rows);
                    }
                    changed_sixel_image_chunks.push(SixelImageChunk {
                        cell_x: viewport_x_offset
                            + (sixel_image_pixel_rect.x + intersection.x)
                                / character_cell_size.width,
                        cell_y: viewport_y_offset + visible_top / character_cell_size.height
                            - scrollback_size_in_lines,
                        sixel_image_pixel_x: columns.0,
                        sixel_image_pixel_y: rows.0,
                        sixel_image_pixel_width: columns.1,
                        sixel_image_pixel_height: rows.1,
                        sixel_image_id,
                        drawn_size,
                    });
                }
            }
        }
        changed_sixel_image_chunks
    }
}

impl Drop for SixelGrid {
    fn drop(&mut self) {
        if let Some(image_ids) = self.clear() {
            self.reap_images(image_ids);
        }
    }
}

/// Serialized rectangles, each of the image drawn at a size or, with `None`, as it is.
type SixelImageCache = HashMap<(PixelRect, Option<SizeInPixels>), Box<str>>;

#[derive(Debug, Clone)]
struct SixelLimits {
    image_bytes: usize,
    // Each source reserves one live image and one completed-frame snapshot.
    images: usize,
    cache_bytes: usize,
    cache_entries: usize,
}

impl Default for SixelLimits {
    fn default() -> Self {
        Self {
            image_bytes: 320 * 1024 * 1024,
            images: 1_000,
            cache_bytes: 16 * 1024 * 1024,
            cache_entries: 4_096,
        }
    }
}

#[derive(Debug, Clone)]
struct StoredSixelImage {
    image: Rc<Raster>,
    revision: u64,
    initially_empty: bool,
    cache: SixelImageCache,
    reserved_bytes: usize,
    live_id: usize,
    retained_id: usize,
}

fn image_storage_bytes(image: &SixelImage) -> Option<usize> {
    raster_bytes(&image.pixels, image.color_registers.len())
}

fn raster_bytes(pixels: &Vec<Vec<Pixel>>, registers: usize) -> Option<usize> {
    let mut bytes = size_of::<Raster>().checked_add(2 * size_of::<usize>())?;
    bytes = bytes.checked_add(pixels.capacity().checked_mul(size_of::<Vec<Pixel>>())?)?;
    for row in pixels {
        bytes = bytes.checked_add(row.capacity().checked_mul(size_of::<Pixel>())?)?;
    }
    // Overestimate B-tree node storage per register, even for a one-entry palette.
    bytes.checked_add(registers.checked_mul(256)?)
}

/// The part `rect` of `image` drawn at `size`. Each pixel is the nearest one of the image, so there
/// are no colors that its registers lack.
fn resample(image: &Raster, rect: PixelRect, size: SizeInPixels) -> Vec<Vec<Pixel>> {
    let (height, width) = image.pixel_size();
    let nearest = |at: usize, drawn: usize, own: usize| (2 * at + 1) * own / (2 * drawn);
    let top = rect.y as usize;
    let columns: Vec<_> = (rect.x..(rect.x + rect.width).min(size.width))
        .map(|x| nearest(x, size.width, width))
        .collect();
    let blank = Pixel {
        on: false,
        color: 0,
    };
    (top..(top + rect.height).min(size.height))
        .map(|y| {
            let row = &image.pixels[nearest(y, size.height, height)];
            columns
                .iter()
                .map(|x| row.get(*x).copied().unwrap_or(blank))
                .collect()
        })
        .collect()
}

/// Bounds retained allocations; decoder and serialized output temporaries are separate.
#[derive(Debug, Clone, Default)]
pub struct SixelImageStore {
    sixel_images: HashMap<usize, StoredSixelImage>,
    next_image_id: usize,
    last_revision: u64,
    limits: SixelLimits,
    reserved_bytes: usize,
    reserved_images: usize,
    cache_bytes: usize,
    cache_entries: usize,
}

impl SixelImageStore {
    fn reservations_after_insert(
        &self,
        bytes: usize,
        replaced: &[usize],
    ) -> Option<(usize, usize)> {
        let mut reserved_bytes = self.reserved_bytes;
        let mut reserved_images = self.reserved_images;
        for id in replaced {
            if let Some(old) = self.sixel_images.get(id)
                && !self.sixel_images.contains_key(&old.retained_id)
            {
                reserved_bytes -= old.reserved_bytes;
                reserved_images -= 2;
            }
        }
        reserved_bytes = reserved_bytes.checked_add(bytes)?;
        reserved_images = reserved_images.checked_add(2)?;
        if reserved_bytes > self.limits.image_bytes || reserved_images > self.limits.images {
            return None;
        }
        Some((reserved_bytes, reserved_images))
    }
    fn insert_image(&mut self, image: SixelImage, replaced: &[usize]) -> Option<usize> {
        // Reserve the live allocation and its possible copy-on-write completed frame together.
        let bytes = image_storage_bytes(&image)?.checked_mul(2)?;
        let (reserved_bytes, reserved_images) = self.reservations_after_insert(bytes, replaced)?;
        // Reserve the snapshot ID too, so retaining a completed frame cannot exhaust IDs.
        let image_id = self.next_image_id;
        let next_image_id = image_id.checked_add(2)?;
        for id in replaced {
            self.remove_image(*id);
        }
        self.next_image_id = next_image_id;
        self.reserved_bytes = reserved_bytes;
        self.reserved_images = reserved_images;
        let initially_empty = !image.pixels.iter().flatten().any(|pixel| pixel.on);
        self.last_revision += 1;
        self.sixel_images.insert(
            image_id,
            StoredSixelImage {
                image: Rc::new(Raster::new(image)),
                revision: self.last_revision,
                initially_empty,
                cache: HashMap::new(),
                reserved_bytes: bytes,
                live_id: image_id,
                retained_id: image_id + 1,
            },
        );
        Some(image_id)
    }
    /// Retain the current pixels under a separate ID; release it before retaining another snapshot.
    pub fn retain_image(&mut self, image_id: usize) -> Option<usize> {
        let stored = self.sixel_images.get(&image_id)?;
        if image_id != stored.live_id || self.sixel_images.contains_key(&stored.retained_id) {
            return None;
        }
        let retained_id = stored.retained_id;
        self.sixel_images.insert(
            retained_id,
            StoredSixelImage {
                image: stored.image.clone(),
                revision: stored.revision,
                initially_empty: stored.initially_empty,
                cache: HashMap::new(),
                reserved_bytes: stored.reserved_bytes,
                live_id: stored.live_id,
                retained_id,
            },
        );
        Some(retained_id)
    }
    fn remove_image(&mut self, image_id: usize) {
        if let Some(stored) = self.sixel_images.remove(&image_id) {
            if !self.sixel_images.contains_key(&stored.live_id)
                && !self.sixel_images.contains_key(&stored.retained_id)
            {
                self.reserved_bytes -= stored.reserved_bytes;
                self.reserved_images -= 2;
            }
            self.cache_entries -= stored.cache.len();
            for cached in stored.cache.values() {
                self.cache_bytes -= cached.len();
            }
        }
    }
    fn remove_pixels_from_image(&mut self, image_id: usize, pixel_rect: PixelRect) -> bool {
        let Some(stored) = self.sixel_images.get_mut(&image_id) else {
            return false;
        };
        let has_lit_pixels = stored
            .image
            .pixels
            .iter()
            .skip(pixel_rect.y as usize)
            .take(pixel_rect.height)
            .any(|row| {
                row.iter()
                    .skip(pixel_rect.x)
                    .take(pixel_rect.width)
                    .any(|pixel| pixel.on)
            });
        if !has_lit_pixels {
            // Blank images still need cleanup when text overwrites them.
            return stored.initially_empty;
        }
        for row in Rc::make_mut(&mut stored.image)
            .pixels
            .iter_mut()
            .skip(pixel_rect.y as usize)
            .take(pixel_rect.height)
        {
            for pixel in row.iter_mut().skip(pixel_rect.x).take(pixel_rect.width) {
                pixel.on = false;
            }
        }
        self.last_revision += 1;
        stored.revision = self.last_revision;
        stored.cache.retain(|(cached_rect, drawn_size), cached| {
            if drawn_size.is_none() && cached_rect.intersecting_rect(&pixel_rect).is_none() {
                true
            } else {
                self.cache_bytes -= cached.len();
                self.cache_entries -= 1;
                false
            }
        });
        stored.cache.shrink_to_fit();
        true
    }
    /// Names the pixels an image has now. No other pixels in this store ever have the same
    /// revision, but an image and its retained snapshot share one until either changes.
    pub fn revision(&self, image_id: usize) -> Option<u64> {
        self.sixel_images
            .get(&image_id)
            .map(|stored| stored.revision)
    }
    pub fn image_size(&self, image_id: usize) -> Option<SizeInPixels> {
        let (height, width) = self.sixel_images.get(&image_id)?.image.pixel_size();
        Some(SizeInPixels { width, height })
    }
    pub fn serialize_image(
        &mut self,
        image_id: usize,
        pixel_x: usize,
        pixel_y: usize,
        pixel_width: usize,
        pixel_height: usize,
    ) -> Option<String> {
        let rect = PixelRect::new(pixel_x, pixel_y, pixel_height, pixel_width);
        self.serialize(image_id, rect, None)
    }
    /// The pixels a chunk shows, at the size its image is drawn at.
    pub fn serialize_chunk(&mut self, chunk: &SixelImageChunk) -> Option<String> {
        let rect = PixelRect::new(
            chunk.sixel_image_pixel_x,
            chunk.sixel_image_pixel_y,
            chunk.sixel_image_pixel_height,
            chunk.sixel_image_pixel_width,
        );
        self.serialize(chunk.sixel_image_id, rect, chunk.drawn_size)
    }
    fn serialize(
        &mut self,
        image_id: usize,
        rect: PixelRect,
        drawn_size: Option<SizeInPixels>,
    ) -> Option<String> {
        let stored = self.sixel_images.get_mut(&image_id)?;
        let key = (rect, drawn_size);
        if let Some(cached_image) = stored.cache.get(&key) {
            return Some(cached_image.to_string());
        }
        let serialized_image = match drawn_size {
            Some(size) => {
                let part = resample(&stored.image, rect, size);
                let width = part.first().map_or(0, Vec::len);
                stored
                    .image
                    .serialize(&part, PixelRect::new(0, 0, part.len(), width))
            },
            None => stored.image.serialize(&stored.image.pixels, rect),
        };
        if let Some(bytes) = self.cache_bytes.checked_add(serialized_image.len())
            && bytes <= self.limits.cache_bytes
            && self.cache_entries < self.limits.cache_entries
        {
            stored
                .cache
                .insert(key, serialized_image.clone().into_boxed_str());
            self.cache_bytes = bytes;
            self.cache_entries += 1;
        }
        Some(serialized_image)
    }
    pub fn image_count(&self) -> usize {
        self.sixel_images.len()
    }
}

#[cfg(test)]
#[path = "./unit/sixel_tests.rs"]
mod sixel_tests;
