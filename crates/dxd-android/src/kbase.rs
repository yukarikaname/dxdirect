//! ARM Mali kbase kernel interface (`/dev/mali0`).
//!
//! Two uAPI flavours share one device node and one ioctl family:
//!   * CSF (Command Stream Frontend): Valhall arch >= 10 (Mali-G610/G710/G720,
//!     Immortalis-G715/G925); version handshake is ioctl nr 52.
//!   * JM (Job Manager): Midgard/Bifrost/Valhall <= G78; handshake is nr 0.
//!
//! Encoded from the ARM kbase uapi headers (`mali_kbase_ioctl.h` +
//! `mali_kbase_csf_ioctl.h`, GPL-2.0 WITH Linux-syscall-note, reference
//! copies from SecurityLab CVE-2025-0072) plus `mali_base_common_kernel.h`
//! for the `BASE_MEM_*` flag values. Structs and ioctl numbers are
//! re-implemented here; no header text is vendored. License note: the
//! values are ABI facts (not copyrightable expression); this crate is MIT.
//!
//! IOCTL numbers and struct sizes were checked against a C translation unit
//! including the fetched headers (host clang, 64-bit layout) before being
//! encoded below.
//!
//! Hardware status: no Mali device on hand (the Pixel 7 Pro has only KGSL;
//! no `/dev/mali0`). The open sequence mirrors Mesa `kbase_kmod.c` (CSF/JM
//! handshake, SET_FLAGS, tracking-page mmap, GPU props, JIT init) and
//! MEM_ALLOC/MEM_FREE/MEM_SYNC are wired through to [`VendorDevice`];
//! submit_compute is `Unsupported` until the Panfrost/PanVK NIR->CSF
//! stream path lands. Every call is XREF-first-run.

use dxd_linux::vendor::{
    CompiledProgram, DispatchArgs, GpuMem, Result, Submission, VendorDevice, VendorError,
    VendorKind, page_align_up,
};
use std::collections::HashMap;
use std::os::unix::io::RawFd;
use std::time::Duration;

pub const KBASE_IOCTL_TYPE: u64 = 0x80;
const IOC_WRITE: u64 = 1;
const IOC_READ: u64 = 2;

const fn kbase_ioc(dir: u64, nr: u64, size: u64) -> u64 {
    (dir << 30) | (size << 16) | (KBASE_IOCTL_TYPE << 8) | nr
}

// --- ioctl numbers (C-checked) ---------------------------------------------

pub const KBASE_IOCTL_VERSION_CHECK_CSF: u64 = kbase_ioc(IOC_READ | IOC_WRITE, 52, 4);
pub const KBASE_IOCTL_VERSION_CHECK_JM: u64 = kbase_ioc(IOC_READ | IOC_WRITE, 0, 4);
pub const KBASE_IOCTL_SET_FLAGS: u64 = kbase_ioc(IOC_WRITE, 1, 4);
pub const KBASE_IOCTL_GET_GPUPROPS: u64 = kbase_ioc(IOC_WRITE, 3, 16);
pub const KBASE_IOCTL_MEM_ALLOC: u64 = kbase_ioc(IOC_READ | IOC_WRITE, 5, 32);
pub const KBASE_IOCTL_MEM_ALLOC_EX: u64 = kbase_ioc(IOC_READ | IOC_WRITE, 59, 64);
pub const KBASE_IOCTL_MEM_FREE: u64 = kbase_ioc(IOC_WRITE, 7, 8);
pub const KBASE_IOCTL_MEM_JIT_INIT: u64 = kbase_ioc(IOC_WRITE, 14, 24);
pub const KBASE_IOCTL_MEM_SYNC: u64 = kbase_ioc(IOC_WRITE, 15, 32);
pub const KBASE_IOCTL_MEM_FIND_CPU_OFFSET: u64 = kbase_ioc(IOC_READ | IOC_WRITE, 16, 24);
pub const KBASE_IOCTL_MEM_ALIAS: u64 = kbase_ioc(IOC_READ | IOC_WRITE, 21, 32);
pub const KBASE_IOCTL_MEM_IMPORT: u64 = kbase_ioc(IOC_READ | IOC_WRITE, 22, 24);
pub const KBASE_IOCTL_MEM_FLAGS_CHANGE: u64 = kbase_ioc(IOC_WRITE, 23, 24);
pub const KBASE_IOCTL_MEM_EXEC_INIT: u64 = kbase_ioc(IOC_WRITE, 38, 8);
pub const KBASE_IOCTL_CS_QUEUE_REGISTER: u64 = kbase_ioc(IOC_WRITE, 36, 16);
pub const KBASE_IOCTL_CS_QUEUE_KICK: u64 = kbase_ioc(IOC_WRITE, 37, 8);
pub const KBASE_IOCTL_CS_QUEUE_BIND: u64 = kbase_ioc(IOC_READ | IOC_WRITE, 39, 16);
pub const KBASE_IOCTL_CS_QUEUE_TERMINATE: u64 = kbase_ioc(IOC_WRITE, 41, 8);
pub const KBASE_IOCTL_CS_QUEUE_GROUP_CREATE_1_6: u64 = kbase_ioc(IOC_READ | IOC_WRITE, 42, 32);
pub const KBASE_IOCTL_CS_QUEUE_GROUP_TERMINATE: u64 = kbase_ioc(IOC_WRITE, 43, 8);
pub const KBASE_IOCTL_CS_EVENT_SIGNAL: u64 = kbase_ioc(0, 44, 0);
pub const KBASE_IOCTL_KCPU_QUEUE_CREATE: u64 = kbase_ioc(IOC_READ, 45, 8);
pub const KBASE_IOCTL_KCPU_QUEUE_DELETE: u64 = kbase_ioc(IOC_WRITE, 46, 8);
pub const KBASE_IOCTL_KCPU_QUEUE_ENQUEUE: u64 = kbase_ioc(IOC_WRITE, 47, 16);
pub const KBASE_IOCTL_CS_TILER_HEAP_INIT: u64 = kbase_ioc(IOC_READ | IOC_WRITE, 48, 24);
pub const KBASE_IOCTL_CS_TILER_HEAP_TERM: u64 = kbase_ioc(IOC_WRITE, 49, 8);
pub const KBASE_IOCTL_CS_GET_GLB_IFACE: u64 = kbase_ioc(IOC_READ | IOC_WRITE, 51, 24);
pub const KBASE_IOCTL_CS_QUEUE_GROUP_CREATE: u64 = kbase_ioc(IOC_READ | IOC_WRITE, 58, 40);

/// `BASE_MEM_MAP_TRACKING_HANDLE` (3 << PAGE_SHIFT; 0x3000).
pub const BASE_MEM_MAP_TRACKING_HANDLE: i64 = 0x3000;

// --- BASE_MEM_* flags (mali_base_common_kernel.h) --------------------------

pub const BASE_MEM_PROT_CPU_RD: u64 = 1 << 0;
pub const BASE_MEM_PROT_CPU_WR: u64 = 1 << 1;
pub const BASE_MEM_PROT_GPU_RD: u64 = 1 << 2;
pub const BASE_MEM_PROT_GPU_WR: u64 = 1 << 3;
pub const BASE_MEM_PROT_GPU_EX: u64 = 1 << 4;
pub const BASE_MEM_GROW_ON_GPF: u64 = 1 << 9;
pub const BASE_MEM_COHERENT_SYSTEM: u64 = 1 << 10;
pub const BASE_MEM_COHERENT_LOCAL: u64 = 1 << 11;
pub const BASE_MEM_CACHED_CPU: u64 = 1 << 12;
pub const BASE_MEM_SAME_VA: u64 = 1 << 13;
pub const BASE_MEM_NEED_MMAP: u64 = 1 << 14;
pub const BASE_MEM_DONT_NEED: u64 = 1 << 17;
pub const BASE_MEM_UNCACHED_GPU: u64 = 1 << 21;

/// `BASE_SYNCSET_OP_*` for MEM_SYNC.
pub const BASE_SYNCSET_OP_MSYNC: u8 = 0;
pub const BASE_SYNCSET_OP_CSYNC: u8 = 1;

// --- CSF snapshot / queue group constants -----------------------------------

pub const BASE_CSF_CSG_PRIORITY_REALTIME: u8 = 0;
pub const BASE_CSF_CSG_PRIORITY_HIGH: u8 = 1;
pub const BASE_CSF_CSG_PRIORITY_MEDIUM: u8 = 2;
pub const BASE_CSF_CSG_PRIORITY_LOW: u8 = 3;

// --- structs ----------------------------------------------------------------

/// `struct kbase_ioctl_version_check` (4 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KbaseVersionCheck {
    pub major: u16,
    pub minor: u16,
}

/// `struct kbase_ioctl_set_flags` (4 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseSetFlags {
    pub create_flags: u32,
}

/// `struct kbase_ioctl_get_gpuprops` (16 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseGetGpuprops {
    pub buffer: u64,
    pub size: u32,
    pub flags: u32,
}

/// `union kbase_ioctl_mem_alloc` (32 B): in {va_pages, commit_pages,
/// extension, flags} / out {flags, gpu_va}.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseMemAlloc {
    pub va_pages: u64,
    pub commit_pages: u64,
    pub extension: u64,
    pub flags: u64,
}

/// `union kbase_ioctl_mem_alloc_ex` (64 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseMemAllocEx {
    pub va_pages: u64,
    pub commit_pages: u64,
    pub extension: u64,
    pub flags: u64,
    pub fixed_address: u64,
    pub extra: [u64; 3],
}

/// `struct kbase_ioctl_mem_free` (8 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseMemFree {
    pub gpu_addr: u64,
}

/// `struct kbase_ioctl_mem_sync` (32 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseMemSync {
    pub handle: u64,
    pub user_addr: u64,
    pub size: u64,
    pub typ: u8,
    pub padding: [u8; 7],
}

/// `struct kbase_ioctl_mem_jit_init` (24 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseMemJitInit {
    pub va_pages: u64,
    pub max_allocations: u8,
    pub trim_level: u8,
    pub group_id: u8,
    pub padding: [u8; 5],
    pub phys_pages: u64,
}

/// `union kbase_ioctl_mem_find_cpu_offset` (24 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseMemFindCpuOffset {
    pub gpu_addr: u64,
    pub cpu_addr: u64,
    pub size_or_offset: u64,
}

/// `union kbase_ioctl_mem_alias` (32 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseMemAlias {
    pub flags: u64,
    pub stride: u64,
    pub nents: u64,
    pub aliasing_info_or_gpu_va: u64,
}

/// `union kbase_ioctl_mem_flags_change` (24 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseMemFlagsChange {
    pub gpu_va: u64,
    pub flags: u64,
    pub mask: u64,
}

/// `struct kbase_ioctl_mem_exec_init` (8 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseMemExecInit {
    pub va_pages: u64,
}

/// `struct kbase_ioctl_cs_queue_register` (16 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseCsQueueRegister {
    pub buffer_gpu_addr: u64,
    pub buffer_size: u32,
    pub priority: u8,
    pub padding: [u8; 3],
}

/// `struct kbase_ioctl_cs_queue_kick` (8 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseCsQueueKick {
    pub buffer_gpu_addr: u64,
}

/// `union kbase_ioctl_cs_queue_bind` (16 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseCsQueueBind {
    pub buffer_gpu_addr_or_mmap_handle: u64,
    pub group_handle: u8,
    pub csi_index: u8,
    pub padding: [u8; 6],
}

/// `struct kbase_ioctl_cs_queue_group_create_1_6` (32 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseCsQueueGroupCreate16 {
    pub tiler_mask: u64,
    pub fragment_mask: u64,
    pub compute_mask: u64,
    pub cs_min: u8,
    pub priority: u8,
    pub tiler_max: u8,
    pub fragment_max: u8,
    pub compute_max: u8,
    pub padding: [u8; 3],
}

/// `union kbase_ioctl_cs_queue_group_create` (40 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseCsQueueGroupCreate {
    pub tiler_mask: u64,
    pub fragment_mask: u64,
    pub compute_mask: u64,
    pub cs_min: u8,
    pub priority: u8,
    pub tiler_max: u8,
    pub fragment_max: u8,
    pub compute_max: u8,
    pub csi_handlers: u8,
    pub padding: [u8; 2],
    pub reserved: u64,
}

/// `struct kbase_ioctl_kcpu_queue_new` / `_delete` (8 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseKcpuQueueId {
    pub id: u8,
    pub padding: [u8; 7],
}

/// `struct kbase_ioctl_kcpu_queue_enqueue` (16 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseKcpuQueueEnqueue {
    pub addr: u64,
    pub nr_commands: u32,
    pub id: u8,
    pub padding: [u8; 3],
}

/// `union kbase_ioctl_cs_tiler_heap_init` (24 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseCsTilerHeapInit {
    pub chunk_size: u32,
    pub initial_chunks: u32,
    pub max_chunks: u32,
    pub target_in_flight: u16,
    pub group_id: u8,
    pub padding: u8,
    pub buf_desc_va: u64,
}

/// `struct kbase_ioctl_cs_tiler_heap_term` (8 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseCsTilerHeapTerm {
    pub gpu_heap_va: u64,
}

/// `union kbase_ioctl_cs_get_glb_iface` (24 B).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KbaseCsGetGlbIface {
    pub max_group_num: u32,
    pub max_total_stream_num: u32,
    pub groups_ptr: u64,
    pub streams_ptr: u64,
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Pure encoder: the ioctl-argument view of a new KCPU queue command.
pub fn kcpu_queue_id(id: u8) -> KbaseKcpuQueueId {
    KbaseKcpuQueueId {
        id,
        padding: [0; 7],
    }
}

/// Open `/dev/mali0` and complete the CSF/JM handshake.
pub struct KbaseDevice {
    fd: RawFd,
    pub is_csf: bool,
    pub version: KbaseVersionCheck,
    tracking_page: *mut libc::c_void,
    pub gpu_props: Vec<u8>,
}

// SAFETY: the raw tracking-page address is owned by this handle and moving
// it across threads only moves the address; callers serialise via &mut self.
unsafe impl Send for KbaseDevice {}

impl KbaseDevice {
    /// Open a kbase node (`/dev/mali0`) and run the Mesa-proven bring-up:
    /// version handshake (CSF nr 52, else JM nr 0), SET_FLAGS(0), tracking
    /// page mmap, GPU properties, JIT init.
    pub fn open(path: &str) -> Result<Self> {
        // SAFETY: plain libc open; fd owned by the returned struct.
        let fd = unsafe {
            libc::open(
                std::ffi::CString::new(path)
                    .map_err(|_| VendorError::InvalidArgument("kbase node path has NUL"))?
                    .as_ptr(),
                libc::O_RDWR | libc::O_CLOEXEC,
                0,
            )
        };
        if fd < 0 {
            return Err(VendorError::Io("kbase open", errno()));
        }
        let mut dev = Self {
            fd,
            is_csf: false,
            version: KbaseVersionCheck::default(),
            tracking_page: libc::MAP_FAILED,
            gpu_props: Vec::new(),
        };
        if let Err(error) = dev.init() {
            dev.cleanup();
            return Err(error);
        }
        Ok(dev)
    }

    fn init(&mut self) -> Result<()> {
        let mut ver = KbaseVersionCheck::default();
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let csf = unsafe {
            libc::ioctl(
                self.fd,
                KBASE_IOCTL_VERSION_CHECK_CSF as _,
                &mut ver as *mut KbaseVersionCheck as *mut libc::c_void,
            )
        } == 0;
        if csf {
            self.is_csf = true;
        } else {
            let mut jm_ver = KbaseVersionCheck::default();
            // SAFETY: ioctl with valid struct pointer; fd owned by self.
            let rc = unsafe {
                libc::ioctl(
                    self.fd,
                    KBASE_IOCTL_VERSION_CHECK_JM as _,
                    &mut jm_ver as *mut KbaseVersionCheck as *mut libc::c_void,
                )
            };
            if rc != 0 {
                return Err(VendorError::Hardware("KBASE_VERSION_CHECK", errno()));
            }
            if jm_ver.major < 11 {
                return Err(VendorError::Unsupported(
                    "legacy kbase JM uAPI < 11.0 not supported",
                ));
            }
            ver = jm_ver;
            self.is_csf = false;
        }
        self.version = ver;

        let mut set_flags = KbaseSetFlags { create_flags: 0 };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        if unsafe {
            libc::ioctl(
                self.fd,
                KBASE_IOCTL_SET_FLAGS as _,
                &mut set_flags as *mut KbaseSetFlags as *mut libc::c_void,
            )
        } != 0
        {
            return Err(VendorError::Hardware("KBASE_SET_FLAGS", errno()));
        }

        // SAFETY: mmap tracking page at the fixed handle; required by kbase
        // before any memory operation.
        let tracking = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_NONE,
                libc::MAP_SHARED,
                self.fd,
                BASE_MEM_MAP_TRACKING_HANDLE as libc::off_t,
            )
        };
        if tracking == libc::MAP_FAILED {
            return Err(VendorError::Hardware("KBASE tracking mmap", errno()));
        }
        self.tracking_page = tracking;

        let mut props = KbaseGetGpuprops::default();
        // SAFETY: size query ioctl with null buffer; fd owned by self.
        let needed = unsafe {
            libc::ioctl(
                self.fd,
                KBASE_IOCTL_GET_GPUPROPS as _,
                &mut props as *mut KbaseGetGpuprops as *mut libc::c_void,
            )
        };
        if needed < 0 {
            return Err(VendorError::Hardware("KBASE_GET_GPUPROPS", errno()));
        }
        if needed > 0 {
            let size = needed as usize;
            let mut buf = vec![0u8; size];
            let mut req = KbaseGetGpuprops {
                buffer: buf.as_mut_ptr() as u64,
                size: size as u32,
                flags: 0,
            };
            // SAFETY: ioctl fills `buf` which lives through the call.
            let rc = unsafe {
                libc::ioctl(
                    self.fd,
                    KBASE_IOCTL_GET_GPUPROPS as _,
                    &mut req as *mut KbaseGetGpuprops as *mut libc::c_void,
                )
            };
            if rc < 0 {
                return Err(VendorError::Hardware("KBASE_GET_GPUPROPS", errno()));
            }
            buf.truncate(rc as usize);
            self.gpu_props = buf;
        }

        let mut jit = KbaseMemJitInit {
            va_pages: 1 << 25,
            max_allocations: 255,
            trim_level: 0,
            group_id: 0,
            padding: [0; 5],
            phys_pages: 1 << 25,
        };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        // Failure is non-fatal per kbase_kmod.c (tiler heaps need it).
        unsafe {
            libc::ioctl(
                self.fd,
                KBASE_IOCTL_MEM_JIT_INIT as _,
                &mut jit as *mut KbaseMemJitInit as *mut libc::c_void,
            );
        }
        Ok(())
    }

    fn cleanup(&mut self) {
        if self.tracking_page != libc::MAP_FAILED && !self.tracking_page.is_null() {
            // SAFETY: unmapping the tracking page mapped in init().
            unsafe { libc::munmap(self.tracking_page, 4096) };
            self.tracking_page = libc::MAP_FAILED;
        }
        if self.fd >= 0 {
            // SAFETY: close our own fd once.
            unsafe { libc::close(self.fd) };
            self.fd = -1;
        }
    }

    /// `MEM_ALLOC`: reserve `va_pages` with `flags`, returning the GPU VA.
    pub fn mem_alloc(&self, va_pages: u64, flags: u64) -> Result<u64> {
        let mut req = KbaseMemAlloc {
            va_pages,
            commit_pages: va_pages,
            extension: 0,
            flags,
        };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                KBASE_IOCTL_MEM_ALLOC as _,
                &mut req as *mut KbaseMemAlloc as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("KBASE_MEM_ALLOC", errno()));
        }
        Ok(req.flags) // out view: { flags, gpu_va }
    }

    /// `MEM_ALLOC` returning both output words (out.flags, out.gpu_va).
    pub fn mem_alloc_raw(&self, va_pages: u64, flags: u64) -> Result<(u64, u64)> {
        let mut buf = [0u64; 4];
        buf[0] = va_pages;
        buf[1] = va_pages;
        buf[2] = 0;
        buf[3] = flags;
        // SAFETY: ioctl with valid 32-byte buffer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                KBASE_IOCTL_MEM_ALLOC as _,
                buf.as_mut_ptr() as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("KBASE_MEM_ALLOC", errno()));
        }
        Ok((buf[0], buf[1]))
    }

    /// `MEM_FREE`.
    pub fn mem_free(&self, gpu_addr: u64) -> Result<()> {
        let mut req = KbaseMemFree { gpu_addr };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                KBASE_IOCTL_MEM_FREE as _,
                &mut req as *mut KbaseMemFree as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("KBASE_MEM_FREE", errno()));
        }
        Ok(())
    }

    /// `MEM_SYNC` cache maintenance on a CPU-mapped allocation.
    pub fn mem_sync(&self, handle: u64, user_addr: u64, size: u64, typ: u8) -> Result<()> {
        let mut req = KbaseMemSync {
            handle,
            user_addr,
            size,
            typ,
            padding: [0; 7],
        };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                KBASE_IOCTL_MEM_SYNC as _,
                &mut req as *mut KbaseMemSync as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("KBASE_MEM_SYNC", errno()));
        }
        Ok(())
    }
}

impl Drop for KbaseDevice {
    fn drop(&mut self) {
        self.cleanup();
    }
}

/// dxd-core-facing vendor device over kbase.
pub struct KbaseDev {
    dev: KbaseDevice,
    programs: HashMap<u64, CompiledProgram>,
    next_program: u64,
}

impl KbaseDev {
    /// Open `/dev/mali0` (or a caller-supplied kbase node path).
    pub fn open(path: &str) -> Result<Self> {
        Ok(Self {
            dev: KbaseDevice::open(path)?,
            programs: HashMap::new(),
            next_program: 1,
        })
    }

    /// Access the underlying kbase handle.
    pub fn raw(&self) -> &KbaseDevice {
        &self.dev
    }
}

const KBASE_ALLOC_FLAGS: u64 = BASE_MEM_PROT_CPU_RD
    | BASE_MEM_PROT_CPU_WR
    | BASE_MEM_PROT_GPU_RD
    | BASE_MEM_PROT_GPU_WR
    | BASE_MEM_COHERENT_LOCAL
    | BASE_MEM_SAME_VA
    | BASE_MEM_CACHED_CPU;

impl VendorDevice for KbaseDev {
    fn vendor(&self) -> VendorKind {
        VendorKind::Mali
    }

    fn device_name(&self) -> String {
        format!(
            "kbase Mali {} uAPI {}.{}",
            if self.dev.is_csf { "CSF" } else { "JM" },
            self.dev.version.major,
            self.dev.version.minor
        )
    }

    fn alloc_gpu(&mut self, size: u64) -> Result<GpuMem> {
        let size = page_align_up(size.max(1));
        let va_pages = size / 4096;
        let (out_flags, gpu_va) = self.dev.mem_alloc_raw(va_pages, KBASE_ALLOC_FLAGS)?;
        if out_flags & (BASE_MEM_SAME_VA | BASE_MEM_NEED_MMAP) == 0 {
            return Err(VendorError::Unsupported(
                "kbase allocation without SAME_VA (32-bit client or EXEC_VA zone)",
            ));
        }
        // SAFETY: mmap at the GPU VA cookie returned by MEM_ALLOC.
        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                self.dev.fd,
                gpu_va as libc::off_t,
            )
        };
        if map == libc::MAP_FAILED {
            let _ = self.dev.mem_free(gpu_va);
            return Err(VendorError::Hardware("kbase BO mmap", errno()));
        }
        Ok(GpuMem {
            handle: gpu_va,
            gpu_va,
            size,
            cpu_ptr: Some(map as *mut u8),
        })
    }

    fn free_gpu(&mut self, mem: &GpuMem) -> Result<()> {
        if let Some(ptr) = mem.cpu_ptr {
            // SAFETY: ptr was mapped by alloc_gpu for mem.size bytes.
            unsafe { libc::munmap(ptr as *mut libc::c_void, mem.size as usize) };
        }
        self.dev.mem_free(mem.gpu_va)
    }

    fn map_cpu(&mut self, mem: &mut GpuMem) -> Result<()> {
        if mem.cpu_ptr.is_some() {
            return Ok(());
        }
        // SAFETY: mmap at the GPU VA cookie returned by MEM_ALLOC.
        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                mem.size as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                self.dev.fd,
                mem.gpu_va as libc::off_t,
            )
        };
        if map == libc::MAP_FAILED {
            return Err(VendorError::Hardware("kbase BO mmap", errno()));
        }
        mem.cpu_ptr = Some(map as *mut u8);
        Ok(())
    }

    fn unmap_cpu(&mut self, mem: &mut GpuMem) -> Result<()> {
        if let Some(ptr) = mem.cpu_ptr.take() {
            // SAFETY: ptr was mapped for mem.size bytes.
            if unsafe { libc::munmap(ptr as *mut libc::c_void, mem.size as usize) } != 0 {
                return Err(VendorError::Hardware("kbase munmap", errno()));
            }
        }
        Ok(())
    }

    fn upload(&mut self, mem: &mut GpuMem, data: &[u8]) -> Result<()> {
        let already = mem.cpu_ptr.is_some();
        if !already {
            self.map_cpu(mem)?;
        }
        let p = mem.cpu_ptr.expect("mapped above");
        if data.len() > mem.size as usize {
            if !already {
                self.unmap_cpu(mem)?;
            }
            return Err(VendorError::InvalidArgument(
                "upload larger than allocation",
            ));
        }
        // SAFETY: the mapping covers mem.size >= data.len() bytes.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len()) };
        self.dev.mem_sync(
            mem.gpu_va,
            p as u64,
            data.len() as u64,
            BASE_SYNCSET_OP_MSYNC,
        )?;
        if !already {
            self.unmap_cpu(mem)?;
        }
        Ok(())
    }

    fn download(&mut self, mem: &GpuMem, dst: &mut [u8]) -> Result<()> {
        let mut local = *mem;
        let already = local.cpu_ptr.is_some();
        if !already {
            self.map_cpu(&mut local)?;
        }
        let p = local.cpu_ptr.expect("mapped above");
        if dst.len() > local.size as usize {
            if !already {
                self.unmap_cpu(&mut local)?;
            }
            return Err(VendorError::InvalidArgument(
                "download larger than allocation",
            ));
        }
        self.dev.mem_sync(
            local.gpu_va,
            p as u64,
            dst.len() as u64,
            BASE_SYNCSET_OP_CSYNC,
        )?;
        // SAFETY: the mapping covers local.size >= dst.len() bytes.
        unsafe { std::ptr::copy_nonoverlapping(p, dst.as_mut_ptr(), dst.len()) };
        if !already {
            self.unmap_cpu(&mut local)?;
        }
        Ok(())
    }

    fn load_program(&mut self, prog: &CompiledProgram) -> Result<u64> {
        let id = self.next_program;
        self.next_program += 1;
        self.programs.insert(id, prog.clone());
        Ok(id)
    }

    fn submit_compute(&mut self, _program: u64, _args: &DispatchArgs) -> Result<Submission> {
        // Full path on CSF: allocate a CSG (CS_QUEUE_GROUP_CREATE), bind a
        // CS queue (CS_QUEUE_REGISTER/BIND), emit the Panfrost/PanVK NIR ->
        // CSF command stream into the ring and CS_QUEUE_KICK; on JM: emit
        // a job-slot atom chain. All ioctls are encoded above; the stream
        // builder is the documented first-run task.
        Err(VendorError::Unsupported(
            "Mali CSF/JM command-stream builder + Panfrost NIR backend — kbase ioctls encodable; stream pending first-run (XREF-CSF)",
        ))
    }

    fn wait(&mut self, _sub: &Submission, _timeout: Duration) -> Result<()> {
        // CSF completion is observed through a kbase sync stream fd
        // (KBASE_IOCTL_STREAM_CREATE + kernel fence), which the stream
        // builder will own.
        Err(VendorError::Unsupported(
            "Mali kbase completion wait needs a sync stream bound to the CS queue",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_c_checked_headers() {
        assert_eq!(KBASE_IOCTL_VERSION_CHECK_CSF, 0xC004_8034);
        assert_eq!(KBASE_IOCTL_VERSION_CHECK_JM, 0xC004_8000);
        assert_eq!(KBASE_IOCTL_SET_FLAGS, 0x4004_8001);
        assert_eq!(KBASE_IOCTL_GET_GPUPROPS, 0x4010_8003);
        assert_eq!(KBASE_IOCTL_MEM_ALLOC, 0xC020_8005);
        assert_eq!(KBASE_IOCTL_MEM_ALLOC_EX, 0xC040_803B);
        assert_eq!(KBASE_IOCTL_MEM_FREE, 0x4008_8007);
        assert_eq!(KBASE_IOCTL_MEM_JIT_INIT, 0x4018_800E);
        assert_eq!(KBASE_IOCTL_MEM_SYNC, 0x4020_800F);
        assert_eq!(KBASE_IOCTL_MEM_FIND_CPU_OFFSET, 0xC018_8010);
        assert_eq!(KBASE_IOCTL_MEM_ALIAS, 0xC020_8015);
        assert_eq!(KBASE_IOCTL_MEM_IMPORT, 0xC018_8016);
        assert_eq!(KBASE_IOCTL_MEM_FLAGS_CHANGE, 0x4018_8017);
        assert_eq!(KBASE_IOCTL_MEM_EXEC_INIT, 0x4008_8026);
        assert_eq!(KBASE_IOCTL_CS_QUEUE_REGISTER, 0x4010_8024);
        assert_eq!(KBASE_IOCTL_CS_QUEUE_KICK, 0x4008_8025);
        assert_eq!(KBASE_IOCTL_CS_QUEUE_BIND, 0xC010_8027);
        assert_eq!(KBASE_IOCTL_CS_QUEUE_TERMINATE, 0x4008_8029);
        assert_eq!(KBASE_IOCTL_CS_QUEUE_GROUP_CREATE_1_6, 0xC020_802A);
        assert_eq!(KBASE_IOCTL_CS_QUEUE_GROUP_TERMINATE, 0x4008_802B);
        assert_eq!(KBASE_IOCTL_CS_EVENT_SIGNAL, 0x802C);
        assert_eq!(KBASE_IOCTL_KCPU_QUEUE_CREATE, 0x8008_802D);
        assert_eq!(KBASE_IOCTL_KCPU_QUEUE_DELETE, 0x4008_802E);
        assert_eq!(KBASE_IOCTL_KCPU_QUEUE_ENQUEUE, 0x4010_802F);
        assert_eq!(KBASE_IOCTL_CS_TILER_HEAP_INIT, 0xC018_8030);
        assert_eq!(KBASE_IOCTL_CS_TILER_HEAP_TERM, 0x4008_8031);
        assert_eq!(KBASE_IOCTL_CS_GET_GLB_IFACE, 0xC018_8033);
        assert_eq!(KBASE_IOCTL_CS_QUEUE_GROUP_CREATE, 0xC028_803A);
    }

    #[test]
    fn struct_sizes_match_c_checked_headers() {
        assert_eq!(std::mem::size_of::<KbaseVersionCheck>(), 4);
        assert_eq!(std::mem::size_of::<KbaseSetFlags>(), 4);
        assert_eq!(std::mem::size_of::<KbaseGetGpuprops>(), 16);
        assert_eq!(std::mem::size_of::<KbaseMemAlloc>(), 32);
        assert_eq!(std::mem::size_of::<KbaseMemAllocEx>(), 64);
        assert_eq!(std::mem::size_of::<KbaseMemFree>(), 8);
        assert_eq!(std::mem::size_of::<KbaseMemSync>(), 32);
        assert_eq!(std::mem::size_of::<KbaseMemJitInit>(), 24);
        assert_eq!(std::mem::size_of::<KbaseMemFindCpuOffset>(), 24);
        assert_eq!(std::mem::size_of::<KbaseMemAlias>(), 32);
        assert_eq!(std::mem::size_of::<KbaseMemFlagsChange>(), 24);
        assert_eq!(std::mem::size_of::<KbaseMemExecInit>(), 8);
        assert_eq!(std::mem::size_of::<KbaseCsQueueRegister>(), 16);
        assert_eq!(std::mem::size_of::<KbaseCsQueueKick>(), 8);
        assert_eq!(std::mem::size_of::<KbaseCsQueueBind>(), 16);
        assert_eq!(std::mem::size_of::<KbaseCsQueueGroupCreate16>(), 32);
        assert_eq!(std::mem::size_of::<KbaseCsQueueGroupCreate>(), 40);
        assert_eq!(std::mem::size_of::<KbaseKcpuQueueId>(), 8);
        assert_eq!(std::mem::size_of::<KbaseKcpuQueueEnqueue>(), 16);
        assert_eq!(std::mem::size_of::<KbaseCsTilerHeapInit>(), 24);
        assert_eq!(std::mem::size_of::<KbaseCsTilerHeapTerm>(), 8);
        assert_eq!(std::mem::size_of::<KbaseCsGetGlbIface>(), 24);
    }

    #[test]
    fn tracking_handle_and_flags() {
        assert_eq!(BASE_MEM_MAP_TRACKING_HANDLE, 0x3000);
        // Mesh with pan_kmod's kbase_kmod.c to_kbase_mem_flags default.
        assert_eq!(
            BASE_MEM_PROT_CPU_RD
                | BASE_MEM_PROT_CPU_WR
                | BASE_MEM_PROT_GPU_RD
                | BASE_MEM_PROT_GPU_WR,
            0x000F
        );
        assert_eq!(BASE_MEM_SAME_VA, 0x2000);
        assert_eq!(BASE_MEM_CACHED_CPU, 0x1000);
    }

    #[test]
    fn open_missing_node_reports_io_error() {
        match KbaseDevice::open("/dev/does-not-exist-mali") {
            Err(VendorError::Io(_, _)) => {}
            Err(other) => panic!("unexpected error: {other}"),
            Ok(_) => panic!("opened a node that does not exist"),
        }
    }
}
