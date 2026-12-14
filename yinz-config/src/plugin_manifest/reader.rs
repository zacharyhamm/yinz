//! Read one selected manifest relative to a directory the caller already holds.

use super::{leaf::MAX_SOURCE_BYTES, Excerpt, ManifestTextError};
#[cfg(test)]
use super::{parse_manifest, PluginManifest};
use std::ffi::{CStr, CString, OsStr};
use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Error)]
pub(super) enum ManifestReadError {
    #[error("{}: {source}", Excerpt::path(.path))]
    File { path: PathBuf, source: FileError },
    #[error("{0}")]
    Parse(#[from] ManifestTextError),
}

impl fmt::Debug for ManifestReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File { .. } => fmt::Display::fmt(self, f),
            Self::Parse(error) => error.fmt(f),
        }
    }
}

#[derive(Debug, Error)]
pub(super) enum FileError {
    #[error("manifest name must be one nonempty component other than . or ..")]
    InvalidName,
    #[error("manifest name must not contain NUL")]
    Nul(#[from] std::ffi::NulError),
    #[error("selected manifest path must not end in a slash, . or .. component")]
    DirectoryForm,
    #[error("selected manifest path must end with the supplied name")]
    NameMismatch,
    #[error("cannot open manifest without following symlinks: {0}")]
    Open(#[source] io::Error),
    #[error("cannot inspect opened manifest: {0}")]
    Metadata(#[source] io::Error),
    #[error("manifest must be a regular file")]
    NotRegular,
    #[error("cannot read manifest: {0}")]
    Read(#[source] io::Error),
    #[error("manifest exceeds {MAX_SOURCE_BYTES} bytes")]
    TooLarge,
    #[error("manifest must be UTF-8: {0}")]
    Utf8(#[source] std::str::Utf8Error),
}

/// Only the name is looked up. The selected path preserves the caller's spelling
/// for diagnostics, even if the parent has since moved.
#[cfg(test)]
pub(super) fn read_manifest(
    parent: BorrowedFd<'_>,
    name: &OsStr,
    selected_path: &Path,
) -> Result<PluginManifest, ManifestReadError> {
    Ok(parse_manifest(
        selected_path,
        &read_text(parent, name, selected_path)?,
    )?)
}

pub(super) fn read_text(
    parent: BorrowedFd<'_>,
    name: &OsStr,
    selected_path: &Path,
) -> Result<String, ManifestReadError> {
    let file_error = |source| ManifestReadError::File {
        path: selected_path.to_owned(),
        source,
    };
    let mut file = open_manifest(parent, name, selected_path).map_err(file_error)?;
    let bytes = read_source(&mut file).map_err(file_error)?;
    let text = std::str::from_utf8(&bytes).map_err(|error| file_error(FileError::Utf8(error)))?;
    Ok(text.to_owned())
}

fn open_manifest(
    parent: BorrowedFd<'_>,
    name: &OsStr,
    selected_path: &Path,
) -> Result<File, FileError> {
    let name = name.as_bytes();
    if matches!(name, b"" | b"." | b"..") || name.contains(&b'/') {
        return Err(FileError::InvalidName);
    }
    let name = CString::new(name)?;
    // Path::file_name would discard a trailing slash or final dot.
    let mut segments = selected_path.as_os_str().as_bytes().rsplit(|&b| b == b'/');
    match segments.next() {
        Some(b"" | b"." | b"..") => return Err(FileError::DirectoryForm),
        Some(last) if last == name.as_bytes() => {},
        _ => return Err(FileError::NameMismatch),
    }

    let file = open_relative(parent, &name, libc::O_NOFOLLOW).map_err(FileError::Open)?;
    if !file.metadata().map_err(FileError::Metadata)?.is_file() {
        return Err(FileError::NotRegular);
    }
    Ok(file)
}

fn open_relative(parent: BorrowedFd<'_>, name: &CStr, extra_flags: i32) -> io::Result<File> {
    let flags = libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOCTTY | extra_flags;
    // SAFETY: The borrowed descriptor and NUL-terminated name live through
    // openat, and these flags do not require a mode argument.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a fresh descriptor. File takes sole ownership.
    let file = unsafe { File::from_raw_fd(fd) };
    Ok(file)
}

pub(super) fn read_provider(
    parent: BorrowedFd<'_>,
    name: &str,
    expected: super::NativePathMetadata,
) -> io::Result<Vec<u8>> {
    // Nested names and contained links are valid. Check the actual descriptor
    // against the confirmed endpoint before consuming any bytes.
    let name = CString::new(name)?;
    let mut file = open_relative(parent, &name, 0)?;
    let actual = super::paths::native::held_file(file.as_fd())?;
    if actual.file_type != libc::S_IFREG || actual.agrees(expected) != Ok(true) {
        return Err(io::Error::other(
            "agent-provider file identity changed or unconfirmed",
        ));
    }
    read_bounded(&mut file)?
        .ok_or_else(|| io::Error::other(format!("agent-provider exceeds {MAX_SOURCE_BYTES} bytes")))
}

fn read_source(file: &mut File) -> Result<Vec<u8>, FileError> {
    read_bounded(file)
        .map_err(FileError::Read)?
        .ok_or(FileError::TooLarge)
}

fn read_bounded(file: &mut File) -> io::Result<Option<Vec<u8>>> {
    // Limit the read itself even if the file grows. Probe one byte past an exact fit.
    let mut bytes = Vec::new();
    file.take((MAX_SOURCE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    Ok((bytes.len() <= MAX_SOURCE_BYTES).then_some(bytes))
}

#[cfg(test)]
#[path = "../unit/plugin_manifest_reader.rs"]
mod tests;
