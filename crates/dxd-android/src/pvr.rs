//! PowerVR kernel interface, modern generation (`drm/imagination`).
//!
//! Target: Imagination PowerVR Rogue / D-Series GPUs exposed through the
//! mainline `drm/imagination` driver (DRM driver name `powervr`) — the
//! modern VM/HWRT/free-list architecture, NOT legacy SGX/Midgard or the older
//! out-of-tree `pvrsrvkm` ioctl family.
//!
//! Android note: some shipping PowerVR Android kernels (including the stock
//! Pixel kernel) still ship the proprietary `pvrsrvkm` driver instead of
//! mainline `drm/imagination`. Those devices do not expose this UAPI; the
//! vendor shim for `pvrsrvkm` is a separate, later seam.
//!
//! Encoded from `include/uapi/drm/pvr_drm.h` (torvalds/linux master,
//! `(GPL-2.0-only WITH Linux-syscall-note) OR MIT`; Copyright (c) 2023
//! Imagination Technologies Ltd.) and `include/uapi/drm/drm.h` (MIT).
//! Structs and ioctl numbers are re-implemented here; no header text is
//! vendored. `PVR_IOCTL(nr, mode, data)` = `DRM_IOCTL(nr, mode, args)`
//! with `nr = DRM_COMMAND_BASE (0x40) + id`, type `'d'` (0x64), sizes
//! checked against a C translation unit including the fetched headers.
//!
//! Hardware status: no PowerVR device on hand. The open path performs the
//! DRM version check (driver name must be `powervr`) and a
//! `DRM_PVR_DEV_QUERY_GPU_INFO_GET` query; the remaining VM/context/BO/job
//! ioctls are fully encoded and unit-tested. Command-stream submission is
//! `Unsupported` until the D-Series compiler/stream path lands (XREF-PVR).

use dxd_linux::vendor::{
    CompiledProgram, DispatchArgs, GpuMem, Result, Submission, VendorDevice, VendorError,
    VendorKind,
};
use std::collections::HashMap;
use std::os::unix::io::RawFd;
use std::time::Duration;

const DRM_IOCTL_BASE: u64 = b'd' as u64;
const DRM_COMMAND_BASE: u64 = 0x40;
const IOC_WRITE: u64 = 1;
const IOC_READ: u64 = 2;

const fn drm_ioc(dir: u64, nr: u64, size: u64) -> u64 {
    (dir << 30) | (size << 16) | (DRM_IOCTL_BASE << 8) | nr
}

const fn pvr_ioc(dir: u64, id: u64, size: u64) -> u64 {
    drm_ioc(dir, DRM_COMMAND_BASE + id, size)
}

// --- ioctl numbers (C-checked) ---------------------------------------------

pub const DRM_IOCTL_VERSION: u64 = drm_ioc(IOC_READ | IOC_WRITE, 0x00, 64);
pub const DRM_IOCTL_GEM_CLOSE: u64 = drm_ioc(IOC_WRITE, 0x09, 8);
pub const DRM_IOCTL_PVR_DEV_QUERY: u64 = pvr_ioc(IOC_READ | IOC_WRITE, 0x00, 16);
pub const DRM_IOCTL_PVR_CREATE_BO: u64 = pvr_ioc(IOC_READ | IOC_WRITE, 0x01, 24);
pub const DRM_IOCTL_PVR_GET_BO_MMAP_OFFSET: u64 = pvr_ioc(IOC_READ | IOC_WRITE, 0x02, 16);
pub const DRM_IOCTL_PVR_CREATE_VM_CONTEXT: u64 = pvr_ioc(IOC_READ | IOC_WRITE, 0x03, 8);
pub const DRM_IOCTL_PVR_DESTROY_VM_CONTEXT: u64 = pvr_ioc(IOC_WRITE, 0x04, 8);
pub const DRM_IOCTL_PVR_VM_MAP: u64 = pvr_ioc(IOC_WRITE, 0x05, 40);
pub const DRM_IOCTL_PVR_VM_UNMAP: u64 = pvr_ioc(IOC_WRITE, 0x06, 24);
pub const DRM_IOCTL_PVR_CREATE_CONTEXT: u64 = pvr_ioc(IOC_READ | IOC_WRITE, 0x07, 40);
pub const DRM_IOCTL_PVR_DESTROY_CONTEXT: u64 = pvr_ioc(IOC_WRITE, 0x08, 8);
pub const DRM_IOCTL_PVR_CREATE_FREE_LIST: u64 = pvr_ioc(IOC_READ | IOC_WRITE, 0x09, 32);
pub const DRM_IOCTL_PVR_DESTROY_FREE_LIST: u64 = pvr_ioc(IOC_WRITE, 0x0A, 8);
pub const DRM_IOCTL_PVR_SUBMIT_JOBS: u64 = pvr_ioc(IOC_WRITE, 0x0D, 16);

// --- constants --------------------------------------------------------------

pub const DRM_PVR_DEV_QUERY_GPU_INFO_GET: u32 = 0;
pub const DRM_PVR_DEV_QUERY_RUNTIME_INFO_GET: u32 = 1;
pub const DRM_PVR_DEV_QUERY_QUIRKS_GET: u32 = 2;
pub const DRM_PVR_DEV_QUERY_ENHANCEMENTS_GET: u32 = 3;
pub const DRM_PVR_DEV_QUERY_HEAP_INFO_GET: u32 = 4;
pub const DRM_PVR_DEV_QUERY_STATIC_DATA_AREAS_GET: u32 = 5;
pub const DRM_PVR_DEV_QUERY_FW_INFO_GET: u32 = 6;

pub const DRM_PVR_BO_BYPASS_DEVICE_CACHE: u64 = 1 << 0;
pub const DRM_PVR_BO_PM_FW_PROTECT: u64 = 1 << 1;
pub const DRM_PVR_BO_ALLOW_CPU_USERSPACE_ACCESS: u64 = 1 << 2;
pub const DRM_PVR_BO_FLAGS_MASK: u64 = DRM_PVR_BO_BYPASS_DEVICE_CACHE
    | DRM_PVR_BO_PM_FW_PROTECT
    | DRM_PVR_BO_ALLOW_CPU_USERSPACE_ACCESS;

pub const DRM_PVR_CTX_TYPE_RENDER: u32 = 0;
pub const DRM_PVR_CTX_TYPE_COMPUTE: u32 = 1;
pub const DRM_PVR_CTX_TYPE_TRANSFER_FRAG: u32 = 2;

pub const DRM_PVR_CTX_PRIORITY_LOW: i32 = -512;
pub const DRM_PVR_CTX_PRIORITY_NORMAL: i32 = 0;
pub const DRM_PVR_CTX_PRIORITY_HIGH: i32 = 512;

pub const DRM_PVR_JOB_TYPE_GEOMETRY: u32 = 0;
pub const DRM_PVR_JOB_TYPE_FRAGMENT: u32 = 1;
pub const DRM_PVR_JOB_TYPE_COMPUTE: u32 = 2;
pub const DRM_PVR_JOB_TYPE_TRANSFER_FRAG: u32 = 3;

pub const DRM_PVR_SYNC_OP_FLAG_HANDLE_TYPE_MASK: u32 = 0xF;
pub const DRM_PVR_SYNC_OP_FLAG_HANDLE_TYPE_SYNCOBJ: u32 = 0;
pub const DRM_PVR_SYNC_OP_FLAG_HANDLE_TYPE_TIMELINE_SYNCOBJ: u32 = 1;
pub const DRM_PVR_SYNC_OP_FLAG_SIGNAL: u32 = 1 << 31;
pub const DRM_PVR_SYNC_OP_FLAG_WAIT: u32 = 0;
pub const DRM_PVR_SYNC_OP_FLAGS_MASK: u32 =
    DRM_PVR_SYNC_OP_FLAG_HANDLE_TYPE_MASK | DRM_PVR_SYNC_OP_FLAG_SIGNAL;

pub const DRM_PVR_HEAP_GENERAL: u32 = 0;
pub const DRM_PVR_HEAP_PDS_CODE: u32 = 1;
pub const DRM_PVR_HEAP_PDS_DATA: u32 = 2;
pub const DRM_PVR_HEAP_TRANSFER_FRAGMENT: u32 = 3;
pub const DRM_PVR_HEAP_RGNHDR: u32 = 4;
pub const DRM_PVR_HEAP_COUNT: u32 = 5;

// --- structs ----------------------------------------------------------------

/// `struct drm_version` (64 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmVersion {
    pub version_major: i32,
    pub version_minor: i32,
    pub version_patchlevel: i32,
    pub pad: i32,
    pub name_len: u64,
    pub name: u64,
    pub date_len: u64,
    pub date: u64,
    pub desc_len: u64,
    pub desc: u64,
}

/// `struct drm_gem_close` (8 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmGemClose {
    pub handle: u32,
    pub pad: u32,
}

/// `struct drm_pvr_obj_array` (16 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmPvrObjArray {
    pub stride: u32,
    pub count: u32,
    pub array: u64,
}

/// `struct drm_pvr_ioctl_dev_query_args` (16 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmPvrDevQueryArgs {
    pub typ: u32,
    pub size: u32,
    pub pointer: u64,
}

/// `struct drm_pvr_dev_query_gpu_info` (16 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmPvrDevQueryGpuInfo {
    pub gpu_id: u64,
    pub num_phantoms: u32,
    pub pad: u32,
}

/// `struct drm_pvr_ioctl_create_bo_args` (24 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmPvrCreateBoArgs {
    pub size: u64,
    pub handle: u32,
    pub pad: u32,
    pub flags: u64,
}

/// `struct drm_pvr_ioctl_get_bo_mmap_offset_args` (16 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmPvrGetBoMmapOffsetArgs {
    pub handle: u32,
    pub pad: u32,
    pub offset: u64,
}

/// `struct drm_pvr_ioctl_create_vm_context_args` / destroy (8 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmPvrContextHandleArgs {
    pub handle: u32,
    pub pad: u32,
}

/// `struct drm_pvr_ioctl_vm_map_args` (40 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmPvrVmMapArgs {
    pub vm_context_handle: u32,
    pub flags: u32,
    pub device_addr: u64,
    pub handle: u32,
    pub pad: u32,
    pub offset: u64,
    pub size: u64,
}

/// `struct drm_pvr_ioctl_vm_unmap_args` (24 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmPvrVmUnmapArgs {
    pub vm_context_handle: u32,
    pub pad: u32,
    pub device_addr: u64,
    pub size: u64,
}

/// `struct drm_pvr_ioctl_create_context_args` (40 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmPvrCreateContextArgs {
    pub typ: u32,
    pub flags: u32,
    pub priority: i32,
    pub handle: u32,
    pub static_context_state: u64,
    pub static_context_state_len: u32,
    pub vm_context_handle: u32,
    pub callstack_addr: u64,
}

/// `struct drm_pvr_ioctl_create_free_list_args` (32 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmPvrCreateFreeListArgs {
    pub free_list_gpu_addr: u64,
    pub initial_num_pages: u32,
    pub max_num_pages: u32,
    pub grow_num_pages: u32,
    pub grow_threshold: u32,
    pub vm_context_handle: u32,
    pub handle: u32,
}

/// `struct drm_pvr_sync_op` (16 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmPvrSyncOp {
    pub handle: u32,
    pub flags: u32,
    pub value: u64,
}

/// `struct drm_pvr_hwrt_data_ref` (8 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmPvrHwrtDataRef {
    pub set_handle: u32,
    pub data_index: u32,
}

/// `struct drm_pvr_job` (48 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmPvrJob {
    pub typ: u32,
    pub context_handle: u32,
    pub flags: u32,
    pub cmd_stream_len: u32,
    pub cmd_stream: u64,
    pub sync_ops: DrmPvrObjArray,
    pub hwrt: DrmPvrHwrtDataRef,
}

/// `struct drm_pvr_ioctl_submit_jobs_args` (16 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DrmPvrSubmitJobsArgs {
    pub jobs: DrmPvrObjArray,
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Open DRM node for the mainline PowerVR driver (`drm/imagination`).
pub struct PvrDevice {
    fd: RawFd,
    pub gpu_id: u64,
    pub num_phantoms: u32,
}

impl PvrDevice {
    /// Open `/dev/dri/renderD128` (or `path`) and verify the DRM driver is
    /// `powervr`, then query GPU info (BVNC encoded gpu_id).
    pub fn open(path: &str) -> Result<Self> {
        // SAFETY: plain libc open; fd owned by the returned struct.
        let fd = unsafe {
            libc::open(
                std::ffi::CString::new(path)
                    .map_err(|_| VendorError::InvalidArgument("PowerVR render node path has NUL"))?
                    .as_ptr(),
                libc::O_RDWR | libc::O_CLOEXEC,
                0,
            )
        };
        if fd < 0 {
            return Err(VendorError::Io("PowerVR render node open", errno()));
        }
        let mut dev = Self {
            fd,
            gpu_id: 0,
            num_phantoms: 0,
        };
        if let Err(error) = dev.init() {
            // SAFETY: fd is ours and not exposed on this error path.
            unsafe { libc::close(fd) };
            return Err(error);
        }
        Ok(dev)
    }

    fn init(&mut self) -> Result<()> {
        let mut name = [0u8; 32];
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
        let driver = String::from_utf8_lossy(&name[..end]);
        if driver != "powervr" {
            return Err(VendorError::Unsupported(
                "render node is not the mainline PowerVR drm/imagination driver",
            ));
        }
        let mut info = DrmPvrDevQueryGpuInfo::default();
        let mut args = DrmPvrDevQueryArgs {
            typ: DRM_PVR_DEV_QUERY_GPU_INFO_GET,
            size: std::mem::size_of::<DrmPvrDevQueryGpuInfo>() as u32,
            pointer: &mut info as *mut DrmPvrDevQueryGpuInfo as u64,
        };
        // SAFETY: ioctl with valid struct pointer; `info` lives through the call.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                DRM_IOCTL_PVR_DEV_QUERY as _,
                &mut args as *mut DrmPvrDevQueryArgs as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("DRM_IOCTL_PVR_DEV_QUERY", errno()));
        }
        self.gpu_id = info.gpu_id;
        self.num_phantoms = info.num_phantoms;
        Ok(())
    }
}

impl Drop for PvrDevice {
    fn drop(&mut self) {
        // SAFETY: close our own fd once.
        unsafe { libc::close(self.fd) };
    }
}

/// dxd-core-facing vendor device over mainline PowerVR.
pub struct PvrDev {
    dev: PvrDevice,
    programs: HashMap<u64, CompiledProgram>,
    next_program: u64,
}

impl PvrDev {
    /// Open the mainline PowerVR render node.
    pub fn open(path: &str) -> Result<Self> {
        Ok(Self {
            dev: PvrDevice::open(path)?,
            programs: HashMap::new(),
            next_program: 1,
        })
    }

    /// Access the underlying PowerVR device handle.
    pub fn raw(&self) -> &PvrDevice {
        &self.dev
    }
}

impl VendorDevice for PvrDev {
    fn vendor(&self) -> VendorKind {
        VendorKind::PowerVr
    }

    fn device_name(&self) -> String {
        // BVNC packing: B[63..48] V[47..32] N[31..16] C[15..0].
        let gpu_id = self.dev.gpu_id;
        format!(
            "powervr B{}.V{}.N{}.C{} ({} phantoms)",
            (gpu_id >> 48) & 0xFFFF,
            (gpu_id >> 32) & 0xFFFF,
            (gpu_id >> 16) & 0xFFFF,
            gpu_id & 0xFFFF,
            self.dev.num_phantoms
        )
    }

    fn alloc_gpu(&mut self, _size: u64) -> Result<GpuMem> {
        // Next steps (all encoded above): HEAP_INFO query -> pick a heap ->
        // CREATE_VM_CONTEXT -> CREATE_BO(ALLOW_CPU_USERSPACE_ACCESS) ->
        // GET_BO_MMAP_OFFSET + mmap -> VM_MAP into the heap range.
        Err(VendorError::Unsupported(
            "PowerVR heap discovery + VM map — drm/imagination ioctls encoded; bring-up pending first-run (XREF-PVR)",
        ))
    }

    fn free_gpu(&mut self, _mem: &GpuMem) -> Result<()> {
        Err(VendorError::Unsupported(
            "PowerVR BO free pending first-run",
        ))
    }

    fn map_cpu(&mut self, _mem: &mut GpuMem) -> Result<()> {
        Err(VendorError::Unsupported(
            "PowerVR CPU map pending first-run",
        ))
    }

    fn unmap_cpu(&mut self, _mem: &mut GpuMem) -> Result<()> {
        Err(VendorError::Unsupported(
            "PowerVR CPU unmap pending first-run",
        ))
    }

    fn upload(&mut self, _mem: &mut GpuMem, _data: &[u8]) -> Result<()> {
        Err(VendorError::Unsupported("PowerVR upload pending first-run"))
    }

    fn download(&mut self, _mem: &GpuMem, _dst: &mut [u8]) -> Result<()> {
        Err(VendorError::Unsupported(
            "PowerVR download pending first-run",
        ))
    }

    fn load_program(&mut self, prog: &CompiledProgram) -> Result<u64> {
        let id = self.next_program;
        self.next_program += 1;
        self.programs.insert(id, prog.clone());
        Ok(id)
    }

    fn submit_compute(&mut self, _program: u64, _args: &DispatchArgs) -> Result<Submission> {
        // Full path: D-Series compute context + free list + command stream
        // -> DRM_IOCTL_PVR_SUBMIT_JOBS (job type COMPUTE).
        Err(VendorError::Unsupported(
            "PowerVR D-Series compute stream — drm/imagination ioctls encoded; compiler/stream pending first-run (XREF-PVR)",
        ))
    }

    fn wait(&mut self, _sub: &Submission, _timeout: Duration) -> Result<()> {
        Err(VendorError::Unsupported(
            "PowerVR fence wait pending first-run",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_c_checked_headers() {
        assert_eq!(DRM_IOCTL_VERSION, 0xC040_6400);
        assert_eq!(DRM_IOCTL_GEM_CLOSE, 0x4008_6409);
        assert_eq!(DRM_IOCTL_PVR_DEV_QUERY, 0xC010_6440);
        assert_eq!(DRM_IOCTL_PVR_CREATE_BO, 0xC018_6441);
        assert_eq!(DRM_IOCTL_PVR_GET_BO_MMAP_OFFSET, 0xC010_6442);
        assert_eq!(DRM_IOCTL_PVR_CREATE_VM_CONTEXT, 0xC008_6443);
        assert_eq!(DRM_IOCTL_PVR_DESTROY_VM_CONTEXT, 0x4008_6444);
        assert_eq!(DRM_IOCTL_PVR_VM_MAP, 0x4028_6445);
        assert_eq!(DRM_IOCTL_PVR_VM_UNMAP, 0x4018_6446);
        assert_eq!(DRM_IOCTL_PVR_CREATE_CONTEXT, 0xC028_6447);
        assert_eq!(DRM_IOCTL_PVR_DESTROY_CONTEXT, 0x4008_6448);
        assert_eq!(DRM_IOCTL_PVR_CREATE_FREE_LIST, 0xC020_6449);
        assert_eq!(DRM_IOCTL_PVR_DESTROY_FREE_LIST, 0x4008_644A);
        assert_eq!(DRM_IOCTL_PVR_SUBMIT_JOBS, 0x4010_644D);
    }

    #[test]
    fn struct_sizes_match_c_checked_headers() {
        assert_eq!(std::mem::size_of::<DrmVersion>(), 64);
        assert_eq!(std::mem::size_of::<DrmGemClose>(), 8);
        assert_eq!(std::mem::size_of::<DrmPvrObjArray>(), 16);
        assert_eq!(std::mem::size_of::<DrmPvrDevQueryArgs>(), 16);
        assert_eq!(std::mem::size_of::<DrmPvrDevQueryGpuInfo>(), 16);
        assert_eq!(std::mem::size_of::<DrmPvrCreateBoArgs>(), 24);
        assert_eq!(std::mem::size_of::<DrmPvrGetBoMmapOffsetArgs>(), 16);
        assert_eq!(std::mem::size_of::<DrmPvrContextHandleArgs>(), 8);
        assert_eq!(std::mem::size_of::<DrmPvrVmMapArgs>(), 40);
        assert_eq!(std::mem::size_of::<DrmPvrVmUnmapArgs>(), 24);
        assert_eq!(std::mem::size_of::<DrmPvrCreateContextArgs>(), 40);
        assert_eq!(std::mem::size_of::<DrmPvrCreateFreeListArgs>(), 32);
        assert_eq!(std::mem::size_of::<DrmPvrSyncOp>(), 16);
        assert_eq!(std::mem::size_of::<DrmPvrHwrtDataRef>(), 8);
        assert_eq!(std::mem::size_of::<DrmPvrJob>(), 48);
        assert_eq!(std::mem::size_of::<DrmPvrSubmitJobsArgs>(), 16);
    }

    #[test]
    fn open_missing_node_reports_io_error() {
        match PvrDevice::open("/dev/does-not-exist-pvr") {
            Err(VendorError::Io(_, _)) => {}
            Err(other) => panic!("unexpected error: {other}"),
            Ok(_) => panic!("opened a node that does not exist"),
        }
    }
}
