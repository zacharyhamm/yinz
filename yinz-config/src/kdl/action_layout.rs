//! The layout that a `NewTab` or `OverrideLayout` line names, read while the line is parsed.
//!
//! A layout that does not load must not take the rest of the configuration with it, so such an
//! action is kept without a layout (see [`Action::unresolved_layout`]) and is refused when it
//! runs.
use super::action::child;
use super::*;
use yinz_types::input::actions::LayoutSource;

/// The children that [`LayoutNotes::Transfer`] adds. They exist only in the text that a live
/// update or a client resume sends to its replacement.
const UNRESOLVED: &str = "layout_unresolved";
const FOUND_IN: &str = "layout_dir";

/// How to write actions that name a layout.
#[derive(Clone, Copy)]
pub(crate) enum LayoutNotes<'a> {
    /// As the user writes them.
    None,
    /// With what the reader of a transferred configuration cannot see: that a layout was not
    /// loaded, and that it came from elsewhere than where `options` and the session's
    /// `layout_dir` look.
    Transfer {
        options: &'a Options,
        layout_dir: Option<&'a Path>,
    },
}

impl LayoutNotes<'_> {
    pub(super) fn annotate(self, action: &Action, mut node: KdlNode) -> KdlNode {
        let Self::Transfer {
            options,
            layout_dir,
        } = self
        else {
            return node;
        };
        if action.unresolved_layout().is_some() {
            let children = node.ensure_children();
            children.nodes_mut().push(child(UNRESOLVED, true));
            if let Some(dir) = action.unresolved_layout_dir() {
                children
                    .nodes_mut()
                    .push(child(FOUND_IN, dir.display().to_string()));
            }
            return node;
        }
        if let Action::OverrideLayout {
            layout_source: Some(source),
            ..
        } = action
        {
            let LayoutSource {
                reference,
                is_default,
            } = source;
            let children = node.ensure_children();
            // A later layer can name another default layout or another folder.
            let default = options.default_layout.as_deref();
            if *is_default && reference.layout != default.unwrap_or(Path::new("default")) {
                let layout = reference.layout.display().to_string();
                children.nodes_mut().push(child("layout", layout));
            }
            if let Some(dir) = reference.layout_dir.as_deref()
                && Some(dir) != options.layout_dir.as_deref().or(layout_dir)
            {
                let dir = dir.display().to_string();
                children.nodes_mut().push(child(FOUND_IN, dir));
            }
            return node;
        }
        let Action::NewTab {
            layout_source,
            tiled_layout: Some(_),
            ..
        } = action
        else {
            return node;
        };
        let reference = layout_source.as_ref().or(options.default_layout.as_ref());
        if reference.is_some_and(|reference| crate::layout::is_layout_path(reference)) {
            return node;
        }
        let (Some(_), Some(layout_dir)) = (&options.layout_dir, layout_dir) else {
            return node;
        };
        let mut noted = node.clone();
        let children = noted.ensure_children();
        children
            .nodes_mut()
            .push(child(FOUND_IN, layout_dir.display().to_string()));
        let reread = action::from_kdl_with(&noted, options, ConfigRead::Transfer);
        if reread.is_ok_and(|reread| &reread == action) {
            noted
        } else {
            node
        }
    }
}

pub(super) struct LoadedLayout {
    pub(super) tab_name: Option<String>,
    pub(super) tiled: TiledPaneLayout,
    pub(super) floating: Vec<FloatingPaneLayout>,
    pub(super) swap_tiled: Vec<SwapTiledLayout>,
    pub(super) swap_floating: Vec<SwapFloatingLayout>,
}

pub(super) fn lookup_dir(
    line: &KdlDocument,
    reference: &Path,
    options: &Options,
) -> Option<PathBuf> {
    if crate::layout::is_layout_path(reference) {
        return None;
    }
    kdl_child_string_value_for_entry(line, FOUND_IN)
        .map(PathBuf::from)
        .or_else(|| options.layout_dir.clone())
}

/// The layout for the action whose children are `line`: the one it names, else the default
/// layout. `None` when it does not load. A save fails instead when the file cannot be read, so
/// that it does not write over a configuration it could not check.
pub(super) fn load(
    line: &KdlDocument,
    reference: Option<&Path>,
    cwd: Option<PathBuf>,
    options: &Options,
    mode: ConfigRead,
) -> Result<Option<LoadedLayout>, ConfigError> {
    if kdl_child_bool_value_for_entry(line, UNRESOLVED) == Some(true) {
        return Ok(None);
    }
    let reference = reference.or(options.default_layout.as_deref());
    let layout_dir = lookup_dir(line, reference.unwrap_or(Path::new("default")), options);
    match read(reference, layout_dir, cwd, mode) {
        Ok((_, layout)) => Ok(Some(layout)),
        Err(error) if mode == ConfigRead::Saved && cannot_be_checked(&error) => Err(error),
        Err(_) => Ok(None),
    }
}

/// Whether the file exists and its contents could not be seen.
fn cannot_be_checked(error: &ConfigError) -> bool {
    matches!(error, ConfigError::IoPath(io, _) if io.kind() != std::io::ErrorKind::NotFound)
        && !is_invalid_text(error)
}

/// A path is relative to the working directory, and a bare name is looked up in the layout dir.
fn locate(reference: &Path) -> PathBuf {
    if crate::layout::is_layout_path(reference) {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(reference)
    } else {
        reference.to_path_buf()
    }
}

/// The layout with the path it was read from.
fn read(
    reference: Option<&Path>,
    layout_dir: Option<PathBuf>,
    cwd: Option<PathBuf>,
    mode: ConfigRead,
) -> Result<(String, LoadedLayout), ConfigError> {
    let (path, text, swap) = crate::layout::stringified_from_path_or_default_with(
        reference.map(locate).as_ref(),
        layout_dir,
        mode,
    )?;
    let mut layout = crate::kdl::layout::from_kdl_with(
        &text,
        Some(path.clone()),
        swap.as_ref().map(|(f, p)| (f.as_str(), p.as_str())),
        cwd,
        mode,
    )?;
    if layout.tabs.len() > 1 {
        let error = KdlError {
            error_message: "Tab layout cannot itself have tabs".to_owned(),
            src: Some(NamedSource::new(path, text)),
            offset: None,
            len: None,
            help_message: None,
        };
        return Err(ConfigError::KdlError(error));
    }
    let (tab_name, tiled, floating) = match layout.tabs.pop() {
        Some(tab) => tab,
        None => {
            let (tiled, floating) = layout.template.unwrap_or_default();
            (None, tiled, floating)
        },
    };
    Ok((
        path,
        LoadedLayout {
            tab_name,
            tiled,
            floating,
            swap_tiled: layout.swap_tiled_layouts,
            swap_floating: layout.swap_floating_layouts,
        },
    ))
}

/// Why the layout that an unresolved action names does not load: its path, the line if one is
/// known, and the reason. `Err` holds the path of a layout that does load now.
pub(crate) fn diagnose(reference: &Path, layout_dir: Option<&Path>) -> Result<String, String> {
    let dir = layout_dir.map(Path::to_path_buf);
    let error = match read(Some(reference), dir, None, ConfigRead::Checked) {
        Ok((path, _)) => return Err(path),
        Err(error) => error,
    };
    let missing = matches!(&error, ConfigError::IoPath(io, _)
        if io.kind() == std::io::ErrorKind::NotFound);
    if missing && let Some(path) = layout_path(reference, layout_dir) {
        return Ok(format!("{}: The layout was not found", path.display()));
    }
    Ok(error.diagnostic_message())
}

pub(crate) fn layout_path(reference: &Path, layout_dir: Option<&Path>) -> Option<PathBuf> {
    let path = if crate::layout::is_layout_path(reference) {
        locate(reference)
    } else {
        layout_dir?.join(reference)
    };
    Some(path.with_extension("kdl"))
}

pub(crate) fn can_load(reference: &Path, layout_dir: Option<&Path>) -> bool {
    read(
        Some(reference),
        layout_dir.map(Path::to_owned),
        None,
        ConfigRead::Checked,
    )
    .is_ok()
}
