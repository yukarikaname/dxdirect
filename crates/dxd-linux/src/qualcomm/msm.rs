//! Qualcomm MSM DRM kernel interface (`/dev/dri/renderD*`).
//!
//! This is the *upstream* Qualcomm GPU kernel ABI used by freedreno and
//! Turnip on Linux (aarch64 Snapdragon laptops / dev boards with
//! `CONFIG_DRM_MSM=y`). Android vendor kernels usually ship KGSL instead
//! (`crates/dxd-android`); this module covers the Linux side.
//!
//! Encoded from the kernel uapi headers fetched 2026-12-29 (kernel master):
//!   `include/uapi/drm/msm_drm.h` (MIT, Copyright Red Hat / Rob Clark)
//!   `include/uapi/drm/drm.h`
//! Structs and ioctl numbers are re-implemented here; no header text is
//! vendored.
//!
//!   DRM_IOCTL_VERSION          = IOWR('d', 0x00, 64 B)
//!   DRM_IOCTL_GEM_CLOSE        = IOW ('d', 0x09, 8 B)
//!   DRM_IOCTL_MSM_GET_PARAM    = IOWR('d', 0x40, 24 B)
//!   DRM_IOCTL_MSM_SET_PARAM    = IOW ('d', 0x41, 24 B)
//!   DRM_IOCTL_MSM_GEM_NEW      = IOWR('d', 0x42, 16 B)
//!   DRM_IOCTL_MSM_GEM_INFO     = IOWR('d', 0x43, 24 B)
//!   DRM_IOCTL_MSM_GEM_SUBMIT   = IOWR('d', 0x46, 72 B)
//!   DRM_IOCTL_MSM_WAIT_FENCE   = IOW ('d', 0x47, 32 B)
//!   DRM_IOCTL_MSM_SUBMITQUEUE_NEW   = IOWR('d', 0x4a, 12 B)
//!   DRM_IOCTL_MSM_SUBMITQUEUE_CLOSE = IOW ('d', 0x4b, 4 B)
//!   DRM_IOCTL_MSM_VM_BIND      = IOWR('d', 0x4d, 88 B)
//!
//! Execution model (modern VM_BIND path, same sequence Turnip/tinygrad use):
//!   open -> check DRM driver name == "msm" -> GET_PARAM chip/VA range ->
//!   SET_PARAM EN_VM_BIND=1 -> create a normal and a VM_BIND submitqueue.
//!   alloc -> GEM_NEW(WC|NO_SHARE) -> VM_BIND MAP op at a caller-chosen
//!   IOVA from [VA_START, VA_START+VA_SIZE) -> wait bind fence_fd ->
//!   GEM_INFO GET_OFFSET -> mmap.
//!   submit -> GEM_SUBMIT with one MSM_SUBMIT_CMD_BUF whose `iova` is the
//!   GPU VA of the command stream (no BO table needed in VM_BIND mode).
//!   wait -> WAIT_FENCE with an absolute CLOCK_MONOTONIC deadline.
//!
//! STATUS: code-only. No MSM DRM GPU is available on the current test
//! devices (the Pixel 7 Pro kernel has `CONFIG_DRM_MSM=n`; its renderD128
//! is the display KMS node), so every constant is XREF-tagged against the
//! fetched header until first hardware run.

use super::super::vendor::{Result, VendorError, page_align_up};
use std::os::unix::io::RawFd;

/// Linux _IOC encoding (asm-generic/ioctl.h; arm64 and x86_64 agree):
/// (dir << 30) | (size << 16) | (type << 8) | nr
const fn ioc(dir: u64, typ: u64, nr: u64, size: u64) -> u64 {
    (dir << 30) | (size << 16) | (typ << 8) | nr
}
const IOC_WRITE: u64 = 1;
const IOC_READ: u64 = 2;
const DRM_IOCTL_BASE: u64 = b'd' as u64;
const DRM_COMMAND_BASE: u64 = 0x40;

pub const DRM_IOCTL_VERSION: u64 = ioc(IOC_READ | IOC_WRITE, DRM_IOCTL_BASE, 0x00, 64);
pub const DRM_IOCTL_GEM_CLOSE: u64 = ioc(IOC_WRITE, DRM_IOCTL_BASE, 0x09, 8);
pub const DRM_IOCTL_MSM_GET_PARAM: u64 = ioc(
    IOC_READ | IOC_WRITE,
    DRM_IOCTL_BASE,
    DRM_COMMAND_BASE + 0x00,
    24,
);
pub const DRM_IOCTL_MSM_SET_PARAM: u64 =
    ioc(IOC_WRITE, DRM_IOCTL_BASE, DRM_COMMAND_BASE + 0x01, 24);
pub const DRM_IOCTL_MSM_GEM_NEW: u64 = ioc(
    IOC_READ | IOC_WRITE,
    DRM_IOCTL_BASE,
    DRM_COMMAND_BASE + 0x02,
    16,
);
pub const DRM_IOCTL_MSM_GEM_INFO: u64 = ioc(
    IOC_READ | IOC_WRITE,
    DRM_IOCTL_BASE,
    DRM_COMMAND_BASE + 0x03,
    24,
);
pub const DRM_IOCTL_MSM_GEM_SUBMIT: u64 = ioc(
    IOC_READ | IOC_WRITE,
    DRM_IOCTL_BASE,
    DRM_COMMAND_BASE + 0x06,
    72,
);
pub const DRM_IOCTL_MSM_WAIT_FENCE: u64 =
    ioc(IOC_WRITE, DRM_IOCTL_BASE, DRM_COMMAND_BASE + 0x07, 32);
pub const DRM_IOCTL_MSM_SUBMITQUEUE_NEW: u64 = ioc(
    IOC_READ | IOC_WRITE,
    DRM_IOCTL_BASE,
    DRM_COMMAND_BASE + 0x0a,
    12,
);
pub const DRM_IOCTL_MSM_SUBMITQUEUE_CLOSE: u64 =
    ioc(IOC_WRITE, DRM_IOCTL_BASE, DRM_COMMAND_BASE + 0x0b, 4);
pub const DRM_IOCTL_MSM_VM_BIND: u64 = ioc(
    IOC_READ | IOC_WRITE,
    DRM_IOCTL_BASE,
    DRM_COMMAND_BASE + 0x0d,
    88,
);

// MSM_PARAM_* (msm_drm.h).
pub const MSM_PARAM_GPU_ID: u32 = 0x01;
pub const MSM_PARAM_GMEM_SIZE: u32 = 0x02;
pub const MSM_PARAM_CHIP_ID: u32 = 0x03;
pub const MSM_PARAM_VA_START: u32 = 0x0e;
pub const MSM_PARAM_VA_SIZE: u32 = 0x0f;
pub const MSM_PARAM_EN_VM_BIND: u32 = 0x16;

// MSM_BO_* flags.
pub const MSM_BO_GPU_READONLY: u32 = 0x0000_0002;
pub const MSM_BO_NO_SHARE: u32 = 0x0000_0004;
pub const MSM_BO_WC: u32 = 0x0002_0000;

// GEM_INFO queries.
pub const MSM_INFO_GET_OFFSET: u32 = 0x00;
pub const MSM_INFO_GET_IOVA: u32 = 0x01;

// Submit flags / command types.
pub const MSM_PIPE_3D0: u32 = 0x10;
pub const MSM_SUBMIT_CMD_BUF: u32 = 0x0001;

// VM_BIND ops and flags.
pub const MSM_VM_BIND_OP_UNMAP: u32 = 0;
pub const MSM_VM_BIND_OP_MAP: u32 = 1;
pub const MSM_VM_BIND_FENCE_FD_OUT: u32 = 0x0000_0002;
pub const MSM_SUBMITQUEUE_VM_BIND: u32 = 0x0000_0002;

/// `struct drm_version` (64 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct DrmVersion {
    version_major: i32,
    version_minor: i32,
    version_patch: i32,
    name_len: u64,
    name: u64,
    date_len: u64,
    date: u64,
    desc_len: u64,
    desc: u64,
}

/// `struct drm_gem_close` (8 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct DrmGemClose {
    handle: u32,
    pad: u32,
}

/// `struct drm_msm_param` (24 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct DrmMsmParam {
    pipe: u32,
    param: u32,
    value: u64,
    len: u32,
    pad: u32,
}

/// `struct drm_msm_gem_new` (16 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct DrmMsmGemNew {
    size: u64,
    flags: u32,
    handle: u32,
}

/// `struct drm_msm_gem_info` (24 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct DrmMsmGemInfo {
    handle: u32,
    info: u32,
    value: u64,
    len: u32,
    pad: u32,
}

/// `struct drm_msm_gem_submit_cmd` (32 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct DrmMsmGemSubmitCmd {
    cmd_type: u32,
    submit_idx: u32,
    submit_offset: u32,
    size: u32,
    pad: u32,
    nr_relocs: u32,
    iova: u64,
}

/// `struct drm_msm_gem_submit` (72 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct DrmMsmGemSubmit {
    flags: u32,
    fence: u32,
    nr_bos: u32,
    nr_cmds: u32,
    bos: u64,
    cmds: u64,
    fence_fd: i32,
    queueid: u32,
    in_syncobjs: u64,
    out_syncobjs: u64,
    nr_in_syncobjs: u32,
    nr_out_syncobjs: u32,
    syncobj_stride: u32,
    pad: u32,
}

/// `struct drm_msm_timespec` (16 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct DrmMsmTimespec {
    tv_sec: i64,
    tv_nsec: i64,
}

/// `struct drm_msm_wait_fence` (32 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct DrmMsmWaitFence {
    fence: u32,
    flags: u32,
    timeout: DrmMsmTimespec,
    queueid: u32,
    pad: u32,
}

/// `struct drm_msm_submitqueue` (12 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct DrmMsmSubmitqueue {
    flags: u32,
    prio: u32,
    id: u32,
}

/// `struct drm_msm_vm_bind_op` (40 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct DrmMsmVmBindOp {
    op: u32,
    handle: u32,
    obj_offset: u64,
    iova: u64,
    range: u64,
    flags: u32,
    pad: u32,
}

/// `struct drm_msm_vm_bind` (48 B header + inline op = 88 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct DrmMsmVmBind {
    flags: u32,
    nr_ops: u32,
    fence_fd: i32,
    queue_id: u32,
    in_syncobjs: u64,
    out_syncobjs: u64,
    nr_in_syncobjs: u32,
    nr_out_syncobjs: u32,
    syncobj_stride: u32,
    op_stride: u32,
    op: DrmMsmVmBindOp,
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// An open MSM DRM render node with the VM_BIND queues created.
pub struct MsmDrm {
    pub fd: RawFd,
    pub driver: String,
    pub chip_id: u64,
    pub gpu_id: u64,
    va_start: u64,
    va_end: u64,
    next_va: u64,
    /// Normal submission queue id (GEM_SUBMIT queueid).
    pub ctx: u32,
    /// VM_BIND queue id (VM_BIND queue_id).
    pub bind_queue: u32,
}

impl MsmDrm {
    /// Open and initialize an MSM DRM render node.
    pub fn open(render_node: &str) -> Result<Self> {
        // SAFETY: plain libc open; the fd is owned by the returned struct.
        let fd = unsafe {
            libc::open(
                std::ffi::CString::new(render_node)
                    .map_err(|_| VendorError::InvalidArgument("render node path has NUL"))?
                    .as_ptr(),
                libc::O_RDWR | libc::O_CLOEXEC,
                0,
            )
        };
        if fd < 0 {
            return Err(VendorError::Io("MSM render node open", errno()));
        }
        let mut dev = Self {
            fd,
            driver: String::new(),
            chip_id: 0,
            gpu_id: 0,
            va_start: 0,
            va_end: 0,
            next_va: 0,
            ctx: 0,
            bind_queue: 0,
        };
        match dev.init() {
            Ok(()) => Ok(dev),
            Err(error) => {
                // SAFETY: fd was opened by this function and is not shared.
                unsafe { libc::close(fd) };
                Err(error)
            }
        }
    }

    fn init(&mut self) -> Result<()> {
        let mut name = [0u8; 64];
        let mut version = DrmVersion {
            name_len: name.len() as u64,
            name: name.as_mut_ptr() as u64,
            ..Default::default()
        };
        // SAFETY: ioctl with valid struct/name buffer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                DRM_IOCTL_VERSION as _,
                &mut version as *mut DrmVersion as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("DRM_IOCTL_VERSION", errno()));
        }
        let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        self.driver = String::from_utf8_lossy(&name[..end]).into_owned();
        if self.driver != "msm" {
            return Err(VendorError::Unsupported(
                "render node is not the msm DRM driver (freedreno/Turnip ABI)",
            ));
        }
        self.gpu_id = self.get_param(MSM_PARAM_GPU_ID)?;
        self.chip_id = self.get_param(MSM_PARAM_CHIP_ID)?;
        let va_start = self.get_param(MSM_PARAM_VA_START)?;
        let va_size = self.get_param(MSM_PARAM_VA_SIZE)?;
        if va_size == 0 {
            return Err(VendorError::Hardware("MSM_PARAM_VA_SIZE returned 0", 0));
        }
        self.va_start = page_align_up(va_start);
        self.va_end = va_start.saturating_add(va_size);
        self.next_va = self.va_start;

        // Enable VM_BIND before creating any queue or BO (uapi rule).
        self.set_param(MSM_PARAM_EN_VM_BIND, 1)?;
        self.ctx = self.submitqueue_new(0)?;
        self.bind_queue = self.submitqueue_new(MSM_SUBMITQUEUE_VM_BIND)?;
        Ok(())
    }

    /// DRM_IOCTL_MSM_GET_PARAM.
    pub fn get_param(&mut self, param: u32) -> Result<u64> {
        let mut args = DrmMsmParam {
            pipe: MSM_PIPE_3D0,
            param,
            ..Default::default()
        };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                DRM_IOCTL_MSM_GET_PARAM as _,
                &mut args as *mut DrmMsmParam as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("MSM_GET_PARAM", errno()));
        }
        Ok(args.value)
    }

    /// DRM_IOCTL_MSM_SET_PARAM.
    pub fn set_param(&mut self, param: u32, value: u64) -> Result<()> {
        let mut args = DrmMsmParam {
            pipe: MSM_PIPE_3D0,
            param,
            value,
            ..Default::default()
        };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                DRM_IOCTL_MSM_SET_PARAM as _,
                &mut args as *mut DrmMsmParam as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("MSM_SET_PARAM", errno()));
        }
        Ok(())
    }

    fn submitqueue_new(&mut self, flags: u32) -> Result<u32> {
        let mut args = DrmMsmSubmitqueue {
            flags,
            prio: 0,
            id: 0,
        };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                DRM_IOCTL_MSM_SUBMITQUEUE_NEW as _,
                &mut args as *mut DrmMsmSubmitqueue as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("MSM_SUBMITQUEUE_NEW", errno()));
        }
        Ok(args.id)
    }

    fn submitqueue_close(&mut self, id: u32) -> Result<()> {
        let mut id = id;
        // SAFETY: ioctl with valid u32 pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                DRM_IOCTL_MSM_SUBMITQUEUE_CLOSE as _,
                &mut id as *mut u32 as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("MSM_SUBMITQUEUE_CLOSE", errno()));
        }
        Ok(())
    }

    fn gem_new(&mut self, size: u64, flags: u32) -> Result<u32> {
        let mut args = DrmMsmGemNew {
            size,
            flags,
            handle: 0,
        };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                DRM_IOCTL_MSM_GEM_NEW as _,
                &mut args as *mut DrmMsmGemNew as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("MSM_GEM_NEW", errno()));
        }
        Ok(args.handle)
    }

    fn gem_close(&mut self, handle: u32) -> Result<()> {
        let args = DrmGemClose { handle, pad: 0 };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                DRM_IOCTL_GEM_CLOSE as _,
                &args as *const DrmGemClose as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("GEM_CLOSE", errno()));
        }
        Ok(())
    }

    fn gem_info(&mut self, handle: u32, info: u32) -> Result<u64> {
        let mut args = DrmMsmGemInfo {
            handle,
            info,
            ..Default::default()
        };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                DRM_IOCTL_MSM_GEM_INFO as _,
                &mut args as *mut DrmMsmGemInfo as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("MSM_GEM_INFO", errno()));
        }
        Ok(args.value)
    }

    fn alloc_iova(&mut self, size: u64) -> Result<u64> {
        let aligned = page_align_up(size.max(1));
        let end = self
            .next_va
            .checked_add(aligned)
            .ok_or(VendorError::Internal("MSM IOVA space overflow"))?;
        if end > self.va_end {
            return Err(VendorError::Unsupported("MSM GPU IOVA space exhausted"));
        }
        let iova = self.next_va;
        self.next_va = end;
        Ok(iova)
    }

    fn wait_fd(fd: RawFd, timeout_ms: i32) -> Result<()> {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll on a valid fd we own; one pollfd entry.
        let rc = unsafe { libc::poll(&mut pfd as *mut libc::pollfd, 1, timeout_ms) };
        if rc < 0 {
            return Err(VendorError::Hardware("poll(fence_fd)", errno()));
        }
        if rc == 0 {
            return Err(VendorError::Timeout);
        }
        if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
            && pfd.revents & libc::POLLIN == 0
        {
            return Err(VendorError::Hardware("fence fd error", pfd.revents.into()));
        }
        Ok(())
    }

    fn vm_bind(&mut self, op: DrmMsmVmBindOp, want_fence: bool) -> Result<i32> {
        let mut args = DrmMsmVmBind {
            flags: if want_fence {
                MSM_VM_BIND_FENCE_FD_OUT
            } else {
                0
            },
            nr_ops: 1,
            fence_fd: -1,
            queue_id: self.bind_queue,
            nr_in_syncobjs: 0,
            nr_out_syncobjs: 0,
            syncobj_stride: 0,
            op_stride: std::mem::size_of::<DrmMsmVmBindOp>() as u32,
            op,
            ..Default::default()
        };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                DRM_IOCTL_MSM_VM_BIND as _,
                &mut args as *mut DrmMsmVmBind as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("MSM_VM_BIND", errno()));
        }
        Ok(args.fence_fd)
    }

    /// Allocate a write-combined GEM object, bind it at a fresh IOVA and
    /// map it for CPU access. Returns (gem handle, iova, size, cpu_ptr).
    pub fn alloc_bo(&mut self, size: u64) -> Result<(u32, u64, u64, *mut u8)> {
        let size = page_align_up(size.max(1));
        let handle = self.gem_new(size, MSM_BO_WC | MSM_BO_NO_SHARE)?;
        let iova = match self.alloc_iova(size) {
            Ok(iova) => iova,
            Err(error) => {
                let _ = self.gem_close(handle);
                return Err(error);
            }
        };
        let op = DrmMsmVmBindOp {
            op: MSM_VM_BIND_OP_MAP,
            handle,
            obj_offset: 0,
            iova,
            range: size,
            flags: 0,
            pad: 0,
        };
        let fence_fd = match self.vm_bind(op, true) {
            Ok(fd) => fd,
            Err(error) => {
                let _ = self.gem_close(handle);
                return Err(error);
            }
        };
        let wait = if fence_fd >= 0 {
            let result = Self::wait_fd(fence_fd, 5000);
            // SAFETY: fence_fd is a fresh fd returned by the kernel.
            unsafe { libc::close(fence_fd) };
            result
        } else {
            Ok(())
        };
        if let Err(error) = wait {
            let _ = self.gem_close(handle);
            return Err(error);
        }
        let offset = self.gem_info(handle, MSM_INFO_GET_OFFSET)?;
        // SAFETY: mmap of the DRM fd at the object's fake offset.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                self.fd,
                offset as libc::off_t,
            )
        };
        if ptr == libc::MAP_FAILED {
            let _ = self.vm_bind(
                DrmMsmVmBindOp {
                    op: MSM_VM_BIND_OP_UNMAP,
                    handle: 0,
                    obj_offset: 0,
                    iova,
                    range: size,
                    flags: 0,
                    pad: 0,
                },
                false,
            );
            let _ = self.gem_close(handle);
            return Err(VendorError::Hardware("MSM GEM mmap", errno()));
        }
        Ok((handle, iova, size, ptr as *mut u8))
    }

    /// Map an existing GEM handle for CPU access (used if a GpuMem lost
    /// its mapping).
    pub fn map_bo(&mut self, handle: u32, size: u64) -> Result<*mut u8> {
        let size = page_align_up(size.max(1));
        let offset = self.gem_info(handle, MSM_INFO_GET_OFFSET)?;
        // SAFETY: mmap of the DRM fd at the object's fake offset.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                self.fd,
                offset as libc::off_t,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(VendorError::Hardware("MSM GEM mmap", errno()));
        }
        Ok(ptr as *mut u8)
    }

    /// Unmap and release a BO created by [`Self::alloc_bo`].
    pub fn free_bo(
        &mut self,
        handle: u32,
        iova: u64,
        size: u64,
        cpu_ptr: Option<*mut u8>,
    ) -> Result<()> {
        if let Some(ptr) = cpu_ptr {
            // SAFETY: unmapping a range this process mapped via mmap.
            if unsafe { libc::munmap(ptr as *mut libc::c_void, size as usize) } != 0 {
                return Err(VendorError::Hardware("MSM GEM munmap", errno()));
            }
        }
        let _ = self.vm_bind(
            DrmMsmVmBindOp {
                op: MSM_VM_BIND_OP_UNMAP,
                handle: 0,
                obj_offset: 0,
                iova,
                range: size,
                flags: 0,
                pad: 0,
            },
            false,
        );
        self.gem_close(handle)
    }

    /// Submit one already-built Adreno command stream (IB) at its GPU IOVA.
    /// Returns the DRM fence sequence number.
    pub fn submit_ib(&mut self, ib_gpu_va: u64, ib_len: usize) -> Result<u32> {
        let cmd = DrmMsmGemSubmitCmd {
            cmd_type: MSM_SUBMIT_CMD_BUF,
            submit_idx: 0,
            submit_offset: 0,
            size: ib_len as u32,
            pad: 0,
            nr_relocs: 0,
            iova: ib_gpu_va,
        };
        let mut args = DrmMsmGemSubmit {
            flags: MSM_PIPE_3D0,
            fence: 0,
            nr_bos: 0,
            nr_cmds: 1,
            bos: 0,
            cmds: &cmd as *const DrmMsmGemSubmitCmd as u64,
            fence_fd: -1,
            queueid: self.ctx,
            ..Default::default()
        };
        // SAFETY: ioctl with valid pointers; cmd lives through the call.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                DRM_IOCTL_MSM_GEM_SUBMIT as _,
                &mut args as *mut DrmMsmGemSubmit as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("MSM_GEM_SUBMIT", errno()));
        }
        Ok(args.fence)
    }

    /// Wait for a fence with a relative timeout. MSM takes an absolute
    /// CLOCK_MONOTONIC deadline, computed here.
    pub fn wait_fence(&mut self, fence: u32, timeout: std::time::Duration) -> Result<()> {
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: clock_gettime with a valid timespec pointer.
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) } != 0 {
            return Err(VendorError::Hardware("clock_gettime", errno()));
        }
        let secs = now.tv_sec as i64 + timeout.as_secs() as i64;
        let nsecs = now.tv_nsec as i64 + timeout.subsec_nanos() as i64;
        let (sec, nsec) = if nsecs >= 1_000_000_000 {
            (secs + 1, nsecs - 1_000_000_000)
        } else {
            (secs, nsecs)
        };
        let mut args = DrmMsmWaitFence {
            fence,
            flags: 0,
            timeout: DrmMsmTimespec {
                tv_sec: sec,
                tv_nsec: nsec,
            },
            queueid: self.ctx,
            pad: 0,
        };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                DRM_IOCTL_MSM_WAIT_FENCE as _,
                &mut args as *mut DrmMsmWaitFence as *mut libc::c_void,
            )
        };
        if rc != 0 {
            let e = errno();
            if e == libc::ETIMEDOUT {
                return Err(VendorError::Timeout);
            }
            return Err(VendorError::Hardware("MSM_WAIT_FENCE", e));
        }
        Ok(())
    }
}

impl Drop for MsmDrm {
    fn drop(&mut self) {
        if self.ctx != 0 {
            let _ = self.submitqueue_close(self.ctx);
        }
        if self.bind_queue != 0 {
            let _ = self.submitqueue_close(self.bind_queue);
        }
        // SAFETY: close our own fd once.
        unsafe { libc::close(self.fd) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_uapi_encoding() {
        // IOWR('d', 0x40, 24) = 0xC0 | size 0x18 | 'd' | 0x40.
        assert_eq!(DRM_IOCTL_MSM_GET_PARAM, 0xC0186440);
        assert_eq!(DRM_IOCTL_MSM_SET_PARAM, 0x40186441);
        assert_eq!(DRM_IOCTL_MSM_GEM_NEW, 0xC0106442);
        assert_eq!(DRM_IOCTL_MSM_GEM_INFO, 0xC0186443);
        assert_eq!(DRM_IOCTL_MSM_GEM_SUBMIT, 0xC0486446);
        assert_eq!(DRM_IOCTL_MSM_WAIT_FENCE, 0x40206447);
        assert_eq!(DRM_IOCTL_MSM_SUBMITQUEUE_NEW, 0xC00C644A);
        assert_eq!(DRM_IOCTL_MSM_SUBMITQUEUE_CLOSE, 0x4004644B);
        assert_eq!(DRM_IOCTL_MSM_VM_BIND, 0xC058644D);
        assert_eq!(DRM_IOCTL_VERSION, 0xC0406400);
    }

    #[test]
    fn struct_sizes_match_uapi() {
        assert_eq!(std::mem::size_of::<DrmVersion>(), 64);
        assert_eq!(std::mem::size_of::<DrmGemClose>(), 8);
        assert_eq!(std::mem::size_of::<DrmMsmParam>(), 24);
        assert_eq!(std::mem::size_of::<DrmMsmGemNew>(), 16);
        assert_eq!(std::mem::size_of::<DrmMsmGemInfo>(), 24);
        assert_eq!(std::mem::size_of::<DrmMsmGemSubmitCmd>(), 32);
        assert_eq!(std::mem::size_of::<DrmMsmGemSubmit>(), 72);
        assert_eq!(std::mem::size_of::<DrmMsmWaitFence>(), 32);
        assert_eq!(std::mem::size_of::<DrmMsmSubmitqueue>(), 12);
        assert_eq!(std::mem::size_of::<DrmMsmVmBindOp>(), 40);
        assert_eq!(std::mem::size_of::<DrmMsmVmBind>(), 88);
    }

    #[test]
    fn open_missing_node_reports_io_error() {
        match MsmDrm::open("/dev/does-not-exist-msm-drm") {
            Err(VendorError::Io(_, _)) => {}
            Err(other) => panic!("unexpected error: {other}"),
            Ok(_) => panic!("opened a node that does not exist"),
        }
    }
}
