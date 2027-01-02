//! The C allocator.

/// Returns free heap pages to the system. Does nothing without glibc.
#[cfg_attr(
    all(target_os = "linux", target_env = "gnu", not(miri)),
    expect(unsafe_code, reason = "no safe crate wraps malloc_trim")
)]
pub fn trim() {
    #[cfg(all(target_os = "linux", target_env = "gnu", not(miri)))]
    // SAFETY: malloc_trim is thread-safe, releases only free chunks and accepts any padding.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Frees a buffer and returns its pages to the system at once, which glibc otherwise postpones
/// until the top of that heap is free. Only frees the buffer without glibc.
#[cfg_attr(
    all(target_os = "linux", target_env = "gnu"),
    expect(
        unsafe_code,
        reason = "discarding mapped pages is unsafe in every crate"
    )
)]
#[cfg_attr(
    not(all(target_os = "linux", target_env = "gnu")),
    expect(unused_mut, reason = "only glibc needs the pages discarded")
)]
pub fn discard(mut buffer: Vec<u8>) {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let page = rustix::param::page_size();
        let start = buffer.as_ptr().align_offset(page);
        let length = buffer.len().saturating_sub(start) / page * page;
        if length > 0 {
            // SAFETY: the range is whole pages inside this exclusively owned buffer, so it
            // touches no other allocation and no allocator metadata. Its pages then read as
            // zero, which u8 accepts. The buffer stays mapped and is freed as usual, also if
            // the kernel declines.
            unsafe {
                let pages = buffer[start..].as_mut_ptr();
                // Miri has no such call, so let it check the range with the same effect.
                #[cfg(miri)]
                pages.write_bytes(0, length);
                #[cfg(not(miri))]
                libc::madvise(pages.cast(), length, libc::MADV_DONTNEED);
            }
        }
    }
    drop(buffer);
}

#[cfg(test)]
#[path = "unit/heap.rs"]
mod tests;
