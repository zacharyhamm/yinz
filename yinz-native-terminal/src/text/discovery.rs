use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use crate::text::font::FaceRequest;
#[cfg(test)]
use crate::text::font::FaceStyle;

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
mod scan;

#[cfg(not(any(target_os = "macos", windows)))]
mod fontconfig;

#[cfg(not(any(target_os = "macos", windows)))]
use fontconfig::Fontconfig as Backend;
#[cfg(any(target_os = "macos", windows))]
use scan::Scanner as Backend;

static BACKEND: OnceLock<Mutex<Backend>> = OnceLock::new();

// The isolated Linux window fixture can route named lookups through the scanner.
#[cfg(all(test, target_os = "linux"))]
static TEST_SCANNER: OnceLock<Mutex<scan::Scanner>> = OnceLock::new();

// Serialize scans with each other, never with lookups. Drop the retired database
// on the scanning thread after releasing the lookup lock.
fn refresh<B>(slot: &OnceLock<Mutex<B>>, load: impl FnOnce() -> Option<B>) -> bool {
    static SCAN: Mutex<()> = Mutex::new(());
    let _scan = SCAN.lock().unwrap_or_else(|error| error.into_inner());
    let Some(backend) = load() else { return false };
    if let Some(existing) = slot.get() {
        let Ok(mut current) = existing.lock() else {
            report!("the font discovery mutex was poisoned");
            return false;
        };
        let old = std::mem::replace(&mut *current, backend);
        drop(current);
        drop(old);
    } else {
        return slot.set(Mutex::new(backend)).is_ok();
    }
    true
}

#[derive(Clone, Copy)]
pub struct Discovery(&'static Mutex<Backend>);

impl Discovery {
    pub fn open() -> Option<Self> {
        // A failed first open is retried only on reload, never by zoom or pane sizing.
        static INITIAL: std::sync::Once = std::sync::Once::new();
        INITIAL.call_once(|| {
            if BACKEND.get().is_none() {
                refresh(&BACKEND, Backend::load);
            }
        });
        BACKEND.get().map(Discovery)
    }

    pub(crate) fn refresh() -> bool {
        refresh(&BACKEND, Backend::load)
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn refresh_scanner(directory: &std::path::Path) -> bool {
        refresh(&TEST_SCANNER, || scan::Scanner::synthetic(directory))
    }

    pub fn match_codepoint(
        &self,
        request: impl Into<FaceRequest>,
        character: char,
    ) -> Option<(PathBuf, u32)> {
        let request = request.into();
        match self.0.lock().as_deref_mut() {
            Ok(backend) => backend.match_codepoint(request, character),
            Err(_) => {
                report!("the font discovery mutex was poisoned");
                None
            },
        }
    }

    pub fn match_family(
        &self,
        family: &str,
        request: impl Into<FaceRequest>,
    ) -> Option<(PathBuf, u32)> {
        let request = request.into();
        #[cfg(all(test, target_os = "linux"))]
        if let Some(scanner) = TEST_SCANNER.get() {
            return scanner.lock().unwrap().match_family(family, request);
        }
        match self.0.lock() {
            Ok(backend) => backend.match_family(family, request),
            Err(_) => {
                report!("the font discovery mutex was poisoned");
                None
            },
        }
    }

    pub fn match_emoji(&self, character: char) -> Option<(PathBuf, u32)> {
        match self.0.lock() {
            Ok(backend) => backend.match_emoji(character),
            Err(_) => {
                report!("the font discovery mutex was poisoned");
                None
            },
        }
    }

    pub fn monospace_families(&self) -> Vec<String> {
        match self.0.lock() {
            Ok(backend) => backend.monospace_families(),
            Err(_) => {
                report!("the font discovery mutex was poisoned");
                Vec::new()
            },
        }
    }

    #[cfg(test)]
    pub fn synthetic(directory: &std::path::Path) -> Option<Self> {
        Backend::synthetic(directory)
            .map(|backend| Discovery(Box::leak(Box::new(Mutex::new(backend)))))
    }
}

#[cfg(test)]
#[path = "unit/discovery_tests.rs"]
mod tests;
