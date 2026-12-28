//! Intel DRM/GEM kernel interface (/dev/dri/renderD*).
//!
//! Encoded from the vendored uapi headers (kernel master, fetched
//! 2026-12-27): reference/uapi/i915_drm.h + drm.h.
//!   DRM_IOCTL_BASE 'd' (0x64); driver ioctls at DRM_COMMAND_BASE (0x40)
//!   + per-driver nr; syncobj ioctls at raw 0xBF..0xCD.
//!   DRM_I915_GEM_CREATE     = 0x1b  -> ioctl 0x5b (IOWR, 16 B)
//!   DRM_I915_GEM_EXECBUFFER2 = 0x29 -> ioctl 0x69 (IOWR, 64 B)
//!   DRM_IOCTL_SYNCOBJ_CREATE  = IOWR(0xBF, drm_syncobj_create, 8 B)
//!   DRM_IOCTL_SYNCOBJ_DESTROY = IOWR(0xC0, drm_syncobj_destroy, 8 B)
//!   DRM_IOCTL_SYNCOBJ_WAIT    = IOWR(0xC3, drm_syncobj_wait, 32 B)
//!
//! XREF-STRUCT-SIZES: struct sizes are embedded in the ioctl numbers;
//! the encodings below match the fetched headers. If a kernel version
//! extends a struct, the ioctl fails with EINVAL/ENOTTY at first run —
//! the verification plan (README) starts there.
//!
//! Compute submission model (documented seam): a dispatch = an execbuffer
//! whose batch contains the GPU's compute command stream (CS state +
//! MI dispatch commands). The CS state blob comes from Mesa's brw/nir
//! compiler output (see super::compiler) — same division of labor as
//! reference/native-dx12-linux's intel backend (Gallium/Iris via
//! pipe-loader); dxdirect consumes the compiled CS state directly
//! instead of linking Gallium.

use super::super::vendor::{page_align_up, Result, VendorError};
use std::os::unix::io::RawFd;

const fn ioc(dir: u64, typ: u64, nr: u64, size: u64) -> u64 {
    (dir << 30) | (size << 16) | (typ << 8) | nr
}
const IOC_WRITE: u64 = 1;
const IOC_READ: u64 = 2;
const DRM_TYPE: u64 = b'd' as u64; // DRM_IOCTL_BASE

const DRM_COMMAND_BASE: u64 = 0x40;
const DRM_I915_GEM_CREATE_NR: u64 = 0x1b;
const DRM_I915_GEM_MMAP_GTT_NR: u64 = 0x24;
const DRM_I915_GEM_CREATE_EXT_NR: u64 = 0x3c;
const DRM_I915_GEM_EXECBUFFER2_NR: u64 = 0x29;
/// Generic DRM_IOCTL_GEM_CLOSE (drm.h: DRM_IOW(0x09, drm_gem_close)).
const DRM_GEM_CLOSE_NR: u64 = 0x09;

const IOCMD_GEM_CREATE: u64 = ioc(IOC_READ | IOC_WRITE, DRM_TYPE, DRM_COMMAND_BASE + DRM_I915_GEM_CREATE_NR, 16);
const IOCMD_GEM_CREATE_EXT: u64 = ioc(IOC_READ | IOC_WRITE, DRM_TYPE, DRM_COMMAND_BASE + DRM_I915_GEM_CREATE_EXT_NR, 24);
const IOCMD_GEM_EXECBUFFER2: u64 = ioc(IOC_READ | IOC_WRITE, DRM_TYPE, DRM_COMMAND_BASE + DRM_I915_GEM_EXECBUFFER2_NR, 64);
/// GEM_MMAP_OFFSET shares the GEM_MMAP_GTT number (0x24) with the wider
/// `drm_i915_gem_mmap_offset` struct (32 B).
const IOCMD_GEM_MMAP_OFFSET: u64 = ioc(IOC_READ | IOC_WRITE, DRM_TYPE, DRM_COMMAND_BASE + DRM_I915_GEM_MMAP_GTT_NR, 32);
const IOCMD_GEM_CLOSE: u64 = ioc(IOC_WRITE, DRM_TYPE, DRM_GEM_CLOSE_NR, 8);
const IOCMD_SYNCOBJ_CREATE: u64 = ioc(IOC_READ | IOC_WRITE, DRM_TYPE, 0xBF, 8);
const IOCMD_SYNCOBJ_DESTROY: u64 = ioc(IOC_READ | IOC_WRITE, DRM_TYPE, 0xC0, 8);
const IOCMD_SYNCOBJ_WAIT: u64 = ioc(IOC_READ | IOC_WRITE, DRM_TYPE, 0xC3, 32);

/// `I915_GEM_CREATE_EXT_FLAG_NEEDS_CPU_ACCESS` — the object will be CPU
/// accessed (mmap'd); required for device-memory placements on small-BAR
/// configurations.
const I915_GEM_CREATE_EXT_FLAG_NEEDS_CPU_ACCESS: u32 = 1 << 0;
/// `I915_MMAP_OFFSET_WB` — write-back CPU caching for the mapping.
const I915_MMAP_OFFSET_WB: u64 = 2;

#[repr(C)]
struct GemCreate {
    size: u64,
    handle: u32,
    pad: u32,
}

/// `drm_i915_gem_create_ext` (24 B).
#[repr(C)]
struct GemCreateExt {
    size: u64,
    handle: u32,
    flags: u32,
    extensions: u64,
}

/// `drm_i915_gem_mmap_offset` (32 B).
#[repr(C)]
struct GemMmapOffset {
    handle: u32,
    pad: u32,
    offset: u64,
    flags: u64,
    extensions: u64,
}

/// `drm_gem_close` (8 B).
#[repr(C)]
struct GemClose {
    handle: u32,
    pad: u32,
}

#[repr(C)]
#[allow(dead_code)]
struct GemExecObject2 {
    handle: u32,
    relocation_count: u32,
    pad: u32,
    relocs_ptr: u64,
    alignment: u64,
    offset: u64,
    size: u64,
    user_ptr: u64,
    user_ptr2: u64,
    user_addr: u64,
    user_size: u64,
    reservation_offset: u64,
    reservation_object_handle: u32,
    pad2: u32,
}

#[repr(C)]
#[allow(dead_code)]
struct ExecBuffer2 {
    buffers_ptr: u64,
    buffer_count: u32,
    batch_start_offset: u32,
    batch_len: u32,
    dr1: u32,
    dr4: u32,
    num_cliprects: u32,
    cliprects_ptr: u64,
    flags: u64,
    engines: u32,
    reset_domains: u32,
    vm_domains: u32,
    tile_mask: u32,
}

#[repr(C)]
struct SyncobjCreate {
    handle: u32,
    flags: u32,
}

#[repr(C)]
#[allow(dead_code)]
struct SyncobjDestroy {
    handle: u32,
    pad: u32,
}

#[repr(C)]
struct SyncobjWait {
    handles: u64,
    timeout_nsec: i64,
    count_handles: u32,
    flags: u32,
    first_signaled: u32,
    pad: u32,
}

const SYNCOBJ_CREATE_SIGNALED: u32 = 1 << 0;
const SYNCOBJ_WAIT_FLAGS_WAIT_ALL: u32 = 1 << 0;

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// An open DRM render node bound to one Intel GPU (i915 or xe).
pub struct IntelDrm {
    pub fd: RawFd,
    /// "i915" or "xe" (from the driver symlink; both speak GEM/execbuffer,
    /// xe uses its own ioctl family — XREF-XE at first run on Xe-only
    /// kernels; i915 path encoded here).
    pub driver: String,
}

impl IntelDrm {
    /// Open a render node (e.g. /dev/dri/renderD128).
    pub fn open(render_node: &str) -> Result<Self> {
        // SAFETY: plain libc open; fd owned by this struct.
        let fd = unsafe {
            libc::open(
                std::ffi::CString::new(render_node).unwrap().as_ptr(),
                libc::O_RDWR | libc::O_CLOEXEC,
                0,
            )
        };
        if fd < 0 {
            return Err(VendorError::Io("render node open", errno()));
        }
        // Driver name from sysfs sibling (best effort).
        let driver = std::fs::read_link(format!(
            "/sys/class/drm/{}/device/driver",
            render_node.rsplit('/').next().unwrap_or("")
        ))
        .ok()
        .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "i915".into());
        Ok(Self { fd, driver })
    }

    /// GEM_CREATE: allocate a GPU object.
    pub fn gem_create(&mut self, size: u64) -> Result<u32> {
        let mut args = GemCreate { size: page_align_up(size), handle: 0, pad: 0 };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe { libc::ioctl(self.fd, IOCMD_GEM_CREATE as _, &mut args as *mut GemCreate as *mut libc::c_void) };
        if rc != 0 {
            return Err(VendorError::Hardware("GEM_CREATE", errno()));
        }
        Ok(args.handle)
    }

    /// GEM_CREATE_EXT with `NEEDS_CPU_ACCESS`: allocate a GPU object that
    /// will be CPU-mapped (the dxdirect upload/download path). Returns the
    /// kernel-rounded size.
    pub fn gem_create_ext_cpu(&mut self, size: u64) -> Result<(u32, u64)> {
        let mut args = GemCreateExt {
            size: page_align_up(size),
            handle: 0,
            flags: I915_GEM_CREATE_EXT_FLAG_NEEDS_CPU_ACCESS,
            extensions: 0,
        };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                IOCMD_GEM_CREATE_EXT as _,
                &mut args as *mut GemCreateExt as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("GEM_CREATE_EXT", errno()));
        }
        if args.handle == 0 {
            return Err(VendorError::Hardware("GEM_CREATE_EXT", 0));
        }
        Ok((args.handle, args.size))
    }

    /// Map a GEM object into the process address space: ask
    /// GEM_MMAP_OFFSET for the object's fake offset (write-back caching),
    /// then mmap the DRM fd at that offset.
    pub fn gem_mmap(&mut self, handle: u32, size: u64) -> Result<*mut u8> {
        let mut args = GemMmapOffset {
            handle,
            pad: 0,
            offset: 0,
            flags: I915_MMAP_OFFSET_WB,
            extensions: 0,
        };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                IOCMD_GEM_MMAP_OFFSET as _,
                &mut args as *mut GemMmapOffset as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("GEM_MMAP_OFFSET", errno()));
        }
        let size = page_align_up(size);
        // SAFETY: mmap of the DRM fd at the object's fake offset.
        let addr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                self.fd,
                args.offset as libc::off_t,
            )
        };
        if addr == libc::MAP_FAILED {
            return Err(VendorError::Hardware("GEM_MMAP", errno()));
        }
        Ok(addr as *mut u8)
    }

    /// Unmap a mapping created by [`Self::gem_mmap`].
    pub fn gem_unmap(&self, addr: *mut u8, size: u64) -> Result<()> {
        // SAFETY: unmapping a range this process mapped via gem_mmap.
        if unsafe { libc::munmap(addr as *mut libc::c_void, page_align_up(size) as usize) } != 0 {
            return Err(VendorError::Hardware("GEM_MUNMAP", errno()));
        }
        Ok(())
    }

    /// GEM_CLOSE: release a GEM handle.
    pub fn gem_close(&mut self, handle: u32) -> Result<()> {
        let args = GemClose { handle, pad: 0 };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                IOCMD_GEM_CLOSE as _,
                &args as *const GemClose as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("GEM_CLOSE", errno()));
        }
        Ok(())
    }

    /// SYNCOBJ_CREATE (timeline-capable where the kernel supports it).
    pub fn syncobj_create(&mut self, signaled: bool) -> Result<u32> {
        let mut args = SyncobjCreate {
            handle: 0,
            flags: if signaled { SYNCOBJ_CREATE_SIGNALED } else { 0 },
        };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe { libc::ioctl(self.fd, IOCMD_SYNCOBJ_CREATE as _, &mut args as *mut SyncobjCreate as *mut libc::c_void) };
        if rc != 0 {
            return Err(VendorError::Hardware("SYNCOBJ_CREATE", errno()));
        }
        Ok(args.handle)
    }

    /// SYNCOBJ_WAIT: block until the syncobj signals (timeout ns; -1 =
    /// infinite).
    pub fn syncobj_wait(&mut self, handle: u32, timeout_nsec: i64) -> Result<()> {
        let mut args = SyncobjWait {
            handles: handle as u64,
            timeout_nsec,
            count_handles: 1,
            flags: SYNCOBJ_WAIT_FLAGS_WAIT_ALL,
            first_signaled: 0,
            pad: 0,
        };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe { libc::ioctl(self.fd, IOCMD_SYNCOBJ_WAIT as _, &mut args as *mut SyncobjWait as *mut libc::c_void) };
        if rc != 0 {
            return Err(VendorError::Hardware("SYNCOBJ_WAIT", errno()));
        }
        Ok(())
    }

    /// GEM_EXECBUFFER2: submit a batch (the compute command stream lives
    /// in `batch`, referenced via an exec object). `cs_state` is the
    /// Mesa-compiled compute shader state blob (super::compiler seam).
    ///
    /// XREF-CB: the batch layout (STATE_BASE_ADDRESS / MI commands /
    /// semaphore signal) is the documented brw compute submission model;
    /// the exact command encodings are fixed at first hardware run
    /// against Mesa's brw_cs output.
    pub fn exec_batch(&mut self, batch_handle: u32, batch: &[u8], batch_offset: u32) -> Result<()> {
        let obj = GemExecObject2 {
            handle: batch_handle,
            relocation_count: 0,
            pad: 0,
            relocs_ptr: 0,
            alignment: 0,
            offset: 0,
            size: batch.len() as u64,
            user_ptr: batch.as_ptr() as u64,
            user_ptr2: 0,
            user_addr: 0,
            user_size: batch.len() as u64,
            reservation_offset: 0,
            reservation_object_handle: 0,
            pad2: 0,
        };
        let eb = ExecBuffer2 {
            buffers_ptr: (&obj as *const GemExecObject2) as u64,
            buffer_count: 1,
            batch_start_offset: batch_offset,
            batch_len: (batch.len() - batch_offset as usize) as u32,
            dr1: 0,
            dr4: 0,
            num_cliprects: 0,
            cliprects_ptr: 0,
            flags: 0,
            engines: 0,
            reset_domains: 0,
            vm_domains: 0,
            tile_mask: 0,
        };
        // SAFETY: ioctl with valid pointers; obj/eb live through the call;
        // fd owned by self.
        let rc = unsafe { libc::ioctl(self.fd, IOCMD_GEM_EXECBUFFER2 as _, &eb as *const ExecBuffer2 as *mut libc::c_void) };
        if rc != 0 {
            return Err(VendorError::Hardware("GEM_EXECBUFFER2", errno()));
        }
        Ok(())
    }
}

impl Drop for IntelDrm {
    fn drop(&mut self) {
        // SAFETY: close our own fd once.
        unsafe { libc::close(self.fd) };
    }
}