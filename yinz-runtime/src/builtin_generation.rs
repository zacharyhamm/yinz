//! Keep old live servers on their builtin generation after installation exchange.
use crate::{
    errors::prelude::*,
    fs_beneath::{directory_entries, open_beneath, open_root},
};
use nix::{
    fcntl::{openat, AtFlags, OFlag},
    sys::stat::{fstatat, Mode, SFlag},
};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{ErrorKind, Read},
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, Weak},
};

/// Pin installation reads against the updater's directory exchange. The lock inode
/// is the stable `plugins` directory, so readers need no installation write access.
pub fn read_guard(data_dir: &Path) -> Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = data_dir.join("plugins");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_DIRECTORY)
        .open(&path)
        .with_context(|| format!("open builtin generation lock {}", path.display()))?;
    file.lock_shared()
        .context("pin builtin installation generation")?;
    Ok(file)
}

/// File URLs into the installed tree use the same generation protection as builtin tags.
pub fn source_read_guard(source: &Path) -> Result<Option<std::fs::File>> {
    let data_dir = source.ancestors().find_map(|ancestor| {
        (ancestor.file_name().is_some_and(|name| name == "builtins")
            && ancestor
                .parent()?
                .file_name()
                .is_some_and(|name| name == "plugins"))
        .then(|| ancestor.parent().and_then(Path::parent))
        .flatten()
    });
    data_dir.map(read_guard).transpose()
}

pub fn builtin_path(data_dir: &Path, tag: &str) -> Result<PathBuf> {
    use crate::builtins::{lookup, Destination};
    let builtin = lookup(tag).with_context(|| format!("unknown builtin plugin '{tag}'"))?;
    anyhow::ensure!(
        !matches!(builtin.destination, Destination::Sdk { .. }),
        "builtin plugin '{tag}' has no Scheme source"
    );
    let path = source_path(&data_dir.join("plugins/builtins").join(format!("{tag}.scm")))?;
    anyhow::ensure!(
        path.exists(),
        "builtin plugin is missing at {}; reinstall Yinz with --data-dir {}",
        path.display(),
        data_dir.display()
    );
    Ok(path)
}

static GENERATIONS: LazyLock<Mutex<HashMap<PathBuf, Weak<Generation>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct Generation {
    _root: Option<File>,
    identity: Option<(u64, u64)>,
    state: Mutex<State>,
}

struct State {
    snapshot: Snapshot,
    /// Source metadata when `snapshot` was taken; unchanged trees are not copied again.
    fingerprint: Option<Fingerprint>,
    switched: bool,
}

struct Snapshot {
    _directory: tempfile::TempDir,
    root: PathBuf,
    unreadable_web_assets: Vec<PathBuf>,
}

type FileFingerprint = (u64, u64, i64, i64, i64, i64);
type Fingerprint = Vec<(PathBuf, Option<FileFingerprint>)>;

/// Held for the entire plugin-host lifetime, including worker cleanup.
pub struct SessionGeneration {
    _generation: Option<Arc<Generation>>,
}

pub fn pin_session_generation(data_dir: &Path) -> Result<SessionGeneration> {
    let lock = read_guard(data_dir)?;
    let data_dir = data_dir
        .canonicalize()
        .context("resolve builtin generation data directory")?;
    let mut registry = GENERATIONS
        .lock()
        .map_err(|_| anyhow!("builtin generation registry is poisoned"))?;
    if let Some(generation) = registry.get(&data_dir).and_then(Weak::upgrade) {
        return Ok(SessionGeneration {
            _generation: Some(generation),
        });
    }
    // Absence is also a generation: an already running binary must never begin
    // loading files first installed by a later release.
    let root = open_installed_root(&lock)?;
    let identity = directory_identity(root.as_ref())?;
    let fingerprint = root.as_ref().map(fingerprint).transpose()?;
    let snapshot = snapshot(root.as_ref(), &data_dir.join("plugins/builtins"))?;
    let generation = Arc::new(Generation {
        _root: root,
        identity,
        state: Mutex::new(State {
            snapshot,
            fingerprint,
            switched: false,
        }),
    });
    registry.insert(data_dir, Arc::downgrade(&generation));
    Ok(SessionGeneration {
        _generation: Some(generation),
    })
}

/// Preserve normal disk-edit reloads until the installed directory is exchanged.
/// Subsequent loads by that old server use its private snapshot, including in
/// supervised compilation subprocesses which cannot share an in-memory registry.
pub fn source_path(source: &Path) -> Result<PathBuf> {
    let Some(root) = source.ancestors().find(|ancestor| {
        ancestor.file_name().is_some_and(|name| name == "builtins")
            && ancestor
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|name| name == "plugins")
    }) else {
        return Ok(source.to_owned());
    };
    let data_dir = root
        .parent()
        .and_then(Path::parent)
        .context("builtin source has no data directory")?;
    let Ok(data_dir) = data_dir.canonicalize() else {
        return Ok(source.to_owned());
    };
    let generation = GENERATIONS
        .lock()
        .map_err(|_| anyhow!("builtin generation registry is poisoned"))?
        .get(&data_dir)
        .and_then(Weak::upgrade);
    let Some(generation) = generation else {
        return Ok(source.to_owned());
    };
    let relative = source
        .strip_prefix(root)
        .context("resolve builtin generation source")?;
    anyhow::ensure!(
        relative
            .components()
            .all(|component| matches!(component, Component::Normal(_) | Component::CurDir)),
        "builtin source escapes its generation"
    );
    let lock = read_guard(&data_dir)?;
    let mut state = generation
        .state
        .lock()
        .map_err(|_| anyhow!("builtin generation is poisoned"))?;
    if !state.switched {
        let current = open_installed_root(&lock)?;
        if directory_identity(current.as_ref())? == generation.identity {
            // Inspect before copying so a racing edit triggers another refresh on access.
            if let Some(current) = current {
                let fingerprint = Some(fingerprint(&current)?);
                if state.fingerprint != fingerprint {
                    state.snapshot = snapshot(Some(&current), root)?;
                    state.fingerprint = fingerprint;
                }
            }
            return Ok(source.to_owned());
        }
        state.switched = true;
    }
    Ok(state.snapshot.root.join(relative))
}

/// Report denied reads from the selected snapshot even if the host can bypass file modes.
pub fn check_retained_web_assets(directory: &Path, opened: Option<&File>) -> Result<()> {
    let registry = GENERATIONS
        .lock()
        .map_err(|_| anyhow!("builtin generation registry is poisoned"))?;
    // A reloaded plugin may already carry a snapshot path instead of its installed path.
    for generation in registry.values().filter_map(Weak::upgrade) {
        let state = generation
            .state
            .lock()
            .map_err(|_| anyhow!("builtin generation is poisoned"))?;
        let Ok(relative) = directory.strip_prefix(&state.snapshot.root) else {
            continue;
        };
        let assets = &state.snapshot.unreadable_web_assets;
        if assets.is_empty() {
            break;
        }
        let deny = |path: &Path| {
            Err(std::io::Error::from(ErrorKind::PermissionDenied))
                .with_context(|| format!("open asset {}", path.display()))
        };
        let identity = directory_identity(opened)?;
        let root = opened
            .map(|_| open_root(&state.snapshot.root))
            .transpose()?;
        let depth = relative.components().count();
        for asset in assets {
            if relative.starts_with(asset) {
                return deny(asset);
            }
            let Some(root) = &root else {
                continue;
            };
            // The filesystem can resolve different spellings to the same directory.
            let ancestor: PathBuf = asset.iter().take(depth).collect();
            let path = asset
                .strip_prefix(&ancestor)
                .context("resolve retained asset within requested directory")?;
            if !path.as_os_str().is_empty()
                && directory_identity(Some(&open_beneath(root, &ancestor)?))? == identity
            {
                return deny(path);
            }
        }
        break;
    }
    Ok(())
}

fn open_installed_root(plugins: &File) -> Result<Option<File>> {
    match openat(
        plugins,
        "builtins",
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => Ok(Some(File::from(fd))),
        Err(nix::errno::Errno::ENOENT) => Ok(None),
        Err(error) => Err(error).context("open installed builtin generation"),
    }
}

fn directory_identity(directory: Option<&File>) -> Result<Option<(u64, u64)>> {
    directory
        .map(|directory| {
            let metadata = directory.metadata().context("inspect builtin generation")?;
            Ok((metadata.dev(), metadata.ino()))
        })
        .transpose()
}

pub const WEB_ASSET_FILE_LIMIT: u64 = 2 * 1024 * 1024;

pub fn web_asset_mime(path: &Path) -> Option<&'static str> {
    Some(match path.extension()?.to_str()? {
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "shortcut" => "application/x-apple-shortcut",
        "webmanifest" => "application/manifest+json",
        "json" => "application/json",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => return None,
    })
}
fn retained_source(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|extension| extension.to_str()),
        Some("scm" | "ss" | "sld")
    ) || web_asset_mime(path).is_some()
}

enum SourceEntry {
    Directory,
    File(File, fs::Metadata),
    UnreadableWebAsset,
}

fn walk_sources(
    directory: &File,
    relative: &Path,
    depth: usize,
    visited: &mut usize,
    visit: &mut impl FnMut(&Path, SourceEntry) -> Result<()>,
) -> Result<()> {
    anyhow::ensure!(
        depth <= 64,
        "builtin source generation exceeds maximum depth"
    );
    visit(relative, SourceEntry::Directory)?;
    for name in directory_entries(directory)? {
        *visited += 1;
        anyhow::ensure!(
            *visited <= 4096,
            "builtin source generation has too many entries"
        );
        let kind = SFlag::from_bits_truncate(
            fstatat(directory, name.as_os_str(), AtFlags::AT_SYMLINK_NOFOLLOW)
                .context("inspect builtin generation entry")?
                .st_mode,
        ) & SFlag::S_IFMT;
        let name = Path::new(&name);
        let path = relative.join(name);
        if kind == SFlag::S_IFDIR {
            let child = openat(
                directory,
                name,
                OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
                Mode::empty(),
            )
            .context("open builtin generation directory")?;
            walk_sources(&File::from(child), &path, depth + 1, visited, visit)?;
        } else if kind == SFlag::S_IFREG && retained_source(name) {
            let input = match open_beneath(directory, name) {
                Ok(input) => input,
                Err(error)
                    if web_asset_mime(name).is_some()
                        && error
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|error| error.kind() == ErrorKind::PermissionDenied) =>
                {
                    visit(&path, SourceEntry::UnreadableWebAsset)?;
                    continue;
                },
                Err(error) => return Err(error),
            };
            let metadata = input.metadata().context("inspect opened builtin source")?;
            anyhow::ensure!(
                metadata.is_file(),
                "builtin source changed into a special file"
            );
            visit(&path, SourceEntry::File(input, metadata))?;
        }
    }
    Ok(())
}

fn fingerprint(source: &File) -> Result<Fingerprint> {
    let mut entries = Vec::new();
    walk_sources(source, Path::new(""), 0, &mut 0, &mut |path, entry| {
        let metadata = match entry {
            SourceEntry::Directory => return Ok(()),
            SourceEntry::UnreadableWebAsset => None,
            SourceEntry::File(_, metadata) => Some((
                metadata.ino(),
                metadata.len(),
                metadata.mtime(),
                metadata.mtime_nsec(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            )),
        };
        entries.push((path.to_owned(), metadata));
        Ok(())
    })?;
    Ok(entries)
}

fn snapshot(source: Option<&File>, installed: &Path) -> Result<Snapshot> {
    const SOURCE_FILE_LIMIT: u64 = 8 * 1024 * 1024;
    const SNAPSHOT_LIMIT: u64 = 64 * 1024 * 1024;
    let directory = tempfile::Builder::new()
        .prefix("yinz-builtin-generation-")
        .tempdir()
        .context("create private builtin generation snapshot")?;
    let root = directory
        .path()
        .canonicalize()
        .context("resolve private builtin generation snapshot")?
        .join("plugins/builtins");
    let mut snapshot = Snapshot {
        _directory: directory,
        root,
        unreadable_web_assets: Vec::new(),
    };
    if let Some(source) = source {
        let mut bytes = 0;
        walk_sources(source, Path::new(""), 0, &mut 0, &mut |relative, entry| {
            let path = snapshot.root.join(relative);
            let (input, metadata) = match entry {
                SourceEntry::Directory => {
                    return fs::create_dir_all(path).context("create builtin generation directory");
                },
                SourceEntry::UnreadableWebAsset => {
                    snapshot.unreadable_web_assets.push(relative.to_owned());
                    return Ok(());
                },
                SourceEntry::File(input, metadata) => (input, metadata),
            };
            let web_asset = web_asset_mime(relative).is_some();
            let file_limit = if web_asset {
                WEB_ASSET_FILE_LIMIT
            } else {
                SOURCE_FILE_LIMIT
            };
            let mut output = File::create(&path).context("create retained builtin source")?;
            let copied = if metadata.len() > file_limit {
                file_limit + 1
            } else {
                std::io::copy(&mut input.take(file_limit + 1), &mut output)
                    .context("retain builtin source generation")?
            };
            if web_asset && copied > file_limit {
                // Keep the site's size error after exchange without retaining unservable bytes.
                output
                    .set_len(0)
                    .context("discard oversized web asset bytes")?;
                output
                    .set_len(file_limit + 1)
                    .context("retain oversized web asset size")?;
                return Ok(());
            }
            bytes += copied;
            anyhow::ensure!(
                copied <= file_limit && bytes <= SNAPSHOT_LIMIT,
                "builtin source generation exceeds source limits at {}",
                installed.join(relative).display()
            );
            Ok(())
        })?;
    }
    Ok(snapshot)
}

#[cfg(test)]
#[path = "unit/builtin_generation.rs"]
mod tests;
