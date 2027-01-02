use super::parser::{DecodedImage, KittyError, KittyErrorCode, KittyFormat};
use crate::parallel;
use crate::sixel::PixelRect;
use bytes::{Bytes, BytesMut};
use flate2::{Compress, Compression, FlushCompress, Status};
use rustc_hash::FxHashMap;
use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::rc::Rc;

pub const DEFAULT_KITTY_STORE_QUOTA_BYTES: usize = 335_544_320;

/// Fitted rasters may use this part of the quota's size, in addition to the quota.
const FITTED_QUOTA_DIVISOR: usize = 2;

/// Below this size it is cheaper to compress images individually.
const COMPRESSION_BLOCK_BYTES: usize = 512 * 1024;

pub type InternalImageId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScaledImageKey {
    pub source: PixelRect,
    pub size: (usize, usize),
}

impl ScaledImageKey {
    fn byte_len(self) -> Option<usize> {
        self.size
            .0
            .checked_mul(self.size.1)?
            .checked_mul(4)
            .filter(|bytes| *bytes <= isize::MAX as usize)
    }
}

/// One frame of an image's animation, beyond the root frame.
///
/// Spec, "Animation": frames are numbered from 1 and "the first frame is the base image", so this
/// is frame 2 and up. Every frame covers the whole image, the same size as the root, however small
/// the rectangle the client sent to build it.
#[derive(Debug, Clone, PartialEq)]
pub struct KittyFrame {
    /// Milliseconds to wait before moving to the next frame. Negative marks a gapless frame: base
    /// data for later frames that is never displayed on its own.
    pub gap_ms: i32,
    pub rgba: Bytes,
}

/// Spec, "Animation": the default gap for a frame a client adds without saying otherwise. The root
/// frame's default is zero instead.
pub const DEFAULT_FRAME_GAP_MS: i32 = 40;

/// Reserve the entire display raster up front, but let a window sample the smaller
/// original. A host needing expanded pixels materializes them once, within that reservation.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum ScaledRaster {
    Ready(Bytes),
    Upscale {
        len: usize,
        // A synchronized update can change the displayed frame before a repaint
        // needs the old one. Keep its source until we exchange it for the raster.
        source: RefCell<Bytes>,
        pixels: OnceCell<Bytes>,
    },
}

impl ScaledRaster {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Ready(bytes) => bytes.len(),
            Self::Upscale { len, .. } => *len,
        }
    }
    fn pixels(&self, image: &KittyImage, key: ScaledImageKey) -> &Bytes {
        match self {
            Self::Ready(bytes) => bytes,
            Self::Upscale { source, pixels, .. } => pixels.get_or_init(|| {
                Bytes::from(super::grid_state::scale_rgba(
                    &source.take(),
                    image.width as usize,
                    image.height as usize,
                    key.size.0,
                    key.size.1,
                ))
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct KittyImage {
    /// Immutable frames let a native-size placement or a locked repaint keep a
    /// snapshot without copying the whole image. Each still counts against quota.
    pub rgba: Bytes,
    pub width: u32,
    pub height: u32,
    pub(super) scaled_variants: HashMap<ScaledImageKey, ScaledRaster>,
    /// Frames 2..=n. Frame 1 is [`Self::rgba`], the root image, so this is empty for the still
    /// image that every transmission starts as.
    pub frames: Vec<KittyFrame>,
    /// The root frame's own gap. Unlike the frames a client adds, it defaults to zero.
    pub root_frame_gap_ms: i32,
    /// Which frame is displayed, 1-based, so 1 is the root image. Nothing advances this on its own
    /// — this terminal has no playback clock, so it moves only when a client sends `a=a,c=<n>`.
    pub current_frame: usize,
    /// `a=a,s=`: 1 stopped, 2 running while waiting for more frames, 3 running normally. Recorded
    /// so a client can read its own state back, and inert without a clock.
    pub animation_state: u32,
    /// `a=a,v=`: how many times the animation should loop.
    pub animation_loop_count: u32,
}

impl KittyImage {
    /// The pixels of frame `frame_number`, 1-based, or `None` if there is no such frame.
    pub fn frame_rgba(&self, frame_number: u32) -> Option<&[u8]> {
        self.frame_pixels(frame_number).map(AsRef::as_ref)
    }
    pub(super) fn frame_pixels(&self, frame_number: u32) -> Option<&Bytes> {
        match frame_number {
            0 => None,
            1 => Some(&self.rgba),
            n => self.frames.get(n as usize - 2).map(|frame| &frame.rgba),
        }
    }
    /// How many frames the image has, counting the root.
    pub fn frame_count(&self) -> u32 {
        self.frames.len() as u32 + 1
    }
    /// The pixels currently displayed, which is the root image unless a client has moved the
    /// animation on with `a=a,c=<n>`.
    pub fn displayed_rgba(&self) -> &[u8] {
        self.displayed_pixels()
    }
    fn displayed_pixels(&self) -> &Bytes {
        self.frame_pixels(self.current_frame as u32)
            .unwrap_or(&self.rgba)
    }
    fn frame_bytes(&self) -> usize {
        self.frames.iter().map(|frame| frame.rgba.len()).sum()
    }
}

/// A synchronized frame can still display an image after its last
/// placement was deleted. Track that on the image itself so locking
/// and unlocking a tiled surface need no extra set of image IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameProtection {
    Unlocked,
    ScaledOnly,
    IncludeOriginal,
}

#[derive(Debug, Clone)]
struct StoredImage {
    image: KittyImage,
    refcount: usize,
    lru_stamp: u64,
    base64_cache: HashMap<Option<ScaledImageKey>, Rc<String>>,
    /// Copies of an image drawn at its own size, in the cells of a frame that has others than its
    /// grid. The image can be drawn without them, so they are not in `total_bytes` and never
    /// take the room of an image; see [`KittyImageStore::fit_rasters`].
    fitted: HashMap<ScaledImageKey, ScaledRaster>,
    /// Nobody sees this image, so its fitted rasters can go when one that is seen needs the room.
    fitted_is_hidden: bool,
    raster_revision: u64,
    pending_invalidation: bool,
    protection: FrameProtection,
    completed_rgba: Option<Bytes>,
}

impl StoredImage {
    fn new(rgba: Vec<u8>, (width, height): (u32, u32), lru_stamp: u64) -> Self {
        StoredImage {
            image: KittyImage {
                // Bytes keeps a Vec's spare capacity, but quota only counts the pixels.
                rgba: rgba.into_boxed_slice().into(),
                width,
                height,
                scaled_variants: HashMap::new(),
                frames: Vec::new(),
                root_frame_gap_ms: 0,
                current_frame: 1,
                animation_state: 0,
                animation_loop_count: 0,
            },
            refcount: 0,
            lru_stamp,
            base64_cache: HashMap::new(),
            fitted: HashMap::new(),
            fitted_is_hidden: false,
            raster_revision: 0,
            pending_invalidation: false,
            protection: FrameProtection::Unlocked,
            completed_rgba: None,
        }
    }
    fn variant(&self, key: ScaledImageKey) -> Option<&ScaledRaster> {
        let required = self.image.scaled_variants.get(&key);
        required.or_else(|| self.fitted.get(&key))
    }
    fn raster(&self, key: ScaledImageKey) -> Option<&Bytes> {
        Some(self.variant(key)?.pixels(&self.image, key))
    }
    fn pixels_to_encode(&self, variant: Option<ScaledImageKey>) -> Option<&Bytes> {
        match variant {
            Some(key) => self.raster(key),
            None => Some(
                self.completed_rgba
                    .as_ref()
                    .unwrap_or_else(|| self.image.displayed_pixels()),
            ),
        }
    }
    fn fitted_bytes(&self) -> usize {
        self.fitted.values().map(ScaledRaster::len).sum()
    }
}

#[derive(Debug, Clone)]
pub struct KittyImageStore {
    // These IDs are sequential store allocations, never client-selected keys.
    images: FxHashMap<InternalImageId, StoredImage>,
    next_image_id: InternalImageId,
    next_lru_stamp: u64,
    quota_bytes: usize,
    total_bytes: usize,
    fitted_bytes: usize,
    next_placement_uid: u64,
    /// Data deleted or replaced inside a synchronized update. Only the output of the last
    /// completed frame can still name it. It uses spare store quota until the next render.
    retired: BTreeMap<InternalImageId, StoredImage>,
}

impl Default for KittyImageStore {
    fn default() -> Self {
        Self::with_quota(DEFAULT_KITTY_STORE_QUOTA_BYTES)
    }
}

impl KittyImageStore {
    pub fn with_quota(quota_bytes: usize) -> Self {
        KittyImageStore {
            images: FxHashMap::default(),
            next_image_id: 1,
            next_lru_stamp: 0,
            quota_bytes,
            total_bytes: 0,
            fitted_bytes: 0,
            next_placement_uid: 1,
            retired: BTreeMap::new(),
        }
    }
    /// Add the images `ids` of `other` with their ids and sizes, but blank and without the frames
    /// of an animation. That is all a grid needs to tell how many cells an image takes up. The
    /// zeroed pages of a blank one cost nothing until something reads them.
    pub(super) fn add_blank_images(
        &mut self,
        other: &Self,
        ids: impl Iterator<Item = InternalImageId>,
    ) {
        self.next_image_id = self.next_image_id.max(other.next_image_id);
        self.next_placement_uid = self.next_placement_uid.max(other.next_placement_uid);
        for id in ids {
            // The grid names its last anonymous image twice.
            let stored = other.images.get(&id);
            let Some(stored) = stored.filter(|_| !self.images.contains_key(&id)) else {
                continue;
            };
            let image = &stored.image;
            let mut blank = StoredImage::new(
                vec![0; image.rgba.len()],
                (image.width, image.height),
                stored.lru_stamp,
            );
            blank.refcount = stored.refcount;
            self.next_lru_stamp = self.next_lru_stamp.max(stored.lru_stamp);
            self.total_bytes += image.rgba.len();
            self.images.insert(id, blank);
        }
    }
    pub fn next_placement_uid(&mut self) -> u64 {
        let uid = self.next_placement_uid;
        self.next_placement_uid += 1;
        uid
    }
    pub fn store_image(&mut self, image: DecodedImage) -> Result<InternalImageId, KittyError> {
        self.store_image_replacing(image, None)
    }
    pub fn replace_image(
        &mut self,
        old_id: InternalImageId,
        image: DecodedImage,
    ) -> Result<InternalImageId, KittyError> {
        self.store_image_replacing(image, Some(old_id))
    }
    fn store_image_replacing(
        &mut self,
        image: DecodedImage,
        old_id: Option<InternalImageId>,
    ) -> Result<InternalImageId, KittyError> {
        let (rgba, width, height) = Self::normalize_to_rgba(image);
        let size = rgba.len();
        // A replacement may reclaim the old pixels, frames and scaled variants. Its base64 cache
        // is deliberately not credited: make_room may discard caches before deciding whether the
        // replacement fits.
        let replaced_bytes = old_id
            .and_then(|old_id| self.images.get(&old_id))
            .map(Self::stored_image_data_bytes)
            .unwrap_or(0);
        if !self.make_room(size.saturating_sub(replaced_bytes), old_id) {
            // No amount of eviction can make room for this one, so the client is being told about
            // storage pressure rather than about a malformed command: ENOSPC says "retry smaller"
            // where EINVAL would say "fix your control data".
            return Err(Self::quota_error("image exceeds storage quota"));
        }
        if let Some(old_id) = old_id {
            self.remove_with_reservation(old_id, size);
        }
        let id = self.next_image_id;
        self.next_image_id += 1;
        let lru_stamp = self.bump_lru();
        self.images
            .insert(id, StoredImage::new(rgba, (width, height), lru_stamp));
        self.total_bytes += size;
        Ok(id)
    }
    pub fn get(&self, id: InternalImageId) -> Option<&KittyImage> {
        self.images.get(&id).map(|stored| &stored.image)
    }
    fn for_output(&self, id: InternalImageId) -> Option<&StoredImage> {
        self.images.get(&id).or_else(|| self.retired.get(&id))
    }
    /// Resolve the pixels of a rendered chunk, including a repaint during synchronized output.
    pub fn raster_for_output(
        &self,
        id: InternalImageId,
        variant: Option<ScaledImageKey>,
        can_upscale: bool,
    ) -> Option<(u32, u32, &[u8])> {
        let stored = self.for_output(id)?;
        let image = &stored.image;
        let Some(key) = variant else {
            return Some((image.width, image.height, stored.pixels_to_encode(None)?));
        };
        let raster = stored.variant(key)?;
        if can_upscale
            && !stored.pending_invalidation
            && matches!(raster, ScaledRaster::Upscale { .. })
        {
            return Some((image.width, image.height, image.displayed_rgba()));
        }
        Some((
            key.size.0 as u32,
            key.size.1 as u32,
            raster.pixels(image, key),
        ))
    }
    pub fn raster_revision(&self, id: InternalImageId) -> Option<u64> {
        self.for_output(id).map(|stored| stored.raster_revision)
    }
    pub fn has_scaled_variant(&self, id: InternalImageId, key: ScaledImageKey) -> bool {
        self.for_output(id)
            .and_then(|stored| stored.variant(key))
            .is_some()
    }
    pub fn scaled_variant(&self, id: InternalImageId, key: ScaledImageKey) -> Option<&[u8]> {
        self.for_output(id)
            .and_then(|stored| stored.raster(key))
            .map(AsRef::as_ref)
    }
    /// Keep the fitted rasters that `drawn` names and drop the others of `images`, then make
    /// those that are missing and that there is room for.
    pub(super) fn fit_rasters(
        &mut self,
        images: impl Iterator<Item = InternalImageId>,
        kept: &HashSet<(InternalImageId, Option<ScaledImageKey>)>,
        drawn: &[(InternalImageId, ScaledImageKey)],
    ) {
        if self.fitted_bytes > 0 {
            let drawn: HashSet<_> = drawn.iter().copied().collect();
            for id in images {
                self.retain_fitted(id, |key| {
                    drawn.contains(&(id, key)) || kept.contains(&(id, Some(key)))
                });
                if let Some(stored) = self.images.get_mut(&id) {
                    stored.fitted_is_hidden = false;
                }
            }
        }
        for &(id, key) in drawn {
            if self.has_scaled_variant(id, key) {
                continue;
            }
            let pixels = key
                .byte_len()
                .filter(|bytes| self.make_fitted_room(*bytes))
                .and_then(|_| self.scaled_variant_pixels(id, key));
            if let Some(pixels) = pixels
                && let Some(stored) = self.images.get_mut(&id)
            {
                self.fitted_bytes += pixels.len();
                stored.fitted.insert(key, pixels);
                stored.fitted_is_hidden = false;
            }
        }
    }
    /// Offer the fitted rasters of images that nobody sees to those that somebody does. An image
    /// has them back once it is fitted again.
    pub(super) fn hide_fitted(&mut self, images: impl Iterator<Item = InternalImageId>) {
        if self.fitted_bytes == 0 {
            return;
        }
        for id in images {
            if let Some(stored) = self.images.get_mut(&id) {
                stored.fitted_is_hidden = true;
            }
        }
    }
    /// Make room for a fitted raster, at the cost of hidden ones alone and only if that is enough.
    fn make_fitted_room(&mut self, incoming_bytes: usize) -> bool {
        let quota = self.quota_bytes / FITTED_QUOTA_DIVISOR;
        let has_room = |fitted: usize| incoming_bytes <= quota.saturating_sub(fitted);
        if has_room(self.fitted_bytes) {
            return true;
        }
        // A locked frame can still display an image of a grid that is hidden.
        let mut hidden: Vec<_> = self
            .images
            .iter()
            .filter(|(_, stored)| {
                stored.fitted_is_hidden && stored.protection == FrameProtection::Unlocked
            })
            .map(|(id, stored)| (stored.lru_stamp, *id, stored.fitted_bytes()))
            .collect();
        let reclaimable: usize = hidden.iter().map(|(.., bytes)| bytes).sum();
        if !has_room(self.fitted_bytes - reclaimable) {
            return false;
        }
        hidden.sort_unstable();
        for (_, id, _) in hidden {
            if has_room(self.fitted_bytes) {
                break;
            }
            self.retain_fitted(id, |_| false);
        }
        true
    }
    fn retain_fitted(&mut self, id: InternalImageId, keep: impl Fn(ScaledImageKey) -> bool) {
        let Some(stored) = self.images.get_mut(&id) else {
            return;
        };
        let StoredImage {
            image,
            fitted,
            base64_cache,
            ..
        } = stored;
        fitted.retain(|key, bytes| {
            if keep(*key) {
                return true;
            }
            self.fitted_bytes -= bytes.len();
            if !image.scaled_variants.contains_key(key)
                && let Some(encoded) = base64_cache.remove(&Some(*key))
            {
                self.total_bytes -= encoded.len();
            }
            false
        });
    }
    /// Rebuild a raster invalidated by an animation frame change using its complete pixel key.
    pub fn ensure_scaled_variant(&mut self, id: InternalImageId, key: ScaledImageKey) -> bool {
        if self.has_scaled_variant(id, key) {
            return true;
        }
        if !self.images.contains_key(&id) {
            return false;
        }
        let Some(incoming) = key.byte_len() else {
            return false;
        };
        if !self.make_room(incoming, Some(id)) {
            return false;
        }
        let Some(bytes) = self.scaled_variant_pixels(id, key) else {
            return false;
        };
        self.insert_variant(id, key, bytes)
    }
    fn scaled_variant_pixels(
        &self,
        id: InternalImageId,
        key: ScaledImageKey,
    ) -> Option<ScaledRaster> {
        let image = self.get(id)?;
        let source = key.source;
        let (width, height) = (image.width as usize, image.height as usize);
        let cropped = if source == PixelRect::new(0, 0, height, width) {
            if key.size != (width, height)
                && key.size.0 >= width
                && key.size.1 >= height
                && width > 0
                && height > 0
                && u32::try_from(key.size.0).is_ok()
                && u32::try_from(key.size.1).is_ok()
            {
                return Some(ScaledRaster::Upscale {
                    len: key.byte_len()?,
                    source: RefCell::new(image.displayed_pixels().clone()),
                    pixels: OnceCell::new(),
                });
            }
            image.displayed_pixels().clone()
        } else {
            Bytes::from(super::grid_state::crop_rgba(
                image.displayed_rgba(),
                width,
                height,
                source.x,
                source.y as usize,
                source.width,
                source.height,
            ))
        };
        // An explicit cell size still needs a variant for resizes, but often
        // the application has already drawn exactly the requested pixels.
        if key.size == (source.width, source.height) {
            return Some(ScaledRaster::Ready(cropped));
        }
        Some(ScaledRaster::Ready(Bytes::from(
            super::grid_state::scale_rgba(
                &cropped,
                source.width,
                source.height,
                key.size.0,
                key.size.1,
            ),
        )))
    }
    /// Commit the post-placement live keys and its required raster only after they fit.
    pub(super) fn retain_scaled_variants(
        &mut self,
        id: InternalImageId,
        live: &HashSet<ScaledImageKey>,
        required: Option<ScaledImageKey>,
    ) -> bool {
        let Some(stored) = self.images.get(&id) else {
            return false;
        };
        let obsolete_pixels: usize = stored
            .image
            .scaled_variants
            .iter()
            .filter(|(key, _)| !live.contains(key))
            .map(|(_, bytes)| bytes.len())
            .sum();
        let obsolete_caches: usize = stored
            .base64_cache
            .iter()
            .filter(|(key, _)| key.is_some_and(|key| !live.contains(&key)))
            .map(|(_, bytes)| bytes.len())
            .sum();
        let required = required.filter(|key| !stored.image.scaled_variants.contains_key(key));
        let incoming = match required {
            Some(key) => match key.byte_len() {
                Some(bytes) => bytes,
                None => return false,
            },
            None => 0,
        };
        let extra = incoming.saturating_sub(obsolete_pixels + obsolete_caches);
        if !self.has_room(extra) {
            // Preflight before make_room drops caches, so a failed placement keeps its encodings.
            let disposable: usize = self
                .images
                .iter()
                .map(|(other_id, stored)| {
                    if *other_id != id
                        && stored.refcount == 0
                        && stored.protection == FrameProtection::Unlocked
                    {
                        Self::stored_image_bytes(stored)
                    } else {
                        Self::base64_cache_bytes(stored)
                    }
                })
                .sum::<usize>()
                + self
                    .retired
                    .values()
                    .map(Self::stored_image_bytes)
                    .sum::<usize>();
            if incoming.saturating_sub(obsolete_pixels)
                > self
                    .quota_bytes
                    .saturating_sub(self.total_bytes - disposable)
            {
                return false;
            }
            // make_room may discard the obsolete caches itself, so only credit pixels here.
            if !self.make_room(incoming.saturating_sub(obsolete_pixels), Some(id)) {
                return false;
            }
        }
        let staged = match required {
            Some(key) => match self.scaled_variant_pixels(id, key) {
                Some(bytes) => Some((key, bytes)),
                None => return false,
            },
            None => None,
        };
        let Some(stored) = self.images.get_mut(&id) else {
            return false;
        };
        let mut removed = 0;
        stored.image.scaled_variants.retain(|key, bytes| {
            if live.contains(key) {
                true
            } else {
                removed += bytes.len();
                false
            }
        });
        stored.base64_cache.retain(|key, bytes| {
            if key.is_some_and(|key| !live.contains(&key)) {
                removed += bytes.len();
                false
            } else {
                true
            }
        });
        if let Some((key, bytes)) = staged {
            stored.image.scaled_variants.insert(key, bytes);
        }
        self.total_bytes = self.total_bytes - removed + incoming;
        true
    }
    pub fn touch(&mut self, id: InternalImageId) {
        let lru_stamp = self.bump_lru();
        if let Some(stored) = self.images.get_mut(&id) {
            stored.lru_stamp = lru_stamp;
        }
    }
    pub fn add_placement_ref(&mut self, id: InternalImageId) {
        let lru_stamp = self.bump_lru();
        if let Some(stored) = self.images.get_mut(&id) {
            stored.refcount += 1;
            stored.lru_stamp = lru_stamp;
        }
    }
    pub fn remove_placement_ref(&mut self, id: InternalImageId) {
        if let Some(stored) = self.images.get_mut(&id) {
            stored.refcount = stored.refcount.saturating_sub(1);
        }
    }
    pub fn free(&mut self, id: InternalImageId) {
        let should_remove = match self.images.get_mut(&id) {
            Some(stored) => {
                stored.refcount = stored.refcount.saturating_sub(1);
                stored.refcount == 0
            },
            None => false,
        };
        if should_remove {
            self.remove_entry(id);
        }
    }
    /// A pane may replace many small images in the same pass. Prepare their
    /// missing encodings concurrently, leaving larger rasters to use all the
    /// workers on one image. Fall back to on-demand encoding under quota pressure.
    pub fn prepare_encodings(
        &mut self,
        keys: impl Iterator<Item = (InternalImageId, Option<ScaledImageKey>)>,
    ) -> io::Result<()> {
        let mut seen = HashSet::new();
        let mut batch = Vec::new();
        let mut total = 0;
        for (id, variant) in keys {
            let Some(stored) = self.images.get(&id) else {
                continue;
            };
            if stored.base64_cache.contains_key(&variant) || !seen.insert((id, variant)) {
                continue;
            }
            let Some(bytes) = stored.pixels_to_encode(variant) else {
                continue;
            };
            if bytes.len() > COMPRESSION_BLOCK_BYTES {
                continue;
            }
            // Bound transient worker buffers and leave room for base64
            // even when the pixels barely compress.
            let next = total + bytes.len();
            if next > 16 * 1024 * 1024 || !self.has_room(next * 2) {
                break;
            }
            total = next;
            batch.push((id, variant, bytes.clone(), Ok(String::new())));
        }
        let workers = parallel::workers(total, COMPRESSION_BLOCK_BYTES).min(batch.len());
        if workers > 1 {
            parallel::for_each(batch.iter_mut(), workers, |(_, _, bytes, result)| {
                *result = encode_pixels(bytes);
            });
            for (id, variant, _, result) in batch {
                self.cache_encoding(id, variant, result?);
            }
        }
        Ok(())
    }
    pub fn zlib_base64_for(
        &mut self,
        id: InternalImageId,
        variant: Option<ScaledImageKey>,
    ) -> io::Result<Option<Rc<String>>> {
        let Some(stored) = self.for_output(id) else {
            return Ok(None);
        };
        if let Some(cached) = stored.base64_cache.get(&variant) {
            return Ok(Some(cached.clone()));
        }
        let Some(bytes) = stored.pixels_to_encode(variant) else {
            return Ok(None);
        };
        let encoded = encode_pixels(bytes)?;
        Ok(Some(self.cache_encoding(id, variant, encoded)))
    }
    fn cache_encoding(
        &mut self,
        id: InternalImageId,
        variant: Option<ScaledImageKey>,
        encoded: String,
    ) -> Rc<String> {
        let encoded = Rc::new(encoded);
        // This cache is an optimization, not image data. Do not evict or reject anything merely
        // to retain a second representation of pixels that can be encoded again later.
        if self.has_room(encoded.len())
            && let Some(stored) = self.images.get_mut(&id)
        {
            stored.base64_cache.insert(variant, encoded.clone());
            self.total_bytes += encoded.len();
        }
        encoded
    }
    /// Cache the raster for a scaled placement. Returns `false` without replacing the previous
    /// raster when the new one cannot fit.
    pub fn add_scaled_variant(
        &mut self,
        id: InternalImageId,
        key: ScaledImageKey,
        bytes: impl Into<Bytes>,
    ) -> bool {
        self.insert_variant(id, key, ScaledRaster::Ready(bytes.into()))
    }
    fn insert_variant(
        &mut self,
        id: InternalImageId,
        key: ScaledImageKey,
        bytes: ScaledRaster,
    ) -> bool {
        let old_len = match self.images.get(&id) {
            Some(stored) => stored
                .image
                .scaled_variants
                .get(&key)
                .map(ScaledRaster::len)
                .unwrap_or(0),
            None => return false,
        };
        self.remove_base64_cache(id, Some(key));
        if !self.make_room(bytes.len().saturating_sub(old_len), Some(id)) {
            return false;
        }
        let lru_stamp = self.bump_lru();
        let new_len = bytes.len();
        let Some(stored) = self.images.get_mut(&id) else {
            return false;
        };
        stored.image.scaled_variants.insert(key, bytes);
        stored.lru_stamp = lru_stamp;
        self.total_bytes = self.total_bytes - old_len + new_len;
        true
    }
    /// Replace a grid's rasters together, crediting obsolete pixels before checking the quota.
    pub(super) fn replace_scaled_variants(
        &mut self,
        replacements: HashMap<InternalImageId, HashSet<ScaledImageKey>>,
    ) -> bool {
        let mut reclaimed = 0;
        let mut incoming = 0usize;
        for (id, variants) in &replacements {
            let Some(stored) = self.images.get(id) else {
                return false;
            };
            reclaimed += stored
                .image
                .scaled_variants
                .values()
                .map(ScaledRaster::len)
                .sum::<usize>();
            for key in variants {
                let Some(bytes) = key.byte_len() else {
                    return false;
                };
                let Some(total) = incoming.checked_add(bytes) else {
                    return false;
                };
                incoming = total;
            }
        }
        // Affected images have placement references or completed-frame protection.
        if !self.make_room(incoming.saturating_sub(reclaimed), None) {
            return false;
        }
        for (id, keys) in replacements {
            let mut variants = HashMap::new();
            for key in keys {
                let pixels = self
                    .images
                    .get_mut(&id)
                    .and_then(|stored| stored.image.scaled_variants.remove(&key))
                    .or_else(|| self.scaled_variant_pixels(id, key));
                if let Some(pixels) = pixels {
                    variants.insert(key, pixels);
                }
            }
            self.remove_all_base64_caches(id);
            if let Some(stored) = self.images.get_mut(&id) {
                stored.image.scaled_variants = variants;
            }
        }
        self.total_bytes = self.total_bytes - reclaimed + incoming;
        true
    }
    /// Update only the changed rectangle. Invalidate derived rasters before
    /// taking ownership so a native-size variant doesn't force a canvas copy.
    /// A locked snapshot or overlapping source still keeps its original bytes.
    pub(super) fn patch_frame(
        &mut self,
        id: InternalImageId,
        frame: u32,
        gap_ms: i32,
        patch: super::grid_state::FramePatch<'_>,
    ) -> Result<Option<u32>, KittyError> {
        let Some(image) = self.get(id) else {
            return Ok(None);
        };
        let stride = image.width as usize;
        if frame as usize == image.current_frame {
            if !patch.changes(image.displayed_rgba(), stride) {
                self.set_frame_gap(id, frame, gap_ms);
                self.touch(id);
                return Ok(Some(frame));
            }
            self.prepare_frame_mutation(id, true, 0, 0)?;
            self.invalidate_rasters(id);
        }
        let Some(stored) = self.images.get_mut(&id) else {
            return Ok(None);
        };
        let image = &mut stored.image;
        let (pixels, gap) = match frame {
            0 => return Ok(None),
            1 => (&mut image.rgba, &mut image.root_frame_gap_ms),
            n => {
                let Some(target) = image.frames.get_mut(n as usize - 2) else {
                    return Ok(None);
                };
                (&mut target.rgba, &mut target.gap_ms)
            },
        };
        let mut canvas = std::mem::take(pixels)
            .try_into_mut()
            .unwrap_or_else(|shared| BytesMut::from(Bytes::from(parallel::copy_pixels(&shared))));
        patch.apply(&mut canvas, stride);
        *pixels = canvas.freeze();
        *gap = gap_ms;
        self.touch(id);
        Ok(Some(frame))
    }

    /// Add `rgba` as a new frame, or replace the pixels of frame `edit` if one is named.
    ///
    /// Returns the 1-based number of the frame written, which for a new frame is the first free
    /// one: the root image is frame 1, so the first frame a client adds is frame 2.
    pub fn write_frame(
        &mut self,
        id: InternalImageId,
        edit: Option<u32>,
        rgba: Vec<u8>,
        gap_ms: i32,
    ) -> Result<Option<u32>, KittyError> {
        let old_len = {
            let stored = match self.images.get(&id) {
                Some(stored) => stored,
                None => return Ok(None),
            };
            match edit {
                Some(1) => stored.image.rgba.len(),
                Some(n) => match n
                    .checked_sub(2)
                    .and_then(|index| stored.image.frames.get(index as usize))
                {
                    Some(frame) => frame.rgba.len(),
                    None => return Ok(None),
                },
                None => 0,
            }
        };
        let displayed_changes = self.images.get(&id).is_some_and(|stored| {
            edit == Some(stored.image.current_frame as u32) && stored.image.displayed_rgba() != rgba
        });
        self.prepare_frame_mutation(id, displayed_changes, rgba.len(), old_len)?;
        let new_len = rgba.len();
        let rgba = Bytes::from(rgba.into_boxed_slice());
        let Some(stored) = self.images.get_mut(&id) else {
            return Ok(None);
        };
        let frame_number = match edit {
            Some(1) => {
                // Editing frame 1 rewrites the root image itself.
                stored.image.rgba = rgba;
                stored.image.root_frame_gap_ms = gap_ms;
                1
            },
            Some(n) => {
                let Some(frame) = stored.image.frames.get_mut(n as usize - 2) else {
                    return Ok(None);
                };
                frame.rgba = rgba;
                frame.gap_ms = gap_ms;
                n
            },
            None => {
                stored.image.frames.push(KittyFrame { gap_ms, rgba });
                stored.image.frames.len() as u32 + 1
            },
        };
        self.total_bytes = self.total_bytes - old_len + new_len;
        if displayed_changes {
            self.invalidate_rasters(id);
        }
        let lru_stamp = self.bump_lru();
        if let Some(stored) = self.images.get_mut(&id) {
            stored.lru_stamp = lru_stamp;
        }
        Ok(Some(frame_number))
    }
    /// Set which frame is displayed. Changing it invalidates every cached raster derived from the
    /// old one — the scaled variants the render path reads and their base64 encodings.
    pub fn set_current_frame(
        &mut self,
        id: InternalImageId,
        frame_number: u32,
    ) -> Result<Option<()>, KittyError> {
        let Some(stored) = self.images.get(&id) else {
            return Ok(None);
        };
        let Some(pixels) = stored.image.frame_rgba(frame_number) else {
            return Ok(None);
        };
        let displayed_changes = stored.image.displayed_rgba() != pixels;
        self.prepare_frame_mutation(id, displayed_changes, 0, 0)?;
        if let Some(stored) = self.images.get_mut(&id) {
            stored.image.current_frame = frame_number as usize;
        }
        if displayed_changes {
            self.invalidate_rasters(id);
        }
        Ok(Some(()))
    }
    pub fn set_frame_gap(
        &mut self,
        id: InternalImageId,
        frame_number: u32,
        gap_ms: i32,
    ) -> Option<()> {
        let stored = self.images.get_mut(&id)?;
        match frame_number {
            0 => None,
            1 => {
                stored.image.root_frame_gap_ms = gap_ms;
                Some(())
            },
            n => {
                stored.image.frames.get_mut(n as usize - 2)?.gap_ms = gap_ms;
                Some(())
            },
        }
    }
    pub fn set_animation_state(
        &mut self,
        id: InternalImageId,
        state: Option<u32>,
        loops: Option<u32>,
    ) {
        if let Some(stored) = self.images.get_mut(&id) {
            if let Some(state) = state {
                stored.image.animation_state = state;
            }
            if let Some(loops) = loops {
                stored.image.animation_loop_count = loops;
            }
        }
    }
    /// Delete frame `frame_number`, or every frame when none is named. The root image is never
    /// removed this way — spec, `d=f`: it deletes "the animation frames" and leaves the image.
    pub fn remove_frames(
        &mut self,
        id: InternalImageId,
        frame_number: Option<u32>,
    ) -> Result<Option<()>, KittyError> {
        let Some(stored) = self.images.get(&id) else {
            return Ok(None);
        };
        let image = &stored.image;
        let (removed_bytes, remaining_count) = match frame_number {
            Some(0) | Some(1) => return Ok(None),
            Some(n) => {
                let Some(frame) = image.frames.get(n as usize - 2) else {
                    return Ok(None);
                };
                (frame.rgba.len(), image.frame_count() as usize - 1)
            },
            None => (image.frame_bytes(), 1),
        };
        let next_current = if image.current_frame > remaining_count {
            1
        } else {
            image.current_frame
        };
        let old_number = match frame_number {
            Some(n) if next_current >= n as usize => next_current + 1,
            _ => next_current,
        };
        let displayed_changes = image.frame_rgba(old_number as u32) != Some(image.displayed_rgba());
        self.prepare_frame_mutation(id, displayed_changes, 0, removed_bytes)?;
        if let Some(stored) = self.images.get_mut(&id) {
            match frame_number {
                Some(n) => {
                    stored.image.frames.remove(n as usize - 2);
                },
                None => stored.image.frames.clear(),
            }
            stored.image.current_frame = next_current;
        }
        self.total_bytes -= removed_bytes;
        if displayed_changes {
            self.invalidate_rasters(id);
        }
        Ok(Some(()))
    }
    // Preserve unscaled completed pixels only across a successful mutation.
    fn prepare_frame_mutation(
        &mut self,
        id: InternalImageId,
        displayed_changes: bool,
        incoming: usize,
        reclaimed: usize,
    ) -> Result<(), KittyError> {
        let snapshot_bytes = self.images.get(&id).map_or(0, |stored| {
            if displayed_changes
                && stored.protection == FrameProtection::IncludeOriginal
                && stored.completed_rgba.is_none()
            {
                stored.image.displayed_rgba().len()
            } else {
                0
            }
        });
        if !self.make_room(
            (incoming + snapshot_bytes).saturating_sub(reclaimed),
            Some(id),
        ) {
            return Err(Self::quota_error("animation frame exceeds storage quota"));
        }
        if snapshot_bytes > 0
            && let Some(stored) = self.images.get_mut(&id)
        {
            stored.completed_rgba = Some(stored.image.displayed_pixels().clone());
            self.total_bytes += snapshot_bytes;
        }
        Ok(())
    }
    fn invalidate_rasters(&mut self, id: InternalImageId) {
        let Some(stored) = self.images.get_mut(&id) else {
            return;
        };
        if stored.protection != FrameProtection::Unlocked {
            stored.pending_invalidation = true;
            return;
        }
        self.total_bytes -= stored
            .image
            .scaled_variants
            .values()
            .map(ScaledRaster::len)
            .sum::<usize>()
            + Self::base64_cache_bytes(stored);
        self.fitted_bytes -= stored.fitted_bytes();
        stored.image.scaled_variants.clear();
        stored.fitted.clear();
        stored.base64_cache.clear();
        stored.raster_revision += 1;
        stored.pending_invalidation = false;
    }
    /// Remove the image outright, whatever its refcount. `d=F` frees the data even while it is on
    /// screen, unlike the refcounted [`Self::free`].
    pub fn remove_image(&mut self, id: InternalImageId) {
        self.remove_entry(id);
    }
    pub fn refcount(&self, id: InternalImageId) -> Option<usize> {
        self.images.get(&id).map(|stored| stored.refcount)
    }
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }
    pub fn image_count(&self) -> usize {
        self.images.len()
    }
    fn bump_lru(&mut self) -> u64 {
        self.next_lru_stamp += 1;
        self.next_lru_stamp
    }
    fn quota_error(message: &str) -> KittyError {
        KittyError {
            code: KittyErrorCode::Enospc,
            message: message.to_owned(),
            image_id: None,
            image_number: None,
            placement_id: None,
            quiet: 0,
        }
    }
    fn base64_cache_bytes(stored: &StoredImage) -> usize {
        stored.base64_cache.values().map(|b64| b64.len()).sum()
    }
    fn stored_image_data_bytes(stored: &StoredImage) -> usize {
        stored.image.rgba.len()
            + stored
                .image
                .scaled_variants
                .values()
                .map(|bytes| bytes.len())
                .sum::<usize>()
            + stored.image.frame_bytes()
            + stored.completed_rgba.as_ref().map_or(0, Bytes::len)
    }
    fn stored_image_bytes(stored: &StoredImage) -> usize {
        Self::stored_image_data_bytes(stored) + Self::base64_cache_bytes(stored)
    }
    pub(super) fn remove_entry(&mut self, id: InternalImageId) {
        self.remove_with_reservation(id, 0);
    }
    fn remove_with_reservation(&mut self, id: InternalImageId, incoming: usize) {
        if let Some(stored) = self.images.remove(&id) {
            if stored.protection != FrameProtection::Unlocked && self.has_room(incoming) {
                self.retired.insert(id, stored);
            } else {
                self.discard(stored);
            }
        }
    }
    fn discard(&mut self, stored: StoredImage) {
        self.total_bytes -= Self::stored_image_bytes(&stored);
        self.fitted_bytes -= stored.fitted_bytes();
    }
    fn has_room(&self, incoming_bytes: usize) -> bool {
        incoming_bytes <= self.quota_bytes.saturating_sub(self.total_bytes)
    }
    pub(super) fn protect_completed_frame_image(&mut self, id: InternalImageId, unscaled: bool) {
        if let Some(stored) = self.images.get_mut(&id) {
            if unscaled {
                stored.protection = FrameProtection::IncludeOriginal;
            } else if stored.protection == FrameProtection::Unlocked {
                stored.protection = FrameProtection::ScaledOnly;
            }
        }
    }
    /// Only surviving images with scaled variants need their placements checked.
    pub(super) fn release_completed_frame_image(&mut self, id: InternalImageId) -> bool {
        if let Some(stored) = self.retired.remove(&id) {
            self.discard(stored);
            return false;
        }
        if let Some(stored) = self.images.get_mut(&id) {
            stored.protection = FrameProtection::Unlocked;
            self.total_bytes -= stored
                .completed_rgba
                .take()
                .map_or(0, |pixels| pixels.len());
            if stored.pending_invalidation {
                self.invalidate_rasters(id);
            } else {
                return !stored.image.scaled_variants.is_empty();
            }
        }
        false
    }
    fn remove_base64_cache(&mut self, id: InternalImageId, variant: Option<ScaledImageKey>) {
        let removed = self
            .images
            .get_mut(&id)
            .and_then(|stored| stored.base64_cache.remove(&variant))
            .map(|encoded| encoded.len())
            .unwrap_or(0);
        self.total_bytes -= removed;
    }
    fn remove_all_base64_caches(&mut self, id: InternalImageId) {
        let removed = match self.images.get_mut(&id) {
            Some(stored) => {
                let removed = Self::base64_cache_bytes(stored);
                stored.base64_cache.clear();
                removed
            },
            None => 0,
        };
        self.total_bytes -= removed;
    }
    fn remove_every_base64_cache(&mut self) {
        let removed: usize = self
            .images
            .values_mut()
            .chain(self.retired.values_mut())
            .map(|stored| {
                let removed = Self::base64_cache_bytes(stored);
                stored.base64_cache.clear();
                removed
            })
            .sum();
        self.total_bytes -= removed;
    }
    /// Make room without ever evicting a displayed image. Base64 encodings are disposable, while
    /// image entries are removed only after a preflight proves that the request can succeed.
    fn make_room(&mut self, incoming_bytes: usize, protected: Option<InternalImageId>) -> bool {
        if incoming_bytes > self.quota_bytes {
            return false;
        }
        if self.has_room(incoming_bytes) {
            return true;
        }
        self.remove_every_base64_cache();
        if self.has_room(incoming_bytes) {
            return true;
        }
        let reclaimable: usize = self
            .images
            .iter()
            .filter(|(id, stored)| {
                stored.refcount == 0
                    && Some(**id) != protected
                    && stored.protection == FrameProtection::Unlocked
            })
            .map(|(_, stored)| stored)
            .chain(self.retired.values())
            .map(Self::stored_image_bytes)
            .sum();
        let bytes_needed = incoming_bytes - self.quota_bytes.saturating_sub(self.total_bytes);
        if reclaimable < bytes_needed {
            return false;
        }
        // A rejected request must leave even a deleted image available for
        // repainting the last completed frame. Reclaim only what we need,
        // starting with the oldest retired image before any live entries.
        while !self.has_room(incoming_bytes) {
            if let Some((_, stored)) = self.retired.pop_first() {
                self.discard(stored);
                continue;
            }
            let candidate = self
                .images
                .iter()
                .filter(|(id, stored)| {
                    stored.refcount == 0
                        && Some(**id) != protected
                        && stored.protection == FrameProtection::Unlocked
                })
                .min_by_key(|(_, stored)| stored.lru_stamp)
                .map(|(id, _)| *id);
            match candidate {
                Some(id) => self.remove_entry(id),
                None => return false,
            }
        }
        true
    }
    /// Turn a decoded payload into the RGBA every raster in the store is held as. Shared by image
    /// transmission and by animation frame loading, which decode identically.
    pub fn normalize_to_rgba(image: DecodedImage) -> (Vec<u8>, u32, u32) {
        match image.format {
            KittyFormat::Rgb24 => (
                super::parser::expand_rgb(&image.bytes),
                image.width,
                image.height,
            ),
            KittyFormat::Rgba32 | KittyFormat::Png => (image.bytes, image.width, image.height),
        }
    }
}

fn encode_pixels(bytes: &[u8]) -> io::Result<String> {
    let workers = parallel::workers(bytes.len(), COMPRESSION_BLOCK_BYTES);
    Ok(base64_simd::STANDARD.encode_to_string(compress_rgba(bytes, workers)?))
}

/// Emit one zlib stream for the host. The first block supplies the header,
/// the last one ends the DEFLATE stream, and a sync flush between blocks
/// lets each worker start at a byte boundary with no dictionary.
fn compress_rgba(bytes: &[u8], workers: usize) -> io::Result<Vec<u8>> {
    if workers == 1 {
        return deflate_block(bytes, true, true);
    }
    let chunks = bytes.chunks(bytes.len().div_ceil(workers));
    let count = chunks.len();
    let mut blocks: Vec<_> = (0..count).map(|_| Ok(Vec::new())).collect();
    parallel::for_each(
        chunks.zip(&mut blocks).enumerate(),
        workers,
        |(i, (chunk, out))| {
            *out = deflate_block(chunk, i == 0, i + 1 == count);
        },
    );
    let blocks = blocks.into_iter().collect::<io::Result<Vec<_>>>()?;
    let len: usize = blocks.iter().map(Vec::len).sum();
    let mut compressed = Vec::with_capacity(len + 4);
    for block in blocks {
        compressed.extend_from_slice(&block);
    }
    // The final worker wrote raw DEFLATE, so supply the checksum for all pixels.
    compressed.extend(simd_adler32::adler32(&bytes).to_be_bytes());
    Ok(compressed)
}

fn deflate_block(bytes: &[u8], first: bool, last: bool) -> io::Result<Vec<u8>> {
    let mut encoder = Compress::new(Compression::fast(), first);
    let flush = if last {
        FlushCompress::Finish
    } else {
        FlushCompress::Sync
    };
    let mut output = Vec::new();
    loop {
        output.reserve(16 * 1024);
        let input = &bytes[encoder.total_in() as usize..];
        let status = encoder.compress_vec(input, &mut output, flush)?;
        if status == Status::StreamEnd
            || (!last
                && encoder.total_in() as usize == bytes.len()
                && output.len() < output.capacity())
        {
            return Ok(output);
        }
    }
}

#[cfg(test)]
#[path = "./unit/store_tests.rs"]
mod store_tests;
