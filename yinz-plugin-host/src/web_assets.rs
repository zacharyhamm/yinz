//! Bounded, descriptor-anchored freezing of a public asset tree.
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Component, Path},
};
use yinz_runtime::{
    builtin_generation::{check_retained_web_assets, web_asset_mime, WEB_ASSET_FILE_LIMIT},
    errors::prelude::*,
    fs_beneath::{directory_entries, open_beneath, open_root},
};
use yinz_types::web::StaticFile;

pub(crate) fn freeze(bytes: Vec<u8>, content_type: &'static str) -> StaticFile {
    let hash = Sha256::digest(&bytes);
    let hex: String = hash[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    StaticFile {
        bytes: bytes.into(),
        content_type,
        etag: format!("\"{hex}\""),
    }
}
/// Resolve only normal relative components from an already trusted source parent.
pub(crate) fn load_directory(
    data_dir: &Path,
    source: &Path,
    directory: &str,
) -> Result<BTreeMap<String, StaticFile>> {
    let _guard = yinz_runtime::builtin_generation::source_read_guard(source)?;
    let _builtin_guard = if directory.starts_with("builtin:") {
        Some(yinz_runtime::builtin_generation::read_guard(data_dir)?)
    } else {
        None
    };
    let (installed_source, relative) = if let Some(relative) = directory.strip_prefix("builtin:") {
        (
            data_dir.join("plugins/builtins/web.scm"),
            Path::new(relative),
        )
    } else {
        (source.to_owned(), Path::new(directory))
    };
    anyhow::ensure!(
        !relative.as_os_str().is_empty()
            && relative
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "asset directory must be a confined relative path"
    );
    let installed_base = installed_source
        .parent()
        .context("plugin source has no parent")?;
    (|| {
        let selected_source = yinz_runtime::builtin_generation::source_path(&installed_source)?;
        let base = selected_source
            .parent()
            .context("plugin source has no parent")?;
        let root = open_root(base).and_then(|base| open_beneath(&base, relative));
        check_retained_web_assets(&base.join(relative), root.as_ref().ok())?;
        let root = root?;
        anyhow::ensure!(
            root.metadata().context("inspect asset root")?.is_dir(),
            "asset root is not a directory"
        );
        load_tree(root)
    })()
    .with_context(|| {
        format!(
            "load assets from {}",
            installed_base.join(relative).display()
        )
    })
}

pub(crate) fn load_tree(root: File) -> Result<BTreeMap<String, StaticFile>> {
    let mut pending = vec![(root, String::new(), 0usize)];
    let mut files = BTreeMap::new();
    let mut total = 0usize;
    let mut count = 0usize;
    let mut visited = 0usize;
    while let Some((directory, prefix, depth)) = pending.pop() {
        anyhow::ensure!(depth <= 6, "asset tree exceeds depth 6");
        for name in directory_entries(&directory)? {
            visited += 1;
            anyhow::ensure!(visited <= 4096, "asset tree has too many entries");
            let name = name.to_str().context("asset filename must be UTF-8")?;
            let path = format!("{prefix}{name}");
            let file = open_beneath(&directory, Path::new(name))
                .with_context(|| format!("open asset {path}"))?;
            let metadata = file.metadata().context("inspect asset entry")?;
            if metadata.is_dir() {
                pending.push((file, format!("{path}/"), depth + 1));
                continue;
            }
            anyhow::ensure!(metadata.is_file(), "asset entry is not a regular file");
            let Some(content_type) = web_asset_mime(Path::new(name)) else {
                continue;
            };
            count += 1;
            anyhow::ensure!(
                count <= 256 && metadata.len() <= WEB_ASSET_FILE_LIMIT,
                "asset file count or size exceeded at {path}"
            );
            let mut bytes = Vec::new();
            file.take(WEB_ASSET_FILE_LIMIT + 1)
                .read_to_end(&mut bytes)
                .context("freeze asset bytes")?;
            total += bytes.len();
            anyhow::ensure!(
                bytes.len() as u64 <= WEB_ASSET_FILE_LIMIT && total <= 8 * 1024 * 1024,
                "asset tree size exceeded at {path}"
            );
            files.insert(path, freeze(bytes, content_type));
        }
    }
    Ok(files)
}
#[cfg(test)]
#[path = "unit/web_assets.rs"]
mod tests;
