use super::*;
use crate::render::scene::{push_overlay_glyph, Rect};
use std::rc::Rc;
use yinz_client::splash::{StartupArtwork, DURATION, FRAME_INTERVAL};

#[derive(PartialEq)]
struct SceneKey {
    atlas_generation: u64,
    grid: Size,
    size: (u32, u32),
    origin: (i32, i32),
}

pub(super) struct Splash {
    cached: Option<(SceneKey, Rc<RowScene>)>,
    artwork: StartupArtwork,
    started: Option<Instant>,
    next: Option<Instant>,
}

impl Splash {
    pub(super) fn configured(config: &Config, options: &Options) -> Option<Self> {
        Some(Self {
            artwork: StartupArtwork::configured(config, options)?,
            cached: None,
            started: None,
            next: None,
        })
    }

    pub(super) fn presented(&mut self, now: Instant) {
        if self.started.is_none() {
            self.started = Some(now);
            self.next = Some(now + FRAME_INTERVAL);
        }
    }

    pub(super) fn wake_at(&self) -> Option<Instant> {
        self.next
    }

    pub(super) fn invalidate(&mut self) {
        self.cached = None;
    }

    fn scene(
        &mut self,
        now: Instant,
        grid: Size,
        size: (u32, u32),
        origin: (i32, i32),
        cache: &mut GlyphCache,
    ) -> Option<Rc<RowScene>> {
        let elapsed = self
            .started
            .map_or(Duration::ZERO, |start| now.saturating_duration_since(start));
        if elapsed >= DURATION {
            return None;
        }
        let key = SceneKey {
            atlas_generation: cache.generation(),
            grid,
            size,
            origin,
        };
        if let Some((previous, scene)) = &self.cached
            && previous == &key
            && self.next.is_none_or(|next| now < next)
        {
            return Some(Rc::clone(scene));
        }
        let mut scene = RowScene::default();
        let metrics = cache.metrics();
        let background = self.artwork.paint(grid, elapsed, |row, col, ch, color| {
            let x = col as i32 * metrics.width as i32;
            let y = row as i32 * metrics.height as i32;
            // Draw the logo's dots directly so even a font stack without Braille can show it.
            if ('\u{2800}'..='\u{28ff}').contains(&ch) {
                let mask = ch as u8;
                for (index, bit) in [1, 8, 2, 16, 4, 32, 64, 128].into_iter().enumerate() {
                    if mask & bit != 0 {
                        scene.rects.push(Rect {
                            x: x + ((2 * (index as u32 % 2) + 1) * metrics.width / 4) as i32
                                - (metrics.width / 8) as i32,
                            y: y + ((2 * (index as u32 / 2) + 1) * metrics.height / 8) as i32
                                - (metrics.height / 16) as i32,
                            width: (metrics.width / 4).max(1),
                            height: (metrics.height / 8).max(1),
                            color,
                        });
                    }
                }
            } else {
                push_overlay_glyph(&mut scene, cache, ch, 1, (x, y), color);
            }
        })?;
        scene.rects.insert(
            0,
            Rect {
                x: -origin.0,
                y: -origin.1,
                width: size.0,
                height: size.1,
                color: background,
            },
        );
        if let Some(start) = self.started {
            self.next = Some((now + FRAME_INTERVAL).min(start + DURATION));
        }
        let scene = Rc::new(scene);
        self.cached = Some((key, Rc::clone(&scene)));
        Some(scene)
    }
}

impl App {
    pub(super) fn frame_presented(
        &mut self,
        now: Instant,
        showing_splash: bool,
        notice: Option<&RowScene>,
    ) -> Result<()> {
        self.requests
            .prompt_presented(!showing_splash && notice.is_some() && self.swipe.is_none());
        // A tiny surface can swap with no room to show its recovery controls.
        if !showing_splash && notice.is_none_or(|scene| !scene.rects.is_empty()) {
            self.recovery_frame_presented(now);
        }
        if !showing_splash {
            self.remember_host();
        }
        if let Some(splash) = &mut self.splash {
            if showing_splash {
                splash.presented(now);
            }
        } else if self.awaiting_live_presentation
            && !showing_splash
            && (notice.is_none() || self.switch_notice.is_some())
            && self.connection_geometry.received_frame
            && !self.recovery_blocks_input()
        {
            self.awaiting_live_presentation = false;
            if let Some(surfaces) = &self.surfaces {
                surfaces.window.set_ime_allowed(self.startup_allows_input());
            }
            self.send_modifiers_if_ready()?;
        }
        Ok(())
    }

    pub(super) fn splash_scene(
        &mut self,
        now: Instant,
        grid: Option<Size>,
        size: (u32, u32),
        origin: (i32, i32),
    ) -> Option<Rc<RowScene>> {
        self.splash.as_ref()?;
        if self.startup_error.is_some()
            || self.pending_switch.is_some()
            || self.switch_notice.is_some()
            || self.recovery_overlay(now).is_some()
        {
            self.splash = None;
            return None;
        }
        if self.picker.is_some() || self.connecting.is_some() {
            return None;
        }
        let scene = grid.and_then(|grid| {
            self.splash
                .as_mut()?
                .scene(now, grid, size, origin, &mut self.cache)
        });
        if scene.is_none() {
            self.splash = None;
        }
        scene
    }
}
