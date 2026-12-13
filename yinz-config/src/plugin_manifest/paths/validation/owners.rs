//! Validation acquisitions prepay their release. Only successful adoption
//! transfers that obligation from the readable descriptor to a stream.
use super::*;
use std::{os::fd::IntoRawFd, ptr::NonNull};

pub(super) fn attempt_cost(call: Call<'_>, entry_comparison: bool) -> usize {
    match call {
        Call::OpenAt { .. } | Call::Scoped(_) => 2,
        #[cfg(target_os = "linux")]
        Call::Qualify(_) => 2,
        Call::ReadLink { capacity, .. } => 1 + capacity.div_ceil(64),
        _ => 1 + usize::from(entry_comparison),
    }
}

// Keep validation-only owners separate from discovery's public handoff.
// In tests bracket the actual close so even immediate fd reuse is observable.
pub(super) struct Owner(Option<OwnedFd>);
impl Owner {
    pub(super) fn new(fd: OwnedFd) -> Self {
        Self(Some(fd))
    }
}
impl AsFd for Owner {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_ref().expect("live owner").as_fd()
    }
}
#[cfg(test)]
impl Drop for Owner {
    fn drop(&mut self) {
        let fd = self.as_fd().as_raw_fd();
        audit::closing(fd, true);
        drop(self.0.take());
        audit::closing(fd, false);
    }
}
pub(super) enum Cursor<'a> {
    Base(BorrowedFd<'a>),
    Reached(Owner),
}
impl AsFd for Cursor<'_> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Base(fd) => *fd,
            Self::Reached(owner) => owner.as_fd(),
        }
    }
}

pub(super) struct Stream<'a> {
    dir: NonNull<libc::DIR>,
    fd: RawFd,
    observations: &'a dyn Observations,
}
#[cfg(target_os = "linux")]
impl AsFd for Stream<'_> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: fdopendir owns this descriptor until the guard closes it.
        unsafe { BorrowedFd::borrow_raw(self.fd) }
    }
}
impl Drop for Stream<'_> {
    fn drop(&mut self) {
        self.observations.release(self.fd, true, true);
        // SAFETY: this guard uniquely owns the adopted directory stream.
        unsafe { libc::closedir(self.dir.as_ptr()) };
        self.observations.release(self.fd, true, false);
    }
}

impl<'a> Proof<'a> {
    pub(super) fn open(
        &mut self,
        site: &Site,
        fd: BorrowedFd<'_>,
        call: Call<'_>,
    ) -> ProofResult<Owner> {
        self.open_fd(site, fd, call).map(Owner::new)
    }

    fn open_fd(&mut self, site: &Site, fd: BorrowedFd<'_>, call: Call<'_>) -> ProofResult<OwnedFd> {
        if site.side == Rooted
            && site.operation == Op::ForwardSearchOpen
            && let Call::OpenAt { name, .. } = call
        {
            let attempt_name = if let Some(expanded) = site.expanded_name() {
                let mut copy = site.clone();
                copy.operation = Op::CopyScopedName;
                Some(self.copy_expanded_name(&copy, expanded)?)
            } else {
                None
            };
            let scoped = self.request(
                site,
                Request {
                    fd: fd.as_raw_fd(),
                    phase: None,
                    call: Call::Scoped(name),
                },
            );
            if !matches!(&scoped, Err(e) if e.reason == Reason::Exhausted) {
                self.scoped.push(ScopedAttempt {
                    stage: site.stage,
                    recovered_prefix: site.recovered_prefix,
                    position: site.position,
                    name: attempt_name.unwrap_or_else(|| name.to_owned()),
                    errno: scoped.as_ref().err().and_then(|e| e.errno),
                });
            }
            match scoped {
                Ok(fd) => return Ok(fd.directory()),
                Err(e) if e.errno.is_some_and(native::unsupported) => {},
                Err(e) => return Err(e),
            }
        }
        self.request(
            site,
            Request {
                fd: fd.as_raw_fd(),
                phase: None,
                call,
            },
        )
        .map(Reply::directory)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn qualify(
        &mut self,
        mut site: Site,
        input: Input<'_, '_, '_>,
        selection: Option<Tuple>,
    ) -> ProofResult<Option<ManifestNativeMiss>> {
        site.operation = Op::QualificationOpen;
        site.expected = selection;
        let reply = self.request(
            &site,
            Request {
                fd: input.manifest_parent.as_raw_fd(),
                phase: None,
                call: Call::Qualify(input.path),
            },
        );
        let owner = match reply {
            Ok(Reply::Qualified(fd)) => Owner::new(fd),
            Err(error) if selection.is_none() => return error.miss().map(Some),
            Err(error) => return Err(error),
            _ => unreachable!("qualification reply"),
        };
        let Some(selection) = selection else {
            drop(owner);
            site.native = Some(NativeOperation::QualificationOpen);
            return Err(site.stop(Reason::Changed));
        };
        site.operation = Op::QualificationHeldStat;
        let held = self.stat(&site, owner.as_fd(), Call::Stat)?;
        self.compare(&mut site, selection, held)?;
        Ok(None)
    }

    pub(super) fn stream(
        &mut self,
        site: &mut Site,
        parent: BorrowedFd<'_>,
    ) -> ProofResult<Stream<'a>> {
        site.operation = Op::ReadableOpen;
        let fd = self.open_fd(
            site,
            parent,
            Call::OpenAt {
                name: c".",
                flags: libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            },
        )?;
        site.operation = Op::Adopt;
        let raw = fd.as_raw_fd();
        let adopted = self.charge(site, 1).and_then(|()| {
            #[cfg(test)]
            let injected = self.observations.adoption_error(site, raw);
            #[cfg(not(test))]
            let injected: Option<i32> = None;
            let ptr = if let Some(error) = injected {
                // SAFETY: the test shim sets only this thread's native errno.
                unsafe { *errno_slot() = error };
                std::ptr::null_mut()
            } else {
                // SAFETY: fd remains owned until the stream takes it on success.
                unsafe { libc::fdopendir(raw) }
            };
            NonNull::new(ptr).ok_or_else(|| site.io(errno()))
        });
        match adopted {
            Err(error) => {
                self.observations.release(raw, false, true);
                drop(fd);
                self.observations.release(raw, false, false);
                Err(error)
            },
            Ok(dir) => {
                let stream = Stream {
                    dir,
                    fd: fd.into_raw_fd(),
                    observations: self.observations,
                };
                #[cfg(test)]
                self.observations
                    .adopted(raw, unsafe { libc::dirfd(dir.as_ptr()) });
                Ok(stream)
            },
        }
    }

    pub(super) fn read(
        &mut self,
        site: &Site,
        stream: &mut Stream<'_>,
    ) -> ProofResult<Option<CString>> {
        self.charge(site, 1)?;
        if let Some(result) = self.observations.read(site) {
            let Some(name) = result.map_err(|e| site.io(e))? else {
                return Ok(None);
            };
            let bytes = name.as_bytes_with_nul();
            // SAFETY: scripted bytes remain owned throughout the copy.
            return unsafe { self.record_name(site, bytes.as_ptr(), bytes.len()) }.map(Some);
        }
        stream.native_read(self, site)
    }

    // SAFETY: the caller must retain exclusive access to the record. Bytes
    // through the first NUL are initialized and within the supplied extent.
    unsafe fn record_name(
        &mut self,
        site: &Site,
        ptr: *const u8,
        extent: usize,
    ) -> ProofResult<CString> {
        let mut work = site.clone();
        work.operation = Op::ScanEntry;
        for index in 0..extent {
            if index % 64 == 0 {
                self.charge(&work, 1)?;
            }
            // SAFETY: stop before padding, within the checked record.
            if unsafe { *ptr.add(index) } == 0 {
                if index == 0 {
                    break;
                }
                work.operation = Op::CopyEntry;
                let len = index + 1;
                self.charge(&work, len.div_ceil(64))?;
                // SAFETY: exactly one final NUL, checked above.
                let owned = unsafe {
                    CStr::from_bytes_with_nul_unchecked(std::slice::from_raw_parts(ptr, len))
                }
                .to_owned();
                #[cfg(test)]
                self.observations.copied_entry(&owned);
                return Ok(owned);
            }
        }
        Err(work.stop(Reason::InvalidRecord))
    }
}

impl Stream<'_> {
    fn native_read(&mut self, proof: &mut Proof<'_>, site: &Site) -> ProofResult<Option<CString>> {
        // SAFETY: the current thread's errno slot remains valid through the call.
        // No tracing, allocations, or even another errno accessor before capture.
        unsafe {
            let slot = errno_slot();
            *slot = 0;
            // SAFETY: the guard holds the adopted stream until the name is copied.
            #[cfg(test)]
            let injected = self.observations.raw_read_error(*slot);
            #[cfg(not(test))]
            let injected: Option<i32> = None;
            let entry = if let Some(error) = injected {
                *slot = error;
                std::ptr::null_mut()
            } else {
                libc::readdir(self.dir.as_ptr())
            };
            if entry.is_null() {
                let saved = *slot;
                return if saved == 0 {
                    Ok(None)
                } else {
                    Err(site.io(saved))
                };
            }
            // d_reclen includes the header and any trailing padding. Avoid a
            // reference to the whole dirent (the returned record can be shorter).
            let offset = std::mem::offset_of!(libc::dirent, d_name);
            let extent = usize::from((*entry).d_reclen)
                .checked_sub(offset)
                .filter(|&n| n > 0)
                .ok_or_else(|| site.stop(Reason::InvalidRecord))?;
            let ptr = entry.cast::<u8>().add(offset);
            proof.record_name(site, ptr, extent).map(Some)
        }
    }
}
