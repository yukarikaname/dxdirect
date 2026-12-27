//! AMD KFD kernel interface (/dev/kfd ioctls).
//!
//! Struct layouts and ioctl numbers are encoded from the vendored uapi
//! header reference/uapi/kfd_ioctl.h (kernel master, fetched 2026-12-27):
//!   AMDKFD_IOCTL_BASE 'K' (0x4B)
//!   0x02 CREATE_QUEUE  (IOWR, kfd_ioctl_create_queue_args, 96 B)
//!   0x03 DESTROY_QUEUE (IOWR, kfd_ioctl_destroy_queue_args, 8 B)
//!   0x04 SET_MEMORY_POLICY (IOW, kfd_ioctl_set_memory_policy_args, 32 B)
//!   0x15 ACQUIRE_VM    (IOW,  kfd_ioctl_acquire_vm_args, 8 B)
//!   0x16 ALLOC_MEMORY_OF_GPU (IOWR, kfd_ioctl_alloc_memory_of_gpu_args, 40 B)
//!   0x17 FREE_MEMORY_OF_GPU  (IOW,  kfd_ioctl_free_memory_of_gpu_args, 8 B)
//!   0x18 MAP_MEMORY_TO_GPU   (IOWR, kfd_ioctl_map_memory_to_gpu_args, 24 B)
//!
//! NOT YET RUN ON HARDWARE (no AMD card on hand; owner directive
//! 2026-12-27: code first, verify on borrowed hardware). Every constant
//! that could not be double-sourced carries an XREF marker.
//!
//! KFD queue model (for the submission path, see super::hsa):
//!   - a user-space ring buffer (GPU VA, page-aligned, KFD-mapped)
//!   - write/read pointer = GPU VAs of u32 counters in that ring
//!   - doorbell = a u32 write to the AID page at doorbell_offset
//!     (XREF: KFD documentation "doorbell" section; the AID page is part
//!     of the process aperture returned by GET_PROCESS_APERTURES)

use super::super::vendor::{page_align_up, Result, VendorError};
use std::os::unix::io::{AsRawFd, RawFd};

/// Linux _IOC encoding (asm-generic/ioctl.h):
/// (dir << 30) | (size << 16) | (type << 8) | nr
const fn ioc(dir: u64, typ: u64, nr: u64, size: u64) -> u64 {
    (dir << 30) | (size << 16) | (typ << 8) | nr
}
const IOC_WRITE: u64 = 1;
const IOC_READ: u64 = 2;
const KFD_TYPE: u64 = b'K' as u64; // AMDKFD_IOCTL_BASE 'K' = 0x4B

// ioctl numbers (size = sizeof(struct) from the uapi header).
const KFD_IOC_CREATE_QUEUE: u64 = ioc(IOC_READ | IOC_WRITE, KFD_TYPE, 0x02, 96);
const KFD_IOC_DESTROY_QUEUE: u64 = ioc(IOC_READ | IOC_WRITE, KFD_TYPE, 0x03, 8);
const KFD_IOC_SET_MEMORY_POLICY: u64 = ioc(IOC_WRITE, KFD_TYPE, 0x04, 32);
const KFD_IOC_ACQUIRE_VM: u64 = ioc(IOC_WRITE, KFD_TYPE, 0x15, 8);
const KFD_IOC_ALLOC_MEMORY_OF_GPU: u64 = ioc(IOC_READ | IOC_WRITE, KFD_TYPE, 0x16, 40);
const KFD_IOC_FREE_MEMORY_OF_GPU: u64 = ioc(IOC_WRITE, KFD_TYPE, 0x17, 8);
const KFD_IOC_MAP_MEMORY_TO_GPU: u64 = ioc(IOC_READ | IOC_WRITE, KFD_TYPE, 0x18, 24);

// KFD queue types (XREF: ROCm KFD documentation — not defined in
// kfd_ioctl.h itself). COMPUTE=2 is the value used by ROCm's user-mode
// queues for compute dispatch.
pub const KFD_QUEUE_TYPE_COMPUTE: u32 = 2;
// Memory policies (XREF: same source).
pub const KFD_POLICY_DEFAULT: u32 = 0;
pub const KFD_POLICY_CACHED: u32 = 1;
pub const KFD_POLICY_UNCACHED: u32 = 2;

#[repr(C)]
struct KfdAllocMemArgs {
    va_addr: u64,
    size: u64,
    handle: u64,
    mmap_offset: u64,
    gpu_id: u32,
    flags: u32,
}

#[repr(C)]
struct KfdFreeMemArgs {
    handle: u64,
}

#[repr(C)]
struct KfdMapMemArgs {
    handle: u64,
    device_ids_array_ptr: u64,
    n_devices: u32,
    n_success: u32,
}

#[repr(C)]
struct KfdAcquireVmArgs {
    drm_fd: u32,
    gpu_id: u32,
}

#[repr(C)]
#[allow(dead_code)]
struct KfdSetMemPolicyArgs {
    alternate_aperture_base: u64,
    alternate_aperture_size: u64,
    gpu_id: u32,
    default_policy: u32,
    alternate_policy: u32,
    misc_process_flag: u32,
}

#[repr(C)]
#[allow(dead_code)]
struct KfdCreateQueueArgs {
    ring_base_address: u64,
    write_pointer_address: u64,
    read_pointer_address: u64,
    doorbell_offset: u64, // from KFD
    ring_size: u32,
    gpu_id: u32,
    queue_type: u32,
    queue_percentage: u32,
    queue_priority: u32,
    queue_id: u32, // from KFD
    eop_buffer_address: u64,
    eop_buffer_size: u64,
    ctx_save_restore_address: u64,
    ctx_save_restore_size: u32,
    ctl_stack_size: u32,
    sdma_engine_id: u32,
    metadata_ring_size: u32,
}

#[repr(C)]
struct KfdDestroyQueueArgs {
    queue_id: u32,
    pad: u32,
}

/// An open /dev/kfd handle bound to one GPU.
pub struct Kfd {
    pub fd: RawFd,
    pub gpu_id: u32,
    /// Process aperture base (XREF: GET_PROCESS_APERTURES 0x06 — the AID
    /// doorbell pages live here; not yet encoded, doorbell writes need it).
    pub apertures_base: u64,
}

impl Kfd {
    /// Open /dev/kfd and acquire the VM for `gpu_id`.
    pub fn open(gpu_id: u32, drm_fd: RawFd) -> Result<Self> {
        // SAFETY: open is a plain libc call; the fd is owned by this struct.
        let fd = unsafe { libc::open(c"/dev/kfd".as_ptr(), libc::O_RDWR, 0) };
        if fd < 0 {
            return Err(VendorError::Io("/dev/kfd open", std::io::Error::last_os_error().raw_os_error().unwrap_or(0)));
        }
        let mut k = Self { fd, gpu_id, apertures_base: 0 };
        // ACQUIRE_VM binds the KFD process context to the DRM device.
        let args = KfdAcquireVmArgs { drm_fd: drm_fd as u32, gpu_id };
        // SAFETY: ioctl with a valid pointer to a live struct; fd valid.
        let rc = unsafe {
            libc::ioctl(k.fd, KFD_IOC_ACQUIRE_VM as _, &args as *const KfdAcquireVmArgs as *mut libc::c_void)
        };
        if rc != 0 {
            let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            // SAFETY: close our own fd.
            unsafe { libc::close(k.fd) };
            return Err(VendorError::Hardware("KFD_ACQUIRE_VM", e));
        }
        Ok(k)
    }

    /// ALLOC_MEMORY_OF_GPU: allocate `size` bytes at GPU VA hint `va_addr`
    /// (0 = KFD chooses). Returns (handle, va).
    pub fn alloc_memory(&mut self, va_addr: u64, size: u64) -> Result<(u64, u64)> {
        let size = page_align_up(size);
        let mut args = KfdAllocMemArgs {
            va_addr,
            size,
            handle: 0,
            mmap_offset: 0,
            gpu_id: self.gpu_id,
            flags: 0,
        };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(self.fd, KFD_IOC_ALLOC_MEMORY_OF_GPU as _, &mut args as *mut KfdAllocMemArgs as *mut libc::c_void)
        };
        if rc != 0 {
            return Err(VendorError::Hardware("KFD_ALLOC_MEMORY_OF_GPU", std::io::Error::last_os_error().raw_os_error().unwrap_or(0)));
        }
        Ok((args.handle, args.va_addr))
    }

    /// MAP_MEMORY_TO_GPU: make an allocation visible to `gpu_id`.
    pub fn map_memory(&mut self, handle: u64) -> Result<()> {
        let gpu = self.gpu_id;
        let mut args = KfdMapMemArgs {
            handle,
            device_ids_array_ptr: (&gpu as *const u32) as u64,
            n_devices: 1,
            n_success: 0,
        };
        // SAFETY: ioctl; gpu lives through the call; fd owned by self.
        let rc = unsafe {
            libc::ioctl(self.fd, KFD_IOC_MAP_MEMORY_TO_GPU as _, &mut args as *mut KfdMapMemArgs as *mut libc::c_void)
        };
        if rc != 0 || args.n_success != 1 {
            return Err(VendorError::Hardware("KFD_MAP_MEMORY_TO_GPU", std::io::Error::last_os_error().raw_os_error().unwrap_or(0)));
        }
        Ok(())
    }

    /// FREE_MEMORY_OF_GPU.
    pub fn free_memory(&mut self, handle: u64) -> Result<()> {
        let args = KfdFreeMemArgs { handle };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(self.fd, KFD_IOC_FREE_MEMORY_OF_GPU as _, &args as *const KfdFreeMemArgs as *mut libc::c_void)
        };
        if rc != 0 {
            return Err(VendorError::Hardware("KFD_FREE_MEMORY_OF_GPU", std::io::Error::last_os_error().raw_os_error().unwrap_or(0)));
        }
        Ok(())
    }

    /// CREATE_QUEUE: a compute queue on a user-space ring.
    ///
    /// `ring_gpu_va`/`ring_size` must be a page-aligned GPU allocation
    /// (alloc_memory first); `write_ptr_gpu_va`/`read_ptr_gpu_va` are GPU
    /// VAs of u32 counters inside that ring; `eop_gpu_va` an EOP buffer
    /// GPU VA (size 4 KiB minimum, XREF: KFD docs). Returns (queue_id,
    /// doorbell_offset).
    #[allow(clippy::too_many_arguments)]
    pub fn create_queue(
        &mut self,
        ring_gpu_va: u64,
        ring_size: u32,
        write_ptr_gpu_va: u64,
        read_ptr_gpu_va: u64,
        eop_gpu_va: u64,
    ) -> Result<(u32, u64)> {
        let mut args = KfdCreateQueueArgs {
            ring_base_address: ring_gpu_va,
            write_pointer_address: write_ptr_gpu_va,
            read_pointer_address: read_ptr_gpu_va,
            doorbell_offset: 0,
            ring_size,
            gpu_id: self.gpu_id,
            queue_type: KFD_QUEUE_TYPE_COMPUTE,
            queue_percentage: 100,
            queue_priority: 0,
            queue_id: 0,
            eop_buffer_address: eop_gpu_va,
            eop_buffer_size: 4096,
            ctx_save_restore_address: 0,
            ctx_save_restore_size: 0,
            ctl_stack_size: 0,
            sdma_engine_id: 0,
            metadata_ring_size: 0,
        };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(self.fd, KFD_IOC_CREATE_QUEUE as _, &mut args as *mut KfdCreateQueueArgs as *mut libc::c_void)
        };
        if rc != 0 {
            return Err(VendorError::Hardware("KFD_CREATE_QUEUE", std::io::Error::last_os_error().raw_os_error().unwrap_or(0)));
        }
        Ok((args.queue_id, args.doorbell_offset))
    }

    /// DESTROY_QUEUE.
    pub fn destroy_queue(&mut self, queue_id: u32) -> Result<()> {
        let args = KfdDestroyQueueArgs { queue_id, pad: 0 };
        // SAFETY: ioctl with valid struct pointer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(self.fd, KFD_IOC_DESTROY_QUEUE as _, &args as *const KfdDestroyQueueArgs as *mut libc::c_void)
        };
        if rc != 0 {
            return Err(VendorError::Hardware("KFD_DESTROY_QUEUE", std::io::Error::last_os_error().raw_os_error().unwrap_or(0)));
        }
        Ok(())
    }

    /// Doorbell write: ring the queue's doorbell at `doorbell_offset`
    /// within the process aperture.
    ///
    /// XREF: the aperture base comes from GET_PROCESS_APERTURES (0x06,
    /// not yet encoded); `aperture_base` must be filled before this is
    /// callable. The doorbell value = the queue's AID (XREF: KFD docs —
    /// AID = queue_type<<24 | queue_id for compute queues; marked
    /// unverified).
    pub fn ring_doorbell(&self, aperture_base: u64, doorbell_offset: u64, aid: u32) -> Result<()> {
        if aperture_base == 0 {
            return Err(VendorError::Unsupported("aperture base (GET_PROCESS_APERTURES not yet encoded)"));
        }
        let ptr = (aperture_base + doorbell_offset) as *mut u32;
        // SAFETY: the aperture page is mapped process-wide by KFD; the
        // offset comes from CREATE_QUEUE's output.
        unsafe { std::ptr::write_volatile(ptr, aid) };
        Ok(())
    }
}

impl AsRawFd for Kfd {
    fn as_raw_fd(&self) -> RawFd {
        self.fd
    }
}

impl Drop for Kfd {
    fn drop(&mut self) {
        // SAFETY: close our own fd once.
        unsafe { libc::close(self.fd) };
    }
}