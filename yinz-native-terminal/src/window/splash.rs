use super::*;
use crate::render::scene::{push_overlay_glyph, Rect};
use std::rc::Rc;
use unicode_width::UnicodeWidthChar;
use yinz_client::screensaver::{Animation, Settings};
use yinz_client::splash::{StartupArtwork, DURATION, FRAME_INTERVAL};

pub(super) fn record_server(message: &ServerToClientMsg, identity: &mut String) {
    if let ServerToClientMsg::Connected {
        server_version,
        server_host,
        ..
    } = message
    {
        *identity = yinz_client::screensaver::server_identity(server_version, server_host);
    }
}

#[derive(PartialEq)]
struct SceneKey {
    atlas_generation: u64,
    grid: Size,
    size: (u32, u32),
    origin: (i32, i32),
}

#[derive(Default)]
struct Frames {
    cached: Option<(SceneKey, Rc<RowScene>)>,
    started: Option<Instant>,
    next: Option<Instant>,
}

pub(super) struct Splash {
    artwork: StartupArtwork,
    frames: Frames,
}

impl Splash {
    pub(super) fn configured(config: &Config, options: &Options) -> Option<Self> {
        Some(Self {
            artwork: StartupArtwork::configured(config, options)?,
            frames: Frames::default(),
        })
    }

    pub(super) fn presented(&mut self, now: Instant) {
        if self.frames.started.is_none() {
            self.frames.started = Some(now);
            self.frames.next = Some(now + FRAME_INTERVAL);
        }
    }

    pub(super) fn wake_at(&self) -> Option<Instant> {
        self.frames.next
    }

    fn scene(
        &mut self,
        now: Instant,
        grid: Size,
        size: (u32, u32),
        origin: (i32, i32),
        cache: &mut GlyphCache,
    ) -> Option<Rc<RowScene>> {
        self.frames
            .scene(now, grid, size, origin, cache, |elapsed, glyph| {
                if elapsed >= DURATION {
                    return None;
                }
                let background = self.artwork.paint(grid, elapsed, glyph)?;
                Some((background, FRAME_INTERVAL.min(DURATION - elapsed)))
            })
    }
}

pub(super) struct Screensaver {
    animation: Animation,
    idle_since: Option<Instant>,
    frames: Frames,
}

impl Screensaver {
    pub(super) fn new(settings: Settings) -> Self {
        Self {
            animation: Animation::new(settings),
            idle_since: None,
            frames: Frames::default(),
        }
    }

    pub(super) fn settings(&self) -> Settings {
        self.animation.settings()
    }

    fn wake_at(&self) -> Option<Instant> {
        self.frames
            .next
            .or_else(|| self.idle_since?.checked_add(self.settings().timeout))
    }

    pub(super) fn reset(&mut self) {
        self.idle_since = None;
        self.frames = Frames::default();
        self.animation.reset();
    }

    pub(super) fn reload(&mut self, settings: Settings) {
        self.animation.reconfigure(settings);
        self.frames.cached = None;
    }
}

impl Frames {
    fn scene(
        &mut self,
        now: Instant,
        grid: Size,
        size: (u32, u32),
        origin: (i32, i32),
        cache: &mut GlyphCache,
        paint: impl FnOnce(
            Duration,
            &mut dyn FnMut(usize, usize, char, [u8; 3]),
        ) -> Option<([u8; 3], Duration)>,
    ) -> Option<Rc<RowScene>> {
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
        let elapsed = self
            .started
            .map_or(Duration::ZERO, |start| now.saturating_duration_since(start));
        let (background, delay) = paint(elapsed, &mut |row, col, ch, color| {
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
                push_overlay_glyph(
                    &mut scene,
                    cache,
                    ch,
                    ch.width().unwrap_or(1) as u32,
                    (x, y),
                    color,
                );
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
        if self.started.is_some() {
            self.next = Some(now + delay);
        }
        let scene = Rc::new(scene);
        self.cached = Some((key, Rc::clone(&scene)));
        Some(scene)
    }
}

impl App {
    pub(super) fn invalidate_artwork(&mut self) {
        if let Some(splash) = &mut self.splash {
            splash.frames.cached = None;
        }
        if let Some(saver) = &mut self.screensaver {
            saver.frames.cached = None;
        }
    }

    pub(super) fn artwork_wake(&self) -> Option<Instant> {
        self.splash
            .as_ref()
            .and_then(Splash::wake_at)
            .or_else(|| self.screensaver.as_ref()?.wake_at())
    }

    pub(super) fn record_activity(&mut self, now: Instant, wakes: bool) -> bool {
        if self.saver_display != SaverDisplay::AwaitingWake {
            if let Some(saver) = &mut self.screensaver
                && let Some(since) = &mut saver.idle_since
            {
                *since = now;
            }
            return false;
        }
        if wakes {
            self.saver_display = SaverDisplay::Waking;
            if let Some(saver) = &mut self.screensaver {
                saver.reset();
            }
            self.pacer.schedule();
        }
        wakes
    }

    pub(super) fn screensaver_scene(
        &mut self,
        now: Instant,
        grid: Option<Size>,
        size: (u32, u32),
        origin: (i32, i32),
        obscured: bool,
    ) -> Option<Rc<RowScene>> {
        let eligible = !obscured
            && self.connection_geometry.received_frame
            && self.args.duration_secs.is_none();
        let saver = self.screensaver.as_mut()?;
        let Some(grid) = grid.filter(|grid| eligible && saver.animation.fits(*grid)) else {
            saver.reset();
            return None;
        };
        // Arm only on a drawable live session. Background renders never postpone it.
        let since = *saver.idle_since.get_or_insert(now);
        if now.saturating_duration_since(since) < saver.settings().timeout {
            // Increasing the timeout can put an active saver back inside its idle delay.
            if saver.frames.started.is_some() {
                saver.frames = Frames::default();
                saver.animation.reset();
            }
            return None;
        }
        saver.frames.started.get_or_insert(now);
        saver.frames.scene(
            now,
            grid,
            size,
            origin,
            &mut self.cache,
            |elapsed, glyph| {
                saver
                    .animation
                    .paint(grid, elapsed, &self.server_identity, glyph)
            },
        )
    }

    pub(super) fn frame_presented(
        &mut self,
        now: Instant,
        showing_artwork: bool,
        notice: Option<&RowScene>,
    ) -> Result<()> {
        self.saver_display = if showing_artwork && self.splash.is_none() {
            SaverDisplay::AwaitingWake
        } else {
            SaverDisplay::Hidden
        };
        self.requests
            .prompt_presented(!showing_artwork && notice.is_some() && self.swipe.is_none());
        // A tiny surface can swap with no room to show its recovery controls.
        if !showing_artwork && notice.is_none_or(|scene| !scene.rects.is_empty()) {
            self.recovery_frame_presented(now);
        }
        if !showing_artwork {
            self.remember_host();
            #[cfg(target_os = "linux")]
            self.pane_apps_presented();
        }
        if let Some(splash) = &mut self.splash {
            if showing_artwork {
                splash.presented(now);
            }
        } else if self.awaiting_live_presentation
            && !showing_artwork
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
