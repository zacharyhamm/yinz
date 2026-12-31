//! Layout loading and parsing. Pure layout models live in yinz-types.
//!
//! Every `layout_dir` argument is the effective layout dir: the configured one, or the
//! `layouts` folder of the session's config dir as `ConfigSearch::layout_dir_or_default`
//! discovers it. Nothing here searches for a config dir on its own; `None` means there is no
//! layout dir and only builtin layouts are found by name.
use {
    crate::config::{
        layout_open_can_fall_back, open_config_input, require_regular_file, Config, ConfigError,
        ConfigRead,
    },
    yinz_types::data::LayoutInfo,
    yinz_types::data::LayoutMetadata,
    yinz_types::data::LayoutParsingError,
    yinz_types::data::LayoutWithError,
    yinz_types::data::TabMetadata,
};

use std::cmp::Ordering;

use std::path::{Path, PathBuf};
use std::vec::Vec;
use std::{fs::File, io, io::prelude::*};

use yinz_types::input::layout::*;

/// The layout of a new session when nothing chooses another.
pub(crate) const DEFAULT_LAYOUT_NAME: &str = "default";

pub fn list_available_layouts(
    layout_dir: Option<PathBuf>,
    default_layout_name: &Option<String>,
) -> (Vec<LayoutInfo>, Vec<LayoutWithError>) {
    let (mut available_layouts, layouts_with_errors) = layout_dir
        .clone()
        .and_then(|layout_dir| match std::fs::read_dir(&layout_dir) {
            Ok(layout_files) => Some((layout_files, layout_dir)),
            Err(_) => None,
        })
        .map(|(layout_files, layout_dir)| {
            let mut available_layouts = vec![];
            let mut layouts_with_errors = vec![];
            for file in layout_files.flatten() {
                if file.path().extension().map(|e| e.to_ascii_lowercase())
                    == Some(std::ffi::OsString::from("kdl"))
                {
                    let layout_name = file
                        .path()
                        .file_stem()
                        .and_then(|f| f.to_str())
                        .map(|f| f.to_string())
                        .unwrap_or_default();

                    match crate::layout::from_path_or_default_without_config(
                        Some(&file.path()),
                        Some(layout_dir.clone()),
                    ) {
                        Ok(_layout) => {
                            let file_path = file.path();
                            available_layouts.push(LayoutInfo::File(
                                layout_name,
                                crate::layout::metadata_from_path(&file_path),
                            ))
                        },
                        Err(config_error) => {
                            let file_path = file.path();
                            let file_name = file_path.to_str().unwrap_or("unknown").to_string();
                            let source_code =
                                std::fs::read_to_string(&file_path).unwrap_or_default();

                            let error = match config_error {
                                ConfigError::KdlError(kdl_err) => LayoutParsingError::KdlError {
                                    kdl_error: Box::new(kdl_err.into()),
                                    file_name,
                                    source_code,
                                },
                                _ => LayoutParsingError::SyntaxError,
                            };
                            layouts_with_errors.push(LayoutWithError { layout_name, error });
                        },
                    }
                }
            }
            (available_layouts, layouts_with_errors)
        })
        .unwrap_or_else(|| (Default::default(), Default::default()));
    let default_layout_name = default_layout_name
        .as_ref()
        .map(|d| d.as_str())
        .unwrap_or(DEFAULT_LAYOUT_NAME);
    available_layouts.push(LayoutInfo::BuiltIn("default".to_owned()));
    available_layouts.push(LayoutInfo::BuiltIn("strider".to_owned()));
    available_layouts.push(LayoutInfo::BuiltIn("disable-status-bar".to_owned()));
    available_layouts.push(LayoutInfo::BuiltIn("compact".to_owned()));
    available_layouts.push(LayoutInfo::BuiltIn("classic".to_owned()));
    available_layouts.sort_by(|a, b| {
        let a_name = a.name();
        let b_name = b.name();
        if a_name == default_layout_name {
            Ordering::Less
        } else if b_name == default_layout_name {
            Ordering::Greater
        } else {
            a_name.cmp(b_name)
        }
    });
    (available_layouts, layouts_with_errors)
}
pub fn from_layout_info(
    layout_dir: &Option<PathBuf>,
    layout_info: LayoutInfo,
) -> Result<Layout, ConfigError> {
    let (path_to_raw_layout, raw_layout, raw_swap_layouts) = match layout_info {
        LayoutInfo::File(layout_name_without_extension, _layout_metadata) => {
            let layout_dir = layout_dir.clone();
            let (path_to_layout, stringified_layout, swap_layouts) =
                crate::layout::stringified_from_dir(
                    &PathBuf::from(layout_name_without_extension),
                    layout_dir.as_ref(),
                )?;
            (Some(path_to_layout), stringified_layout, swap_layouts)
        },
        LayoutInfo::BuiltIn(layout_name) => {
            let (path_to_layout, stringified_layout, swap_layouts) =
                crate::layout::stringified_from_default_assets(&PathBuf::from(layout_name))?;
            (Some(path_to_layout), stringified_layout, swap_layouts)
        },
        LayoutInfo::Stringified(stringified_layout) => (None, stringified_layout, None),
    };

    crate::kdl::layout::from_kdl(
        &raw_layout,
        path_to_raw_layout,
        raw_swap_layouts
            .as_ref()
            .map(|(r, f)| (r.as_str(), f.as_str())),
        None,
    )
}
pub fn from_layout_info_with_config(
    layout_dir: &Option<PathBuf>,
    layout_info: &LayoutInfo,
    config: Option<Config>,
) -> Result<(Layout, Config), ConfigError> {
    let (path_to_raw_layout, raw_layout, raw_swap_layouts) = match layout_info {
        LayoutInfo::File(layout_name_without_extension, _layout_metadata) => {
            let layout_dir = layout_dir.clone();
            let (path_to_layout, stringified_layout, swap_layouts) =
                crate::layout::stringified_from_dir(
                    &PathBuf::from(layout_name_without_extension),
                    layout_dir.as_ref(),
                )?;
            (Some(path_to_layout), stringified_layout, swap_layouts)
        },
        LayoutInfo::BuiltIn(layout_name) => {
            let (path_to_layout, stringified_layout, swap_layouts) =
                crate::layout::stringified_from_default_assets(&PathBuf::from(layout_name))?;
            (Some(path_to_layout), stringified_layout, swap_layouts)
        },
        LayoutInfo::Stringified(stringified_layout) => (None, stringified_layout.clone(), None),
    };
    let layout = crate::kdl::layout::from_kdl(
        &raw_layout,
        path_to_raw_layout,
        raw_swap_layouts
            .as_ref()
            .map(|(r, f)| (r.as_str(), f.as_str())),
        None,
    );
    let config = Config::from_kdl_in(&raw_layout, config, layout_dir.as_deref())?; // this merges the two config, with
    layout.map(|l| (l, config))
}
/// A layout file read to a string: `(layout path, layout text, Some((swap layout path, swap layout text)))`.
pub type StringifiedLayout = (String, String, Option<(String, String)>);

enum LayoutSource {
    File(PathBuf),
    BuiltIn(PathBuf),
}

impl LayoutSource {
    fn read(&self, mode: ConfigRead) -> Result<StringifiedLayout, ConfigError> {
        match self {
            Self::File(path) => stringified_from_path_with(path, mode),
            Self::BuiltIn(name) => stringified_from_default_assets(name),
        }
    }
}

pub(crate) fn is_layout_path(path: &Path) -> bool {
    path.extension().is_some() || path.components().count() > 1
}

pub fn stringified_from_path_or_default(
    layout_path: Option<&PathBuf>,
    layout_dir: Option<PathBuf>,
) -> Result<StringifiedLayout, ConfigError> {
    stringified_from_path_or_default_with(layout_path, layout_dir, ConfigRead::Ordinary)
}

pub(crate) fn stringified_from_path_or_default_with(
    layout_path: Option<&PathBuf>,
    layout_dir: Option<PathBuf>,
    mode: ConfigRead,
) -> Result<StringifiedLayout, ConfigError> {
    match layout_path {
        Some(layout_path) => {
            // The way we determine where to look for the layout is similar to
            // how a path would look for an executable.
            // See the gh issue for more: https://github.com/zellij-org/zellij/issues/1412#issuecomment-1131559720
            if is_layout_path(layout_path) {
                // We look localy!
                stringified_from_path_with(layout_path, mode)
            } else {
                // We look in the default dir
                stringified_from_dir_with(layout_path, layout_dir.as_ref(), mode)
            }
        },
        None => stringified_from_dir_with(
            &std::path::PathBuf::from(DEFAULT_LAYOUT_NAME),
            layout_dir.as_ref(),
            mode,
        ),
    }
}
pub fn from_path_without_config(layout_path: &Path) -> Result<Layout, ConfigError> {
    // (path_to_layout as String, stringified_layout, Option<path_to_swap_layout as String, stringified_swap_layout>)
    let (path_to_layout, raw_layout, raw_swap_layouts) =
        crate::layout::stringified_from_path(layout_path)?;
    crate::kdl::layout::from_kdl(
        &raw_layout,
        Some(path_to_layout),
        raw_swap_layouts
            .as_ref()
            .map(|(r, f)| (r.as_str(), f.as_str())),
        None,
    )
}
pub fn from_path_or_default(
    layout_path: Option<&PathBuf>,
    layout_dir: Option<PathBuf>,
    config: Config,
) -> Result<(Layout, Config), ConfigError> {
    from_path_or_default_with(layout_path, layout_dir, config, ConfigRead::Ordinary)
}

pub(crate) fn from_path_or_default_with(
    layout_path: Option<&PathBuf>,
    layout_dir: Option<PathBuf>,
    config: Config,
    mode: ConfigRead,
) -> Result<(Layout, Config), ConfigError> {
    let (path_to_raw_layout, raw_layout, raw_swap_layouts) =
        stringified_from_path_or_default_with(layout_path, layout_dir.clone(), mode)?;
    parse_layout_and_config(
        (path_to_raw_layout, raw_layout, raw_swap_layouts),
        config,
        mode,
        layout_dir.as_deref(),
    )
}

/// `layout_dir` is where layouts named by the layout's own actions resolve.
fn parse_layout_and_config(
    (path_to_raw_layout, raw_layout, raw_swap_layouts): StringifiedLayout,
    mut config: Config,
    mode: ConfigRead,
    layout_dir: Option<&Path>,
) -> Result<(Layout, Config), ConfigError> {
    let layout = crate::kdl::layout::from_kdl_with(
        &raw_layout,
        Some(path_to_raw_layout.clone()),
        raw_swap_layouts
            .as_ref()
            .map(|(r, f)| (r.as_str(), f.as_str())),
        None,
        mode,
    )?;
    // The window reads the main file and drop-ins without a layout. Keep that same
    // host map for both palette previews and the watcher's view of a saved edit.
    let remote_background_images = config.terminal.remote_background_images.take();
    let mut config = if mode != ConfigRead::Ordinary {
        Config::from_file_text(
            Path::new(&path_to_raw_layout),
            raw_layout,
            Some(config),
            mode,
            layout_dir,
        )?
    } else {
        Config::from_kdl_in(&raw_layout, Some(config), layout_dir)?
    };
    config.terminal.remote_background_images = remote_background_images;
    Ok((layout, config))
}

pub(crate) fn checked_native_layout(
    layout: Option<&Path>,
    layout_dir: Option<&PathBuf>,
    cwd: &Path,
    config: Config,
) -> Result<(LayoutInfo, Config), ConfigError> {
    let name = layout.unwrap_or_else(|| Path::new(DEFAULT_LAYOUT_NAME));
    reject_remote_layout(name)?;
    let source = if is_layout_path(name) {
        LayoutSource::File(cwd.join(name))
    } else {
        layout_source_from_dir(name, layout_dir, ConfigRead::Checked)?
    };
    let source = match source {
        LayoutSource::File(path) => {
            let absolute =
                std::path::absolute(&path).map_err(|error| ConfigError::IoPath(error, path))?;
            LayoutSource::File(absolute)
        },
        builtin => builtin,
    };
    let raw = source.read(ConfigRead::Checked)?;
    let resolved_path = PathBuf::from(&raw.0);
    let (layout, config) = parse_layout_and_config(
        raw,
        config,
        ConfigRead::Checked,
        layout_dir.map(PathBuf::as_path),
    )?;
    let identity = match source {
        LayoutSource::BuiltIn(name) => LayoutInfo::BuiltIn(name.display().to_string()),
        LayoutSource::File(_) => LayoutInfo::File(
            resolved_path.display().to_string(),
            layout_metadata(&layout, &resolved_path),
        ),
    };
    Ok((identity, config))
}

/// Read again the layout that [`checked_native_layout`] selected, with the same `layout_dir` for
/// the layouts that its key bindings name.
pub(crate) fn reopen_checked_native_layout(
    layout: &LayoutInfo,
    config: Config,
    layout_dir: Option<&Path>,
) -> Result<(Layout, Config), ConfigError> {
    let mode = ConfigRead::Checked;
    let raw = match layout {
        LayoutInfo::BuiltIn(name) => stringified_from_default_assets(Path::new(name))?,
        LayoutInfo::Stringified(text) => return from_stringified_layout_with(text, config, mode),
        LayoutInfo::File(path, _) => {
            let path = Path::new(path);
            reject_remote_layout(path)?;
            if !path.is_absolute() {
                return Err(ConfigError::IoPath(
                    io::Error::other("checked layout path must be absolute"),
                    path.into(),
                ));
            }
            let raw =
                mode.reader()(path).map_err(|error| ConfigError::IoPath(error, path.into()))?;
            checked_layout_text(path, raw, mode)?
        },
    };
    parse_layout_and_config(raw, config, mode, layout_dir)
}
pub fn from_stringified_layout(
    stringified_layout: &str,
    config: Config,
) -> Result<(Layout, Config), ConfigError> {
    from_stringified_layout_with(stringified_layout, config, ConfigRead::Ordinary)
}

pub(crate) fn from_stringified_layout_with(
    stringified_layout: &str,
    config: Config,
    mode: ConfigRead,
) -> Result<(Layout, Config), ConfigError> {
    let layout = crate::kdl::layout::from_kdl_with(stringified_layout, None, None, None, mode)?;
    // A layout given as text has no folder: its actions resolve against the configured
    // layout dir only.
    let config = Config::from_kdl_with(stringified_layout, Some(config), mode, None)?;
    Ok((layout, config))
}
pub fn from_path_or_default_without_config(
    layout_path: Option<&PathBuf>,
    layout_dir: Option<PathBuf>,
) -> Result<Layout, ConfigError> {
    let (path_to_raw_layout, raw_layout, raw_swap_layouts) =
        crate::layout::stringified_from_path_or_default(layout_path, layout_dir)?;
    let layout = crate::kdl::layout::from_kdl(
        &raw_layout,
        Some(path_to_raw_layout),
        raw_swap_layouts
            .as_ref()
            .map(|(r, f)| (r.as_str(), f.as_str())),
        None,
    )?;
    Ok(layout)
}
pub fn from_default_assets(
    layout_name: &Path,
    _layout_dir: Option<PathBuf>,
    config: Config,
) -> Result<(Layout, Config), ConfigError> {
    let (path_to_raw_layout, raw_layout, raw_swap_layouts) =
        crate::layout::stringified_from_default_assets(layout_name)?;
    let layout = crate::kdl::layout::from_kdl(
        &raw_layout,
        Some(path_to_raw_layout),
        raw_swap_layouts
            .as_ref()
            .map(|(r, f)| (r.as_str(), f.as_str())),
        None,
    )?;
    let config = Config::from_kdl(&raw_layout, Some(config))?; // this merges the two config, with
    Ok((layout, config))
}
pub fn default_layout_asset() -> Result<Layout, ConfigError> {
    crate::kdl::layout::from_kdl(
        &stringified_default_from_assets()?,
        None,
        Some(("", &stringified_default_swap_from_assets()?)),
        None,
    )
}
pub fn from_str(
    raw: &str,
    path_to_raw_layout: String,
    swap_layouts: Option<(&str, &str)>, // Option<path_to_swap_layout, stringified_swap_layout>
    cwd: Option<PathBuf>,
) -> Result<Layout, ConfigError> {
    crate::kdl::layout::from_kdl(raw, Some(path_to_raw_layout), swap_layouts, cwd)
}
pub fn stringified_from_dir(
    layout: &Path,
    layout_dir: Option<&PathBuf>,
) -> Result<StringifiedLayout, ConfigError> {
    stringified_from_dir_with(layout, layout_dir, ConfigRead::Ordinary)
}

fn stringified_from_dir_with(
    layout: &Path,
    layout_dir: Option<&PathBuf>,
    mode: ConfigRead,
) -> Result<StringifiedLayout, ConfigError> {
    layout_source_from_dir(layout, layout_dir, mode)?.read(mode)
}

fn layout_source_from_dir(
    layout: &Path,
    layout_dir: Option<&PathBuf>,
    mode: ConfigRead,
) -> Result<LayoutSource, ConfigError> {
    reject_remote_layout(layout)?;
    // Absolute files do not need a configured layouts directory. A first native
    // session can start before the user's config directory exists.
    if layout.is_absolute() {
        return Ok(LayoutSource::File(layout.into()));
    }
    match layout_dir {
        Some(dir) => {
            let layout_path = dir.join(layout);
            if mode.exists(&layout_path.with_extension("kdl"))? {
                Ok(LayoutSource::File(layout_path))
            } else {
                Ok(LayoutSource::BuiltIn(layout.into()))
            }
        },
        // Callers pass the effective layout dir, the configured or discovered one; with none
        // there is no user layout to find.
        None => Ok(LayoutSource::BuiltIn(layout.into())),
    }
}
/// Layouts are never downloaded. A url reaches the loaders as a path, often joined onto a
/// cwd or layout dir (`/cwd/https://host/x.kdl`), so look for the scheme at any component
/// and name the url rather than failing on a missing file.
fn reject_remote_layout(layout_path: &Path) -> Result<(), ConfigError> {
    let path = layout_path.to_string_lossy();
    let url_start = ["https://", "http://"].iter().find_map(|scheme| {
        if path.starts_with(scheme) {
            Some(0)
        } else {
            path.find(&format!("/{scheme}")).map(|slash| slash + 1)
        }
    });
    match url_start {
        Some(start) => Err(ConfigError::RemoteLayoutUnsupported(
            path[start..].to_owned(),
        )),
        None => Ok(()),
    }
}
pub fn stringified_from_path(layout_path: &Path) -> Result<StringifiedLayout, ConfigError> {
    reject_remote_layout(layout_path)?;
    let (path, file) = match File::open(layout_path) {
        Ok(file) => (layout_path.to_owned(), file),
        Err(_) => {
            let fallback = layout_path.with_extension("kdl");
            let file = File::open(&fallback)
                .map_err(|error| ConfigError::IoPath(error, fallback.clone()))?;
            (fallback, file)
        },
    };
    let swap = swap_layout_and_path(&path);
    let raw = io::read_to_string(file).map_err(|error| ConfigError::IoPath(error, path.clone()))?;
    Ok((path.display().to_string(), raw, swap))
}

fn stringified_from_path_with(
    layout_path: &Path,
    mode: ConfigRead,
) -> Result<StringifiedLayout, ConfigError> {
    if mode == ConfigRead::Ordinary {
        return stringified_from_path(layout_path);
    }
    reject_remote_layout(layout_path)?;
    let (path, raw) = read_saved_layout(layout_path, open_config_input(layout_path))?;
    checked_layout_text(&path, raw, mode)
}

fn checked_layout_text(
    layout_path: &Path,
    raw: String,
    mode: ConfigRead,
) -> Result<StringifiedLayout, ConfigError> {
    let swap_path = layout_path.with_extension("swap.kdl");
    let swap = mode
        .optional_layout_text(&swap_path)?
        .map(|raw| (swap_path.display().to_string(), raw));
    Ok((layout_path.display().to_string(), raw, swap))
}

pub(crate) fn read_saved_layout(
    path: &Path,
    opened: io::Result<File>,
) -> Result<(PathBuf, String), ConfigError> {
    let fallback = path.with_extension("kdl");
    // Path metadata can qualify a failed open for fallback. The selected
    // descriptor still determines whether the input is regular.
    let (path, file) = match opened {
        Err(error) if fallback != path && layout_open_can_fall_back(path, &error) => {
            let file = open_config_input(&fallback)
                .map_err(|error| ConfigError::IoPath(error, fallback.clone()))?;
            (fallback, file)
        },
        result => (
            path.to_path_buf(),
            result.map_err(|error| ConfigError::IoPath(error, path.into()))?,
        ),
    };
    require_regular_file(&file).map_err(|error| ConfigError::IoPath(error, path.clone()))?;
    let raw = io::read_to_string(file).map_err(|error| ConfigError::IoPath(error, path.clone()))?;
    Ok((path, raw))
}
pub fn stringified_from_default_assets(path: &Path) -> Result<StringifiedLayout, ConfigError> {
    // These names identify compiled-in assets. User layouts are loaded from the layout directory.
    match path.to_str() {
        Some("default") => Ok((
            "Default layout".into(),
            crate::layout::stringified_default_from_assets()?,
            Some((
                "Default swap layout".into(),
                crate::layout::stringified_default_swap_from_assets()?,
            )),
        )),
        Some("strider") => Ok((
            "Strider layout".into(),
            crate::layout::stringified_strider_from_assets()?,
            Some((
                "Strider swap layout".into(),
                crate::layout::stringified_strider_swap_from_assets()?,
            )),
        )),
        Some("disable-status-bar") => Ok((
            "Disable Status Bar layout".into(),
            crate::layout::stringified_disable_status_from_assets()?,
            None,
        )),
        Some("compact") => Ok((
            "Compact layout".into(),
            crate::layout::stringified_compact_from_assets()?,
            Some((
                "Compact layout swap".into(),
                crate::layout::stringified_compact_swap_from_assets()?,
            )),
        )),
        Some("classic") => Ok((
            "Classic layout".into(),
            crate::layout::stringified_classic_from_assets()?,
            Some((
                "Classiclayout swap".into(),
                crate::layout::stringified_classic_swap_from_assets()?,
            )),
        )),
        Some("welcome") => Ok((
            "Welcome screen layout".into(),
            crate::layout::stringified_welcome_from_assets()?,
            None,
        )),
        None | Some(_) => Err(ConfigError::IoPath(
            std::io::Error::new(io::ErrorKind::NotFound, "The layout was not found"),
            path.into(),
        )),
    }
}
pub fn stringified_default_from_assets() -> Result<String, ConfigError> {
    Ok(String::from_utf8(crate::assets::DEFAULT_LAYOUT.to_vec())?)
}
pub fn stringified_default_swap_from_assets() -> Result<String, ConfigError> {
    Ok(String::from_utf8(
        crate::assets::DEFAULT_SWAP_LAYOUT.to_vec(),
    )?)
}
pub fn stringified_strider_from_assets() -> Result<String, ConfigError> {
    Ok(String::from_utf8(crate::assets::STRIDER_LAYOUT.to_vec())?)
}
pub fn stringified_strider_swap_from_assets() -> Result<String, ConfigError> {
    Ok(String::from_utf8(
        crate::assets::STRIDER_SWAP_LAYOUT.to_vec(),
    )?)
}
pub fn stringified_disable_status_from_assets() -> Result<String, ConfigError> {
    Ok(String::from_utf8(crate::assets::NO_STATUS_LAYOUT.to_vec())?)
}
pub fn stringified_compact_from_assets() -> Result<String, ConfigError> {
    Ok(String::from_utf8(
        crate::assets::COMPACT_BAR_LAYOUT.to_vec(),
    )?)
}
pub fn stringified_compact_swap_from_assets() -> Result<String, ConfigError> {
    Ok(String::from_utf8(
        crate::assets::COMPACT_BAR_SWAP_LAYOUT.to_vec(),
    )?)
}
pub fn stringified_classic_from_assets() -> Result<String, ConfigError> {
    Ok(String::from_utf8(crate::assets::CLASSIC_LAYOUT.to_vec())?)
}
pub fn stringified_classic_swap_from_assets() -> Result<String, ConfigError> {
    Ok(String::from_utf8(
        crate::assets::CLASSIC_SWAP_LAYOUT.to_vec(),
    )?)
}
pub fn stringified_welcome_from_assets() -> Result<String, ConfigError> {
    Ok(String::from_utf8(crate::assets::WELCOME_LAYOUT.to_vec())?)
}

fn swap_layout_and_path(path: &Path) -> Option<(String, String)> {
    // Option<path, stringified_swap_layout>
    let mut swap_layout_path = PathBuf::from(path);
    swap_layout_path.set_extension("swap.kdl");
    match File::open(&swap_layout_path) {
        Ok(mut stringified_swap_layout_file) => {
            let mut swap_kdl_layout = String::new();
            match stringified_swap_layout_file.read_to_string(&mut swap_kdl_layout) {
                Ok(..) => Some((
                    swap_layout_path.as_os_str().to_string_lossy().into(),
                    swap_kdl_layout,
                )),
                Err(_e) => None,
            }
        },
        Err(_e) => None,
    }
}

pub fn metadata_from_path(path: &Path) -> LayoutMetadata {
    metadata_from_path_with(path, ConfigRead::Ordinary)
}

fn metadata_from_path_with(path: &Path, mode: ConfigRead) -> LayoutMetadata {
    let primary = if mode == ConfigRead::Ordinary {
        stringified_from_path(path).map(|(path, raw, _)| (path, raw))
    } else {
        // Checked metadata only describes the primary layout. Setup validates
        // the swap separately if it selects this layout.
        reject_remote_layout(path)
            .and_then(|()| read_saved_layout(path, open_config_input(path)))
            .map(|(selected, raw)| (selected.display().to_string(), raw))
    };
    match primary {
        Ok((path_str, stringified_layout)) => {
            match crate::kdl::layout::from_kdl_with(
                &stringified_layout,
                Some(path_str),
                None,
                None,
                mode,
            ) {
                Ok(layout) => layout_metadata(&layout, path),
                Err(e) => {
                    log::error!("Failed to parse layout: {}", e);
                    LayoutMetadata::default()
                },
            }
        },
        Err(e) => {
            log::error!("Failed to read layout file: {}", e);
            LayoutMetadata::default()
        },
    }
}

pub fn tab_metadata(layout: &Layout) -> Vec<TabMetadata> {
    if layout.has_tabs() {
        layout.tabs.iter().map(TabMetadata::from).collect()
    } else {
        let (tiled, floating) = layout.new_tab();
        vec![TabMetadata::from(&(None, tiled, floating))]
    }
}

fn layout_metadata(layout: &Layout, path: &Path) -> LayoutMetadata {
    let tabs = tab_metadata(layout);
    let (creation_time, update_time) = creation_and_update_times(path);
    LayoutMetadata {
        tabs,
        creation_time,
        update_time,
    }
}

fn creation_and_update_times(path: &Path) -> (String, String) {
    // (creation_time, update_time) returns stringified unix epoch
    match std::fs::metadata(path) {
        Ok(metadata) => {
            let creation_time = metadata
                .created()
                .ok()
                .and_then(|t| {
                    t.duration_since(std::time::UNIX_EPOCH)
                        .ok()
                        .map(|d| d.as_secs().to_string())
                })
                .unwrap_or_default();

            let update_time = metadata
                .modified()
                .ok()
                .and_then(|t| {
                    t.duration_since(std::time::UNIX_EPOCH)
                        .ok()
                        .map(|d| d.as_secs().to_string())
                })
                .unwrap_or_default();

            (creation_time, update_time)
        },
        Err(_) => (String::new(), String::new()),
    }
}

pub fn layout_info_from_cli(
    layout_dir: &Option<PathBuf>,
    maybe_layout_path: &Option<PathBuf>,
    cwd: PathBuf,
) -> Option<LayoutInfo> {
    layout_info_from_cli_with(layout_dir, maybe_layout_path, cwd, ConfigRead::Ordinary)
}

pub(crate) fn layout_info_from_cli_with(
    layout_dir: &Option<PathBuf>,
    maybe_layout_path: &Option<PathBuf>,
    cwd: PathBuf,
    mode: ConfigRead,
) -> Option<LayoutInfo> {
    // If we're not given a layout path, fall back to "default". Since we cannot tell ahead of
    // time whether the user has a layout named "default.kdl" in their layout directory, we
    // cannot blindly assume that this is indeed the builtin default layout. The layout
    // resolution below will correctly handle this.
    let layout_path = maybe_layout_path
        .clone()
        .unwrap_or(PathBuf::from(DEFAULT_LAYOUT_NAME));

    if layout_path.extension().is_some() || layout_path.components().count() > 1 {
        let layout_dir = cwd;
        let file_path = layout_dir.join(layout_path);
        Some(LayoutInfo::File(
            // layout_dir.join(layout_path).display().to_string(),
            file_path.display().to_string(),
            metadata_from_path_with(&file_path, mode),
        ))
    } else {
        // Attempt to interpret the layout as bare layout name from the layout application
        // directory.
        if let Some(layout_dir) = layout_dir.clone() {
            let file_path = layout_dir.join(&layout_path);
            if file_path.exists() {
                return Some(LayoutInfo::File(
                    file_path.display().to_string(),
                    metadata_from_path_with(&file_path, mode),
                ));
            }
            let file_path_with_ext = file_path.with_extension("kdl");
            if file_path_with_ext.exists() {
                return Some(LayoutInfo::File(
                    file_path_with_ext.display().to_string(),
                    metadata_from_path_with(&file_path_with_ext, mode),
                ));
            }
        }
        // Assume a builtin layout by default
        Some(LayoutInfo::BuiltIn(layout_path.display().to_string()))
    }
}
pub fn layout_info_from_config(
    layout_dir: &Option<PathBuf>,
    maybe_layout_path: &Option<PathBuf>,
) -> Option<LayoutInfo> {
    layout_info_from_config_with(layout_dir, maybe_layout_path, ConfigRead::Ordinary)
        .ok()
        .flatten()
}

pub(crate) fn layout_info_from_config_with(
    layout_dir: &Option<PathBuf>,
    maybe_layout_path: &Option<PathBuf>,
    mode: ConfigRead,
) -> Result<Option<LayoutInfo>, ConfigError> {
    // If we're not given a layout path, fall back to "default". Since we cannot tell ahead of
    // time whether the user has a layout named "default.kdl" in their layout directory, we
    // cannot blindly assume that this is indeed the builtin default layout. The layout
    // resolution below will correctly handle this.
    let layout_path = maybe_layout_path
        .clone()
        .unwrap_or(PathBuf::from(DEFAULT_LAYOUT_NAME));

    let file_info = |path: PathBuf| {
        // Saved validation needs the layout identity only. SwitchSession resolves it at use.
        let metadata = if mode == ConfigRead::Saved {
            LayoutMetadata::default()
        } else {
            metadata_from_path_with(&path, mode)
        };
        Some(LayoutInfo::File(path.display().to_string(), metadata))
    };
    let exists = |path: &Path| {
        // Runtime metadata is best-effort. Keep its ordinary path selection.
        if mode == ConfigRead::Saved {
            mode.exists(path)
        } else {
            Ok(path.exists())
        }
    };
    if layout_path.extension().is_some() || layout_path.components().count() > 1 {
        // An absolute path names its file wherever the layout dir is, including when there is
        // none; `dir.join` of an absolute path is that path anyway.
        let path = if layout_path.is_absolute() {
            Some(layout_path)
        } else {
            layout_dir.clone().map(|dir| dir.join(layout_path))
        };
        Ok(path.and_then(file_info))
    } else {
        // Attempt to interpret the layout as bare layout name from the layout application
        // directory.
        if let Some(layout_dir) = layout_dir.clone() {
            let file_path = layout_dir.join(&layout_path);
            if exists(&file_path)? {
                return Ok(file_info(file_path));
            }
            let file_path_with_ext = file_path.with_extension("kdl");
            if exists(&file_path_with_ext)? {
                return Ok(file_info(file_path_with_ext));
            }
        }
        // Assume a builtin layout by default
        Ok(Some(LayoutInfo::BuiltIn(layout_path.display().to_string())))
    }
}
// The unit test location.
#[path = "./unit/layout_test.rs"]
#[cfg(test)]
mod layout_test;
