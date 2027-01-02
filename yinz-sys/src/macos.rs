//! Process facts that only XNU and dyld know.

/// Whether the process has exited and only waits to be reaped, or `None` if it cannot be read.
///
/// XNU finds a zombie only when this query's argument is nonzero. sysinfo passes zero.
#[expect(
    unsafe_code,
    reason = "no safe crate passes the argument that finds a zombie"
)]
pub fn is_zombie(pid: i32) -> Option<bool> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = i32::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: `info` is writable for the size passed with it, and the call keeps no pointer.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            1,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    // SAFETY: proc_bsdinfo is plain integers, and `zeroed` initialized every byte.
    let info = unsafe { info.assume_init() };
    (read == size).then_some(info.pbi_status == libc::SZOMB)
}

/// The Mach-O header of the running executable, with its load commands.
#[expect(
    unsafe_code,
    reason = "dyld hands out the loaded image as a raw pointer"
)]
pub fn running_image() -> Option<&'static [u8]> {
    /// The size of `mach_header_64`. Yinz's supported macOS architectures are 64-bit.
    const HEADER: usize = 32;
    unsafe extern "C" {
        // A byte pointer avoids libc's deprecated historical Mach header types.
        fn _dyld_get_image_header(index: u32) -> *const u8;
    }
    // SAFETY: the call takes any index and returns null for one that is not loaded.
    let header = unsafe { _dyld_get_image_header(0) };
    if header.is_null() {
        return None;
    }
    // SAFETY: image 0 is the main executable. dyld keeps its header mapped and unchanged for the
    // life of the process.
    let prefix = unsafe { std::slice::from_raw_parts(header, HEADER) };
    let commands = u32::from_le_bytes(prefix[20..24].try_into().ok()?) as usize;
    // SAFETY: the kernel and dyld mapped and validated `sizeofcmds` bytes of load commands
    // directly after the header before this program could start.
    Some(unsafe { std::slice::from_raw_parts(header, HEADER + commands) })
}

/// The identity of the filesystem that holds `file`, in native `fsid_t` word order.
#[expect(unsafe_code, reason = "libc keeps the words of fsid_t private")]
pub fn filesystem_id(file: impl std::os::fd::AsFd) -> std::io::Result<[i32; 2]> {
    let id = rustix::fs::fstatfs(file)?.f_fsid;
    // SAFETY: Darwin declares fsid_t as `struct { int32_t val[2]; }`, which has the layout of
    // this array. transmute also checks that the sizes match.
    Ok(unsafe { std::mem::transmute::<libc::fsid_t, [i32; 2]>(id) })
}
