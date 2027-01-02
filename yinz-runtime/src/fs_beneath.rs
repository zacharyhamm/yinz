//! Descriptor-relative reads that refuse symlinks and special-file blocking.
use crate::errors::prelude::*;
use std::{
    fs::File,
    path::{Component, Path},
};

pub fn open_root(path: &Path) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .context("open confined root")
}

// Pin each directory descriptor so a symlink swap after canonicalization cannot escape the root.
pub fn open_beneath(root: &File, path: &Path) -> Result<File> {
    use nix::fcntl::{openat, OFlag};
    let mut directory = root.try_clone().context("retain plugin source root")?;
    let parts: Vec<_> = path.components().collect();
    for (index, component) in parts.iter().enumerate() {
        let Component::Normal(name) = component else {
            bail!("noncanonical module path")
        };
        let mut flags = OFlag::O_RDONLY | OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK;
        if index + 1 != parts.len() {
            flags |= OFlag::O_DIRECTORY;
        }
        // Callers look for an io::Error to tell why a file did not open.
        directory = openat(&directory, *name, flags, nix::sys::stat::Mode::empty())
            .map_err(std::io::Error::from)
            .context("open module path component")?
            .into();
    }
    Ok(directory)
}

// Enumerate the pinned directory itself, including on platforms without /proc/self/fd.
pub fn directory_entries(directory: &File) -> Result<Vec<std::ffi::OsString>> {
    use std::os::unix::ffi::OsStringExt;
    // This opens an independent stream, so enumeration cannot advance a retained
    // descriptor's offset.
    let stream = rustix::fs::Dir::read_from(directory).context("open directory stream")?;
    let mut result = Vec::new();
    for entry in stream {
        let entry = entry.context("read confined directory")?;
        let name = entry.file_name().to_bytes();
        if name != b"." && name != b".." {
            result.push(std::ffi::OsString::from_vec(name.to_vec()));
        }
        anyhow::ensure!(
            result.len() <= 4096,
            "confined directory has too many entries"
        );
    }
    result.sort();
    Ok(result)
}

#[cfg(test)]
#[path = "unit/fs_beneath.rs"]
mod tests;
