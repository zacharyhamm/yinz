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
    use std::os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    };
    let mut directory = root.try_clone().context("retain plugin source root")?;
    let parts: Vec<_> = path.components().collect();
    for (index, component) in parts.iter().enumerate() {
        let Component::Normal(name) = component else {
            bail!("noncanonical module path")
        };
        let name = std::ffi::CString::new(name.as_bytes()).context("module path contains NUL")?;
        let mut flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
        if index + 1 != parts.len() {
            flags |= libc::O_DIRECTORY;
        }
        let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error()).context("open module path component");
        }
        directory = unsafe { File::from_raw_fd(fd) };
    }
    Ok(directory)
}

// Enumerate the pinned directory itself, including on platforms without /proc/self/fd.
pub fn directory_entries(directory: &File) -> Result<Vec<std::ffi::OsString>> {
    use nix::fcntl::{openat, OFlag};
    use std::os::{fd::IntoRawFd, unix::ffi::OsStringExt};
    // Open an independent stream so enumeration cannot advance a retained descriptor's offset.
    let duplicate = openat(
        directory,
        ".",
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC,
        nix::sys::stat::Mode::empty(),
    )
    .context("open directory stream")?
    .into_raw_fd();
    let stream = unsafe { libc::fdopendir(duplicate) };
    if stream.is_null() {
        unsafe {
            libc::close(duplicate);
        }
        return Err(std::io::Error::last_os_error()).context("list confined directory");
    }
    struct Directory(*mut libc::DIR);
    impl Drop for Directory {
        fn drop(&mut self) {
            unsafe {
                libc::closedir(self.0);
            }
        }
    }
    let stream = Directory(stream);
    let mut result = Vec::new();
    loop {
        // readdir's end/error distinction is platform-specific; errno is supplied by nix.
        nix::errno::Errno::clear();
        let entry = unsafe { libc::readdir(stream.0) };
        if entry.is_null() {
            let error = nix::errno::Errno::last_raw();
            anyhow::ensure!(error == 0, "read confined directory failed: {error}");
            break;
        }
        let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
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
