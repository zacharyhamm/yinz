#include <libproc.h>
#include <mach-o/dyld.h>
#include <stdbool.h>
#include <stdint.h>
#include <unistd.h>

// proc_pidinfo returns the vnode backing the mapped Mach-O header even when
// the installed executable's directory entry has been exchanged.
bool yinz_running_image_matches(uint64_t device, uint64_t inode) {
    struct proc_regionwithpathinfo region = {0};
    uintptr_t header = (uintptr_t)_dyld_get_image_header(0);
    int size = proc_pidinfo(getpid(), PROC_PIDREGIONPATHINFO, header,
                            &region, sizeof(region));
    return header && size == (int)sizeof(region) &&
           header >= region.prp_prinfo.pri_address &&
           header - region.prp_prinfo.pri_address < region.prp_prinfo.pri_size &&
           (uint32_t)region.prp_vip.vip_vi.vi_stat.vst_dev == device &&
           region.prp_vip.vip_vi.vi_stat.vst_ino == inode;
}
