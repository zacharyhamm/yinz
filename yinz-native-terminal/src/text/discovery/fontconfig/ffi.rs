//! The calls into libfontconfig, behind types that own what it allocates.
//!
//! The library is opened at runtime rather than linked, so the terminal still starts (on its
//! embedded fonts) where libfontconfig is missing.

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr::{null_mut, NonNull};

use anyhow::{ensure, Result};

const FC_MATCH_PATTERN: c_int = 0;
const FC_RESULT_MATCH: c_int = 0;
const FC_SET_SYSTEM: c_int = 0;
const FC_SET_APPLICATION: c_int = 1;

type RawConfig = c_void;
type RawPattern = c_void;
type RawCharSet = c_void;
type RawObjectSet = c_void;
type RawStrList = c_void;

#[repr(C)]
struct RawFontSet {
    nfont: c_int,
    sfont: c_int,
    fonts: *mut *mut RawPattern,
}

/// The functions of a loaded library, which stays loaded for as long as this value.
pub(super) struct Api {
    config_get_fonts: unsafe extern "C" fn(*mut RawConfig, c_int) -> *const RawFontSet,
    config_get_files: unsafe extern "C" fn(*mut RawConfig) -> *mut RawStrList,
    str_list_next: unsafe extern "C" fn(*mut RawStrList) -> *mut u8,
    str_list_done: unsafe extern "C" fn(*mut RawStrList),
    config_destroy: unsafe extern "C" fn(*mut RawConfig),
    init_load_config_and_fonts: unsafe extern "C" fn() -> *mut RawConfig,
    pattern_create: unsafe extern "C" fn() -> *mut RawPattern,
    pattern_destroy: unsafe extern "C" fn(*mut RawPattern),
    pattern_add_string: unsafe extern "C" fn(*mut RawPattern, *const c_char, *const u8) -> c_int,
    pattern_add_integer: unsafe extern "C" fn(*mut RawPattern, *const c_char, c_int) -> c_int,
    pattern_add_bool: unsafe extern "C" fn(*mut RawPattern, *const c_char, c_int) -> c_int,
    pattern_add_charset:
        unsafe extern "C" fn(*mut RawPattern, *const c_char, *const RawCharSet) -> c_int,
    pattern_get_string:
        unsafe extern "C" fn(*const RawPattern, *const c_char, c_int, *mut *mut u8) -> c_int,
    pattern_get_integer:
        unsafe extern "C" fn(*const RawPattern, *const c_char, c_int, *mut c_int) -> c_int,
    pattern_get_charset: unsafe extern "C" fn(
        *const RawPattern,
        *const c_char,
        c_int,
        *mut *mut RawCharSet,
    ) -> c_int,
    charset_create: unsafe extern "C" fn() -> *mut RawCharSet,
    charset_destroy: unsafe extern "C" fn(*mut RawCharSet),
    charset_add_char: unsafe extern "C" fn(*mut RawCharSet, u32) -> c_int,
    charset_has_char: unsafe extern "C" fn(*const RawCharSet, u32) -> c_int,
    config_substitute: unsafe extern "C" fn(*mut RawConfig, *mut RawPattern, c_int) -> c_int,
    default_substitute: unsafe extern "C" fn(*mut RawPattern),
    font_match:
        unsafe extern "C" fn(*mut RawConfig, *mut RawPattern, *mut c_int) -> *mut RawPattern,
    font_set_match: unsafe extern "C" fn(
        *mut RawConfig,
        *mut *mut RawFontSet,
        c_int,
        *mut RawPattern,
        *mut c_int,
    ) -> *mut RawPattern,
    object_set_create: unsafe extern "C" fn() -> *mut RawObjectSet,
    object_set_add: unsafe extern "C" fn(*mut RawObjectSet, *const c_char) -> c_int,
    object_set_destroy: unsafe extern "C" fn(*mut RawObjectSet),
    font_list:
        unsafe extern "C" fn(*mut RawConfig, *mut RawPattern, *mut RawObjectSet) -> *mut RawFontSet,
    font_set_destroy: unsafe extern "C" fn(*mut RawFontSet),
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "only keeps the functions above loaded")
    )]
    library: libloading::Library,
}

impl Api {
    /// Loads fontconfig under this file name.
    pub(super) fn open(name: &str) -> Result<Self> {
        ensure!(
            name.starts_with("libfontconfig") && !name.contains('/'),
            "{name} is not fontconfig"
        );
        // SAFETY: the check above leaves only fontconfig, whose initializers may run on any
        // thread.
        let library = unsafe { libloading::Library::new(name) }?;

        macro_rules! symbol {
            ($name:literal) => {
                // SAFETY: the field that takes this pointer has the type that fontconfig's
                // header declares for the function. The library moves into the same value, so
                // the pointer cannot outlive it.
                *unsafe { library.get($name) }?
            };
        }

        Ok(Self {
            config_get_fonts: symbol!(b"FcConfigGetFonts\0"),
            config_get_files: symbol!(b"FcConfigGetConfigFiles\0"),
            str_list_next: symbol!(b"FcStrListNext\0"),
            str_list_done: symbol!(b"FcStrListDone\0"),
            config_destroy: symbol!(b"FcConfigDestroy\0"),
            init_load_config_and_fonts: symbol!(b"FcInitLoadConfigAndFonts\0"),
            pattern_create: symbol!(b"FcPatternCreate\0"),
            pattern_destroy: symbol!(b"FcPatternDestroy\0"),
            pattern_add_string: symbol!(b"FcPatternAddString\0"),
            pattern_add_integer: symbol!(b"FcPatternAddInteger\0"),
            pattern_add_bool: symbol!(b"FcPatternAddBool\0"),
            pattern_add_charset: symbol!(b"FcPatternAddCharSet\0"),
            pattern_get_string: symbol!(b"FcPatternGetString\0"),
            pattern_get_integer: symbol!(b"FcPatternGetInteger\0"),
            pattern_get_charset: symbol!(b"FcPatternGetCharSet\0"),
            charset_create: symbol!(b"FcCharSetCreate\0"),
            charset_destroy: symbol!(b"FcCharSetDestroy\0"),
            charset_add_char: symbol!(b"FcCharSetAddChar\0"),
            charset_has_char: symbol!(b"FcCharSetHasChar\0"),
            config_substitute: symbol!(b"FcConfigSubstitute\0"),
            default_substitute: symbol!(b"FcDefaultSubstitute\0"),
            font_match: symbol!(b"FcFontMatch\0"),
            font_set_match: symbol!(b"FcFontSetMatch\0"),
            object_set_create: symbol!(b"FcObjectSetCreate\0"),
            object_set_add: symbol!(b"FcObjectSetAdd\0"),
            object_set_destroy: symbol!(b"FcObjectSetDestroy\0"),
            font_list: symbol!(b"FcFontList\0"),
            font_set_destroy: symbol!(b"FcFontSetDestroy\0"),
            library,
        })
    }

    /// Reads the user's configuration and scans its fonts.
    pub(super) fn load_config(self) -> Option<Config> {
        // SAFETY: the call takes nothing and returns a configuration that its caller owns.
        let raw = NonNull::new(unsafe { (self.init_load_config_and_fonts)() })?;
        // SAFETY: the configuration is live, and nothing else has the pointer.
        Some(unsafe { Config::new(self, raw) })
    }

    /// A configuration with no fonts but those in this directory.
    #[cfg(test)]
    pub(super) fn directory_config(self, directory: &std::path::Path) -> Option<Config> {
        type ConfigCreate = unsafe extern "C" fn() -> *mut RawConfig;
        type AddFontDir = unsafe extern "C" fn(*mut RawConfig, *const u8) -> c_int;
        // SAFETY: both types are the ones that fontconfig's header declares.
        let (create, add_font_dir) = unsafe {
            (
                *self.library.get::<ConfigCreate>(b"FcConfigCreate\0").ok()?,
                *self
                    .library
                    .get::<AddFontDir>(b"FcConfigAppFontAddDir\0")
                    .ok()?,
            )
        };
        let directory = std::ffi::CString::new(directory.to_str()?).ok()?;
        // SAFETY: the call takes nothing and returns a configuration that its caller owns.
        let raw = NonNull::new(unsafe { create() })?;
        // SAFETY: the configuration is live, and the path is a C string that outlives the call.
        let added = unsafe { add_font_dir(raw.as_ptr(), directory.as_ptr().cast()) };
        // SAFETY: the configuration is live, and nothing else has the pointer.
        let config = unsafe { Config::new(self, raw) };
        (added != 0).then_some(config)
    }

    /// # Safety
    /// `pattern` must be live, and stay live and unchanged for `'p`.
    unsafe fn string<'p>(
        &self,
        pattern: *const RawPattern,
        object: &CStr,
        index: c_int,
    ) -> Option<&'p CStr> {
        let mut value = null_mut();
        // SAFETY: the pattern is live, the name is a C string, and `value` is writable.
        let result =
            unsafe { (self.pattern_get_string)(pattern, object.as_ptr(), index, &mut value) };
        if result != FC_RESULT_MATCH || value.is_null() {
            return None;
        }
        // SAFETY: a match is a C string that belongs to the pattern, which lives for `'p`.
        Some(unsafe { CStr::from_ptr(value.cast()) })
    }

    /// The characters this pattern covers, or null if it does not say. They belong to the
    /// pattern.
    ///
    /// # Safety
    /// `pattern` must be live.
    unsafe fn coverage(&self, pattern: *const RawPattern) -> *const RawCharSet {
        let mut coverage = null_mut();
        // SAFETY: the pattern is live, the name is a C string, and `coverage` is writable.
        let result =
            unsafe { (self.pattern_get_charset)(pattern, c"charset".as_ptr(), 0, &mut coverage) };
        if result == FC_RESULT_MATCH {
            coverage
        } else {
            null_mut()
        }
    }

    /// Unknown coverage cannot rule out a face.
    ///
    /// # Safety
    /// `coverage` must be null or live.
    unsafe fn may_cover(&self, coverage: *const RawCharSet, character: char) -> bool {
        // SAFETY: the character set is live if it is not null.
        coverage.is_null() || unsafe { (self.charset_has_char)(coverage, character as u32) } != 0
    }
}

/// A configuration and its fonts, which do not change once it is loaded.
pub(super) struct Config {
    api: Api,
    raw: NonNull<RawConfig>,
    /// Fonts in match order, indexed into the distinct character sets they share.
    /// All pointers belong to the configuration.
    fonts: Vec<(*mut RawPattern, usize)>,
    charsets: Vec<*const RawCharSet>,
}

// SAFETY: fontconfig ties none of its objects to a thread. This value owns the configuration and
// every pointer into it, and nothing else uses them. It is not Sync, so its users take turns.
unsafe impl Send for Config {}

impl Drop for Config {
    fn drop(&mut self) {
        // SAFETY: this value owns the configuration. Everything that refers to it borrows this
        // value, so nothing does any more.
        unsafe { (self.api.config_destroy)(self.raw.as_ptr()) };
    }
}

impl Config {
    /// Takes over a configuration.
    ///
    /// # Safety
    /// `raw` must be a live configuration of this library that nothing else uses.
    unsafe fn new(api: Api, raw: NonNull<RawConfig>) -> Self {
        let mut fonts = Vec::new();
        let mut charsets = Vec::new();
        let mut indices = HashMap::new();
        for set in [FC_SET_SYSTEM, FC_SET_APPLICATION] {
            // SAFETY: the configuration is live. The set is null or belongs to it, and nothing
            // adds a font from here on.
            let Some(set) = (unsafe { (api.config_get_fonts)(raw.as_ptr(), set).as_ref() }) else {
                continue;
            };
            for index in 0..set.nfont.max(0) as usize {
                // SAFETY: `fonts` has `nfont` entries.
                let pattern = unsafe { *set.fonts.add(index) };
                if !pattern.is_null() {
                    // SAFETY: the pattern belongs to the live configuration.
                    let charset = unsafe { api.coverage(pattern) };
                    let index = indices.entry(charset).or_insert_with(|| {
                        charsets.push(charset);
                        charsets.len() - 1
                    });
                    fonts.push((pattern, *index));
                }
            }
        }
        Self {
            api,
            raw,
            fonts,
            charsets,
        }
    }

    pub(super) fn has_fonts(&self) -> bool {
        !self.fonts.is_empty()
    }

    pub(super) fn coverage_known(&self) -> bool {
        self.charsets.iter().all(|set| !set.is_null())
    }

    /// The files fontconfig actually loaded, including any includes.
    pub(super) fn files(&self) -> Option<Vec<String>> {
        // SAFETY: the configuration is live and the caller owns the returned list.
        let files = NonNull::new(unsafe { (self.api.config_get_files)(self.raw.as_ptr()) })?;
        let paths = std::iter::from_fn(|| {
            // SAFETY: the iterator is live and exclusively held until str_list_done.
            let path = NonNull::new(unsafe { (self.api.str_list_next)(files.as_ptr()) })?;
            // SAFETY: the next name is NUL terminated. Copy it before advancing.
            let path = unsafe { CStr::from_ptr(path.as_ptr().cast()) };
            Some(path.to_str().ok().map(str::to_owned))
        })
        .collect();
        // SAFETY: the iterator has no outstanding borrows and is released once.
        unsafe { (self.api.str_list_done)(files.as_ptr()) };
        paths
    }

    pub(super) fn pattern(&self) -> Option<Pattern<'_>> {
        // SAFETY: the call takes nothing and returns a pattern that its caller owns, or null.
        unsafe { self.own((self.api.pattern_create)()) }
    }

    /// Takes over a pattern.
    ///
    /// # Safety
    /// `raw` must be null, or a live pattern of this library that nothing else uses.
    unsafe fn own(&self, raw: *mut RawPattern) -> Option<Pattern<'_>> {
        NonNull::new(raw).map(|raw| Pattern { config: self, raw })
    }

    /// A set of this one character.
    pub(super) fn charset(&self, character: char) -> Option<CharSet<'_>> {
        // SAFETY: the call takes nothing and returns a set that its caller owns.
        let raw = NonNull::new(unsafe { (self.api.charset_create)() })?;
        // SAFETY: the set is live, and nothing else uses it.
        unsafe { (self.api.charset_add_char)(raw.as_ptr(), character as u32) };
        Some(CharSet {
            api: &self.api,
            raw,
        })
    }

    pub(super) fn coverage(&self, character: char) -> Vec<bool> {
        self.charsets
            .iter()
            .map(|coverage| {
                // SAFETY: the coverage is null or belongs to the live configuration.
                unsafe { self.api.may_cover(*coverage, character) }
            })
            .collect()
    }

    /// Select candidates in the original fontconfig order, even for
    /// non-adjacent faces that share one character set.
    pub(super) fn fonts_for(&self, coverage: &[bool]) -> Option<Candidates<'_>> {
        let fonts: Vec<_> = self
            .fonts
            .iter()
            .filter(|(_, index)| coverage[*index])
            .map(|(font, _)| *font)
            .collect();
        (!fonts.is_empty()).then_some(Candidates {
            config: self,
            fonts,
        })
    }

    /// The closest of all fonts.
    pub(super) fn best_match(&self, pattern: &mut Pattern<'_>) -> Option<Pattern<'_>> {
        let mut result = FC_RESULT_MATCH;
        // SAFETY: the configuration and the pattern are live, and `result` is writable. The
        // caller owns the pattern that the call returns, or gets null.
        let matched = unsafe {
            self.own((self.api.font_match)(
                self.raw.as_ptr(),
                pattern.raw.as_ptr(),
                &mut result,
            ))
        };
        matched.filter(|_| result == FC_RESULT_MATCH)
    }

    /// The distinct values of this string among the fonts that match.
    pub(super) fn list(&self, pattern: &mut Pattern<'_>, object: &CStr) -> Vec<String> {
        let api = &self.api;
        let mut values = Vec::new();
        // SAFETY: the call takes nothing and returns a set that its caller owns.
        let objects = unsafe { (api.object_set_create)() };
        if objects.is_null() {
            return values;
        }
        // SAFETY: the set is live, and fontconfig copies or interns the name.
        unsafe { (api.object_set_add)(objects, object.as_ptr()) };
        // SAFETY: all three are live. The caller owns the set that the call returns.
        let listed = unsafe { (api.font_list)(self.raw.as_ptr(), pattern.raw.as_ptr(), objects) };
        // SAFETY: this function owns the set, and the list does not refer to it.
        unsafe { (api.object_set_destroy)(objects) };
        // SAFETY: the list is null, or live until it is destroyed below.
        let Some(set) = (unsafe { listed.as_ref() }) else {
            return values;
        };
        for index in 0..set.nfont.max(0) as usize {
            // SAFETY: `fonts` has `nfont` entries.
            let font = unsafe { *set.fonts.add(index) };
            if font.is_null() {
                continue;
            }
            // SAFETY: the font belongs to the list, which outlives this borrow.
            let value = unsafe { api.string(font, object, 0) };
            if let Some(Ok(value)) = value.map(CStr::to_str) {
                values.push(value.to_owned());
            }
        }
        // SAFETY: this function owns the list, and `values` holds copies.
        unsafe { (api.font_set_destroy)(listed) };
        values
    }
}

/// Some of a configuration's fonts.
pub(super) struct Candidates<'c> {
    config: &'c Config,
    /// Not empty. The patterns belong to the configuration.
    fonts: Vec<*mut RawPattern>,
}

impl<'c> Candidates<'c> {
    /// The closest of these fonts.
    pub(super) fn best_match(&mut self, pattern: &mut Pattern<'_>) -> Option<Pattern<'c>> {
        let config = self.config;
        let count = c_int::try_from(self.fonts.len()).ok()?;
        let mut set = RawFontSet {
            nfont: count,
            sfont: count,
            fonts: self.fonts.as_mut_ptr(),
        };
        let mut sets = &raw mut set;
        let mut result = FC_RESULT_MATCH;
        // SAFETY: the configuration and the pattern are live, and `result` is writable. `sets`
        // is one set of `count` live fonts. Matching only reads them, and the caller owns the
        // pattern that the call returns, or gets null.
        let matched = unsafe {
            config.own((config.api.font_set_match)(
                config.raw.as_ptr(),
                &mut sets,
                1,
                pattern.raw.as_ptr(),
                &mut result,
            ))
        };
        matched.filter(|_| result == FC_RESULT_MATCH)
    }
}

/// Properties of a font, either wanted or found.
pub(super) struct Pattern<'c> {
    config: &'c Config,
    raw: NonNull<RawPattern>,
}

impl Drop for Pattern<'_> {
    fn drop(&mut self) {
        // SAFETY: this value owns the pattern, and borrows from it have ended.
        unsafe { (self.config.api.pattern_destroy)(self.raw.as_ptr()) };
    }
}

// The methods that add a value ignore the result: fontconfig only fails for lack of memory or a
// value of the wrong type, and then matches without the value.
impl Pattern<'_> {
    pub(super) fn add_string(&mut self, object: &CStr, value: &CStr) {
        // SAFETY: the pattern is live, and fontconfig copies both C strings.
        unsafe {
            (self.config.api.pattern_add_string)(
                self.raw.as_ptr(),
                object.as_ptr(),
                value.as_ptr().cast(),
            )
        };
    }

    pub(super) fn add_integer(&mut self, object: &CStr, value: c_int) {
        // SAFETY: the pattern is live, and fontconfig copies the C string.
        unsafe { (self.config.api.pattern_add_integer)(self.raw.as_ptr(), object.as_ptr(), value) };
    }

    pub(super) fn add_bool(&mut self, object: &CStr, value: bool) {
        // SAFETY: the pattern is live, and fontconfig copies the C string.
        unsafe {
            (self.config.api.pattern_add_bool)(self.raw.as_ptr(), object.as_ptr(), value.into())
        };
    }

    pub(super) fn add_charset(&mut self, object: &CStr, value: &CharSet<'_>) {
        // SAFETY: the pattern and the set are live. Fontconfig copies the C string and counts
        // its own reference to the set.
        unsafe {
            (self.config.api.pattern_add_charset)(
                self.raw.as_ptr(),
                object.as_ptr(),
                value.raw.as_ptr(),
            )
        };
    }

    /// Applies the configuration's rules, then the defaults for whatever is still missing.
    pub(super) fn substitute(&mut self) {
        let Config { api, raw, .. } = self.config;
        // SAFETY: the configuration and the pattern are live.
        unsafe { (api.config_substitute)(raw.as_ptr(), self.raw.as_ptr(), FC_MATCH_PATTERN) };
        // SAFETY: the pattern is live.
        unsafe { (api.default_substitute)(self.raw.as_ptr()) };
    }

    pub(super) fn string(&self, object: &CStr, index: c_int) -> Option<&CStr> {
        // SAFETY: the pattern is live. The result borrows this value, and every change to the
        // pattern takes it mutably.
        unsafe { self.config.api.string(self.raw.as_ptr(), object, index) }
    }

    pub(super) fn integer(&self, object: &CStr) -> Option<c_int> {
        let mut value = 0;
        // SAFETY: the pattern is live, the name is a C string, and `value` is writable.
        let result = unsafe {
            (self.config.api.pattern_get_integer)(self.raw.as_ptr(), object.as_ptr(), 0, &mut value)
        };
        (result == FC_RESULT_MATCH).then_some(value)
    }

    pub(super) fn may_cover(&self, character: char) -> bool {
        let api = &self.config.api;
        // SAFETY: the pattern is live.
        let coverage = unsafe { api.coverage(self.raw.as_ptr()) };
        // SAFETY: the coverage is null or belongs to the pattern.
        unsafe { api.may_cover(coverage, character) }
    }
}

pub(super) struct CharSet<'c> {
    api: &'c Api,
    raw: NonNull<RawCharSet>,
}

impl Drop for CharSet<'_> {
    fn drop(&mut self) {
        // SAFETY: this value owns its reference to the set. Patterns count their own.
        unsafe { (self.api.charset_destroy)(self.raw.as_ptr()) };
    }
}
