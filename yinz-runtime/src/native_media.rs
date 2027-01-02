//! Prove and retain a specific shared directory for one native attachment.
use crate::{errors::prelude::*, fs_beneath};
use anyhow::ensure;
use nix::{
    errno::Errno,
    fcntl::{openat, OFlag},
    sys::stat::Mode,
    unistd::{unlinkat, UnlinkatFlags},
};
use rand::distr::{Alphanumeric, SampleString};
use std::{
    fs::File,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};
use yinz_types::render_negotiation::{MediaProof, MAX_IMAGES_PER_FILE, MAX_SHARED_PARTS};

const PROBE_PREFIX: &str = "yinz-native-probe-";
pub const IMAGE_PREFIX: &str = "yinz-native-image-";
const TOKEN_LEN: usize = 16;

/// Smaller images travel inline; staging a file costs more than copying them.
pub const SHARED_MEDIA_MIN_BYTES: usize = 256 * 1024;
/// The largest decoded image either peer stages or reads, equal to the Kitty decode limit.
pub const MAX_SHARED_IMAGE_BYTES: usize = 104_857_600;
/// Maximum outstanding chunked transfers, also enforced by the receiving terminal.
pub const VIEWER_MEDIA_ENTRIES: usize = 32;
/// Shared files need no transfer slot or open descriptor. Leave room for two
/// frames of a 4K surface split into 256-pixel tiles, under the same byte cap.
pub const VIEWER_SHARED_ENTRIES: usize = 256;
/// Bytes one viewer may retain at once, across its active and retired streams.
pub const VIEWER_MEDIA_BYTES: usize = 128 * 1024 * 1024;

// A viewer with nothing outstanding can always take any image the reader would accept.
const _: () = assert!(VIEWER_MEDIA_BYTES >= MAX_SHARED_IMAGE_BYTES && VIEWER_MEDIA_ENTRIES > 0);

/// The most inline residency and transfer-chunk bytes any native frame may carry to a viewer
/// that agreed chunked media, and the allowance of one that also has a shared root. Without a
/// shared root the allowance adapts to the link, within the bounds below. Larger images
/// continue in later frames, one un-ACKed chunk frame at a time.
pub const PORTABLE_FRAME_MEDIA_BYTES: usize = 8 * 1024 * 1024;
/// An adaptive allowance never falls below this, however slow the link is.
pub const PORTABLE_FRAME_MEDIA_MIN_BYTES: usize = 16 * 1024;
/// The adaptive allowance of a viewer that has not acknowledged any media yet.
pub const PORTABLE_FRAME_MEDIA_START_BYTES: usize = 64 * 1024;
/// An adaptive allowance never exceeds this, however fast the link is. Two images of 1 MiB
/// redrawn together still fit in one frame; with less room, the second would stay blank for as
/// long as the redraws outpace the ACKs. It also bounds how long an image that does not
/// compress can hold back text on a slow link, after one that compressed well made the link
/// look fast.
pub const PORTABLE_FRAME_MEDIA_MAX_BYTES: usize = 2 * 1024 * 1024;
const _: () = assert!(
    PORTABLE_FRAME_MEDIA_MIN_BYTES <= PORTABLE_FRAME_MEDIA_START_BYTES
        && PORTABLE_FRAME_MEDIA_START_BYTES <= PORTABLE_FRAME_MEDIA_MAX_BYTES
        && PORTABLE_FRAME_MEDIA_MAX_BYTES <= PORTABLE_FRAME_MEDIA_BYTES
);
/// Room left in a portable frame for cells, records, sideband and the IPC envelope.
pub const PORTABLE_FRAME_HEADROOM_BYTES: usize = 32 * 1024 * 1024;

// A frame carrying its full media allowance stays far below the IPC frame limit.
const _: () = assert!(
    PORTABLE_FRAME_MEDIA_BYTES + PORTABLE_FRAME_HEADROOM_BYTES <= crate::consts::MAX_IPC_FRAME_LEN
);

/// Retained media held against one viewer's budget.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MediaUsage {
    pub entries: usize,
    pub bytes: usize,
}

/// Why a budget declined a reservation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The viewer already retains its maximum number of entries.
    Entries,
    /// The reservation would exceed the viewer's remaining bytes.
    Bytes,
    /// The reservation can never fit, even with nothing retained.
    TooLarge,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Refusal::Entries => "entry limit reached",
            Refusal::Bytes => "byte limit reached",
            Refusal::TooLarge => "larger than the shared media limit",
        })
    }
}

#[derive(Debug)]
struct BudgetInner {
    limit: MediaUsage,
    used: Mutex<MediaUsage>,
}

/// One viewer's accounting for retained media: staged files, and the transfer buffers
/// and assembled images of chunked portable delivery. Reserve before allocating; the
/// returned lease gives its share back when dropped.
#[derive(Clone, Debug)]
pub struct MediaBudget(Arc<BudgetInner>);

impl MediaBudget {
    pub fn new(limit_entries: usize, limit_bytes: usize) -> Self {
        Self(Arc::new(BudgetInner {
            limit: MediaUsage {
                entries: limit_entries,
                bytes: limit_bytes,
            },
            used: Mutex::new(MediaUsage::default()),
        }))
    }

    /// The production budget for a viewer without a shared root.
    pub fn viewer() -> Self {
        Self::new(VIEWER_MEDIA_ENTRIES, VIEWER_MEDIA_BYTES)
    }

    pub fn shared_viewer() -> Self {
        Self::new(VIEWER_SHARED_ENTRIES, VIEWER_MEDIA_BYTES)
    }

    fn used(&self) -> MutexGuard<'_, MediaUsage> {
        // Usage is updated in single assignments, so a poisoned value is still consistent.
        self.0.used.lock().unwrap_or_else(|poisoned| {
            self.0.used.clear_poison();
            poisoned.into_inner()
        })
    }

    pub fn try_reserve(&self, bytes: usize) -> std::result::Result<MediaLease, Refusal> {
        self.reserve(bytes, self.0.limit.entries)
    }

    /// A failed shared file write can fall back to chunking. Even a local
    /// viewer may only assemble the usual number of transfers at once.
    pub fn try_reserve_transfer(&self, bytes: usize) -> std::result::Result<MediaLease, Refusal> {
        self.reserve(bytes, self.0.limit.entries.min(VIEWER_MEDIA_ENTRIES))
    }

    fn reserve(&self, bytes: usize, entries: usize) -> std::result::Result<MediaLease, Refusal> {
        let limit = self.0.limit;
        if bytes > limit.bytes.min(MAX_SHARED_IMAGE_BYTES) || limit.entries == 0 {
            return Err(Refusal::TooLarge);
        }
        let mut used = self.used();
        if used.entries >= entries {
            return Err(Refusal::Entries);
        }
        if bytes > limit.bytes - used.bytes {
            return Err(Refusal::Bytes);
        }
        *used = MediaUsage {
            entries: used.entries + 1,
            bytes: used.bytes + bytes,
        };
        Ok(MediaLease {
            budget: self.clone(),
            bytes,
        })
    }

    pub fn usage(&self) -> MediaUsage {
        *self.used()
    }

    pub fn limit(&self) -> MediaUsage {
        self.0.limit
    }
}

/// One retained entry's share of a viewer budget, returned exactly once on drop.
#[derive(Debug)]
pub struct MediaLease {
    budget: MediaBudget,
    bytes: usize,
}

impl MediaLease {
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

impl Drop for MediaLease {
    fn drop(&mut self) {
        let mut used = self.budget.used();
        let released = used
            .entries
            .checked_sub(1)
            .zip(used.bytes.checked_sub(self.bytes));
        debug_assert!(released.is_some(), "media lease released twice");
        let (entries, bytes) = released.unwrap_or_default();
        *used = MediaUsage { entries, bytes };
    }
}

pub fn directory() -> PathBuf {
    std::env::temp_dir()
}

#[derive(Clone, Debug)]
pub struct MediaRoot {
    path: PathBuf,
    fd: Arc<File>,
}

impl MediaRoot {
    pub fn open(path: &Path) -> Result<Self> {
        let path = path
            .canonicalize()
            .context("resolve native media directory")?;
        let fd = fs_beneath::open_root(&path).context("pin native media directory")?;
        Ok(Self {
            path,
            fd: Arc::new(fd),
        })
    }

    fn open_media(&self, name: &str, prefix: &str, len: usize) -> Result<File> {
        let suffix = name
            .strip_prefix(prefix)
            .context("invalid native media basename")?;
        ensure!(
            suffix.len() == 6 && suffix.bytes().all(|b| b.is_ascii_alphanumeric()),
            "invalid native media basename"
        );
        let file =
            fs_beneath::open_beneath(&self.fd, Path::new(name)).context("open native media")?;
        let metadata = file.metadata().context("inspect native media")?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == nix::unistd::geteuid().as_raw()
                && metadata.mode() & 0o777 == 0o600
                && metadata.len() == len as u64,
            "invalid native media owner, mode, type or length"
        );
        Ok(file)
    }

    fn read(&self, name: &str, prefix: &str, len: usize) -> Result<Vec<u8>> {
        let file = self.open_media(name, prefix, len)?;
        // Room for the expected pixels and the extra byte that detects growth.
        let mut bytes = Vec::with_capacity(len + 1);
        file.take(len as u64 + 1)
            .read_to_end(&mut bytes)
            .context("copy native media")?;
        ensure!(bytes.len() == len, "native media changed length");
        Ok(bytes)
    }

    fn image_name<'a>(&self, path: &'a [u8]) -> Result<&'a str> {
        let path = std::str::from_utf8(path).context("invalid native image path")?;
        let (parent, basename) = path
            .rsplit_once('/')
            .context("expected absolute native image path")?;
        ensure!(
            Some(parent) == self.path.to_str(),
            "native image outside proven directory"
        );
        Ok(basename)
    }

    pub fn read_image(&self, path: &[u8], len: usize) -> Result<Vec<u8>> {
        ensure!(
            len <= MAX_SHARED_IMAGE_BYTES,
            "native image exceeds size limit"
        );
        self.read(self.image_name(path)?, IMAGE_PREFIX, len)
    }

    /// Copy a frame's shared images in wire order. Workers read disjoint destinations,
    /// so neither a set of tiles nor a single large image needs a second assembly copy.
    pub fn read_images(
        &self,
        images: &[(&[u8], usize)],
        allow_parts: bool,
    ) -> Result<Vec<Vec<u8>>> {
        if let &[(path, len)] = images
            && !path.contains(&0)
        {
            return self.read_image(path, len).map(|pixels| vec![pixels]);
        }
        let mut total = 0;
        let mut files = 0;
        let mut requests = Vec::new();
        // Empty paths continue the preceding file. Only consecutive shared
        // residencies in this frame can share an open file, with no seeks.
        for group in images.chunk_by(|_, next| next.0.is_empty()) {
            let names = group[0].0;
            ensure!(
                !names.is_empty() && group.len() <= MAX_IMAGES_PER_FILE,
                "invalid shared image group"
            );
            let mut len = 0;
            for &(_, size) in group {
                ensure!(
                    size != 0 && size <= MAX_SHARED_IMAGE_BYTES - len,
                    "invalid shared image size"
                );
                len += size;
            }
            ensure!(
                len <= VIEWER_MEDIA_BYTES - total,
                "shared frame exceeds size limit"
            );
            total += len;
            let paths: Vec<_> = names
                .split(|b| *b == 0)
                .take(MAX_SHARED_PARTS + 1)
                .collect();
            let count = paths.len();
            ensure!(
                allow_parts || (count == 1 && group.len() == 1),
                "shared image parts were not agreed"
            );
            ensure!(
                count == 1 || group.len() == 1,
                "cannot continue a split image"
            );
            files += count;
            ensure!(
                count <= MAX_SHARED_PARTS && files <= VIEWER_SHARED_ENTRIES,
                "too many shared image files"
            );
            let part_len = len.div_ceil(count);
            ensure!(len.div_ceil(part_len) == count, "empty shared image part");
            requests.push((paths, part_len, len, group));
        }
        enum Destination<'a> {
            Images(&'a [(&'a [u8], usize)], &'a mut [Vec<u8>]),
            Part(&'a mut [u8]),
        }
        let mut pixels = vec![Vec::new(); images.len()];
        let mut rest = pixels.as_mut_slice();
        let mut jobs = Vec::with_capacity(files);
        for (paths, part_len, len, group) in requests {
            let (dst, remaining) = rest.split_at_mut(group.len());
            rest = remaining;
            if paths.len() == 1 {
                jobs.push((paths[0], len, Destination::Images(group, dst)));
            } else {
                dst[0] = vec![0; len];
                for (path, part) in paths.into_iter().zip(dst[0].chunks_mut(part_len)) {
                    jobs.push((path, part.len(), Destination::Part(part)));
                }
            }
        }
        let jobs = Mutex::new(jobs.into_iter());
        let copy = || -> Result<()> {
            loop {
                let next = jobs.lock().unwrap_or_else(|e| e.into_inner()).next();
                let Some((path, len, destination)) = next else {
                    return Ok(());
                };
                let mut file = self.open_media(self.image_name(path)?, IMAGE_PREFIX, len)?;
                match destination {
                    Destination::Images(group, outputs) => {
                        // Read each tile into its own final buffer. Only the
                        // file is shared, so a surviving tile pins no others.
                        for (&(_, size), dst) in group.iter().zip(outputs) {
                            dst.reserve_exact(size);
                            Read::by_ref(&mut file)
                                .take(size as u64)
                                .read_to_end(dst)
                                .context("copy shared image")?;
                            ensure!(dst.len() == size, "short shared image");
                        }
                    },
                    Destination::Part(dst) => {
                        file.read_exact(dst).context("copy shared image part")?
                    },
                }
                ensure!(
                    file.read(&mut [0]).context("check shared image length")? == 0,
                    "native media changed length"
                );
            }
        };
        let workers = total
            .div_ceil(4 * 1024 * 1024)
            .min(files)
            .min(MAX_SHARED_PARTS);
        if workers > 1 {
            let available = std::thread::available_parallelism().map_or(1, |n| n.get());
            std::thread::scope(|scope| -> Result<()> {
                // A failed spawn just leaves more work for the calling thread.
                let readers: Vec<_> = (1..workers.min(available))
                    .filter_map(|_| std::thread::Builder::new().spawn_scoped(scope, copy).ok())
                    .collect();
                copy()?;
                for reader in readers {
                    reader
                        .join()
                        .map_err(|_| anyhow!("shared image reader panicked"))??;
                }
                Ok(())
            })?;
        } else {
            copy()?;
        }
        drop(jobs);
        Ok(pixels)
    }

    pub fn answer(&self, proof: &MediaProof) -> Result<Vec<u8>> {
        ensure!(
            self.path.to_str() == Some(&proof.root),
            "different native media root"
        );
        let tokens = self.read(&proof.basename, PROBE_PREFIX, 2 * TOKEN_LEN)?;
        ensure!(
            tokens[..TOKEN_LEN] == proof.challenge,
            "native media challenge mismatch"
        );
        Ok(tokens[TOKEN_LEN..].to_vec())
    }

    // Only the name and lease live until ACK. Close the descriptor after writing.
    fn create_file(&self, prefix: &str) -> Result<(MediaFile, File)> {
        for _ in 0..32 {
            let suffix = Alphanumeric.sample_string(&mut rand::rng(), 6);
            let basename = format!("{prefix}{suffix}");
            let flags = OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_CLOEXEC;
            match openat(
                &*self.fd,
                basename.as_str(),
                flags,
                Mode::S_IRUSR | Mode::S_IWUSR,
            ) {
                Ok(fd) => {
                    return Ok((
                        MediaFile {
                            root: self.clone(),
                            basename,
                            lease: None,
                        },
                        fd.into(),
                    ))
                },
                Err(Errno::EEXIST) => continue,
                Err(error) => {
                    return Err(error).context("create file in pinned native media directory")
                },
            }
        }
        bail!("unable to allocate a unique native media basename")
    }

    /// Stage `bytes` under a lease reserved for exactly that length. On failure the
    /// partial file is unlinked and the lease returned before the error is.
    pub fn write_image(&self, bytes: &[u8], lease: MediaLease) -> Result<MediaFile> {
        self.write_images(&[bytes], lease)
    }

    /// Stage a run of tiles without first concatenating their pixels in memory.
    pub fn write_images(&self, images: &[&[u8]], lease: MediaLease) -> Result<MediaFile> {
        ensure!(
            !images.is_empty() && images.len() <= MAX_IMAGES_PER_FILE,
            "invalid image count"
        );
        let len = images
            .iter()
            .try_fold(0usize, |n, bytes| n.checked_add(bytes.len()))
            .context("shared image size overflow")?;
        ensure!(
            lease.bytes() == len,
            "native image lease covers {} bytes, not {}",
            lease.bytes(),
            len
        );
        let (mut image, mut file) = self
            .create_file(IMAGE_PREFIX)
            .context("create native image")?;
        image.lease = Some(lease);
        // The server's umask can differ from the client that created the probe.
        let metadata = file.metadata().context("inspect staged native image")?;
        ensure!(
            metadata.mode() & 0o777 == 0o600,
            "staged native image requires mode 0600"
        );
        for bytes in images {
            file.write_all(bytes).context("stage native image")?;
        }
        Ok(image)
    }
}

/// Owns a staging entry in the pinned directory until its probe or frame is released.
/// An image also owns its budget lease, released only after the file is unlinked.
pub struct MediaFile {
    root: MediaRoot,
    basename: String,
    // Fields drop after `Drop::drop` unlinks the file, so the budget never covers less
    // than what is on disk.
    lease: Option<MediaLease>,
}

impl MediaFile {
    /// Size of the staged image charged to the viewer, or zero for a probe.
    pub fn image_bytes(&self) -> usize {
        self.lease.as_ref().map_or(0, MediaLease::bytes)
    }

    pub fn path(&self) -> PathBuf {
        self.root.path.join(&self.basename)
    }
}

impl Drop for MediaFile {
    fn drop(&mut self) {
        unlinkat(
            &*self.root.fd,
            self.basename.as_str(),
            UnlinkatFlags::NoRemoveDir,
        )
        .context("remove staged native media")
        .non_fatal();
    }
}

pub struct Probe {
    pub root: MediaRoot,
    pub offer: MediaProof,
    pub expected: [u8; TOKEN_LEN],
    _file: MediaFile,
}

impl Probe {
    pub fn create(path: &Path) -> Result<Self> {
        Self::create_in(MediaRoot::open(path).context("open native probe directory")?)
    }

    fn create_in(root: MediaRoot) -> Result<Self> {
        let (probe, mut file) = root
            .create_file(PROBE_PREFIX)
            .context("create native media probe")?;
        let challenge = uuid::Uuid::new_v4().into_bytes();
        let expected = uuid::Uuid::new_v4().into_bytes();
        file.write_all(&challenge)
            .context("write native challenge")?;
        file.write_all(&expected).context("write native response")?;
        let offer = MediaProof {
            root: root
                .path
                .to_str()
                .context("invalid native root encoding")?
                .into(),
            basename: probe.basename.clone(),
            challenge: challenge.into(),
        };
        Ok(Self {
            root,
            offer,
            expected,
            _file: probe,
        })
    }
}

#[cfg(test)]
#[path = "unit/native_media_tests.rs"]
mod tests;
