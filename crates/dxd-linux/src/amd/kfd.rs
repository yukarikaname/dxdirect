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

// KFD queue types (kfd_ioctl.h, vendored): KFD_IOC_QUEUE_TYPE_COMPUTE
// = 0x0 (raw HSA packets), KFD_IOC_QUEUE_TYPE_COMPUTE_AQL = 0x2 (Architected
// Queuing Language packets). The dxdirect seam builds raw HSA packets, so
// the queue is created with type 0.
pub const KFD_QUEUE_TYPE_COMPUTE: u32 = 0x0;
pub const KFD_QUEUE_TYPE_COMPUTE_AQL: u32 = 0x2;
pub const KFD_QUEUE_TYPE_SDMA: u32 = 0x1;
/// KFD_MIN_QUEUE_RING_SIZE from kfd_ioctl.h (bytes).
pub const KFD_MIN_QUEUE_RING_SIZE: u32 = 1024;
// Memory policies (XREF: ROCm KFD documentation — not in the uapi header).
pub const KFD_POLICY_DEFAULT: u32 = 0;
pub const KFD_POLICY_CACHED: u32 = 1;
pub const KFD_POLICY_UNCACHED: u32 = 2;

/// AMDKFD_IOC_GET_PROCESS_APERTURES (nr 0x06, IOR, deprecated but present
/// in every shipped header; the _NEW variant needs an array allocation
/// the same struct size covers). Layout: 7 x kfd_process_device_apertures
/// (56 B each: lds/scratch/gpuvm base+limit u64s + gpu_id/pad u32s) +
/// num_of_nodes/pad u32s = 400 B.
const KFD_IOC_GET_PROCESS_APERTURES: u64 = ioc(IOC_READ, KFD_TYPE, 0x06, 400);

/// `kfd_process_device_apertures` (56 bytes, from KFD).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KfdApertures {
    pub lds_base: u64,
    pub lds_limit: u64,
    pub scratch_base: u64,
    pub scratch_limit: u64,
    pub gpuvm_base: u64,
    pub gpuvm_limit: u64,
    pub gpu_id: u32,
    pub pad: u32,
}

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
    /// Process apertures for this GPU (GET_PROCESS_APERTURES; filled on
    /// demand by [`Kfd::apertures`]).
    apertures: Option<KfdApertures>,
    /// ALLOC_MEMORY_OF_GPU replies: handle -> mmap_offset (the file
    /// offset [`Kfd::mmap_mem`] must pass).
    mmap_offsets: std::collections::HashMap<u64, u64>,
}

impl Kfd {
    /// Open /dev/kfd and acquire the VM for `gpu_id`.
    pub fn open(gpu_id: u32, drm_fd: RawFd) -> Result<Self> {
        // SAFETY: open is a plain libc call; the fd is owned by this struct.
        let fd = unsafe { libc::open(c"/dev/kfd".as_ptr(), libc::O_RDWR, 0) };
        if fd < 0 {
            return Err(VendorError::Io("/dev/kfd open", std::io::Error::last_os_error().raw_os_error().unwrap_or(0)));
        }
        let mut k = Self {
            fd,
            gpu_id,
            apertures: None,
            mmap_offsets: std::collections::HashMap::new(),
        };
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
        self.mmap_offsets.insert(args.handle, args.mmap_offset);
        Ok((args.handle, args.va_addr))
    }

    /// GET_PROCESS_APERTURES for this GPU (cached after the first call).
    pub fn apertures(&mut self) -> Result<KfdApertures> {
        if let Some(a) = self.apertures {
            return Ok(a);
        }
        // 7 aperture slots (56 B each) + num_of_nodes/pad = 400 B.
        let mut buf = [0u8; 400];
        // SAFETY: ioctl writes a live 400 B buffer; fd owned by self.
        let rc = unsafe {
            libc::ioctl(
                self.fd,
                KFD_IOC_GET_PROCESS_APERTURES as _,
                buf.as_mut_ptr() as *mut libc::c_void,
            )
        };
        if rc != 0 {
            return Err(VendorError::Hardware("KFD_GET_PROCESS_APERTURES", std::io::Error::last_os_error().raw_os_error().unwrap_or(0)));
        }
        let num_of_nodes =
            u32::from_le_bytes(buf[392..396].try_into().unwrap());
        if num_of_nodes < 1 || num_of_nodes > 7 {
            return Err(VendorError::Hardware("KFD_GET_PROCESS_APERTURES", 0));
        }
        // Find this GPU's slot; the array is indexed by node order, not
        // gpu_id, so match the reported gpu_id field.
        let mut found = None;
        for i in 0..num_of_nodes as usize {
            let slot = &buf[i * 56..(i + 1) * 56];
            let apertures = KfdApertures {
                lds_base: u64::from_le_bytes(slot[0..8].try_into().unwrap()),
                lds_limit: u64::from_le_bytes(slot[8..16].try_into().unwrap()),
                scratch_base: u64::from_le_bytes(slot[16..24].try_into().unwrap()),
                scratch_limit: u64::from_le_bytes(slot[24..32].try_into().unwrap()),
                gpuvm_base: u64::from_le_bytes(slot[32..40].try_into().unwrap()),
                gpuvm_limit: u64::from_le_bytes(slot[40..48].try_into().unwrap()),
                gpu_id: u32::from_le_bytes(slot[48..52].try_into().unwrap()),
                pad: 0,
            };
            if apertures.gpu_id == self.gpu_id {
                found = Some(apertures);
                break;
            }
        }
        let found = found.ok_or(VendorError::Hardware("KFD_GET_PROCESS_APERTURES", 0))?;
        self.apertures = Some(found);
        Ok(found)
    }

    /// CPU-map an allocation at its GPU VA (the KFD mmap protocol: the
    /// file offset is the allocation's `mmap_offset`, and the mapping
    /// lands at the requested GPU VA hint).
    ///
    /// XREF-KFD-MMAP: the hint-not-fixed mmap + address check is the
    /// structurally sound protocol (ROCM maps at the GPU VA); first
    /// hardware run confirms whether MAP_FIXED is required on this
    /// kernel.
    pub fn mmap_mem(&self, handle: u64, va: u64, size: u64) -> Result<*mut u8> {
        let mmap_offset = *self
            .mmap_offsets
            .get(&handle)
            .ok_or(VendorError::Internal("unknown KFD allocation handle"))?;
        let addr = unsafe {
            libc::mmap(
                va as *mut libc::c_void,
                size as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                self.fd,
                mmap_offset as libc::off_t,
            )
        };
        if addr == libc::MAP_FAILED {
            return Err(VendorError::Hardware("KFD_MMAP", std::io::Error::last_os_error().raw_os_error().unwrap_or(0)));
        }
        if addr as u64 != va {
            // The kernel placed the mapping elsewhere; hand it back and
            // refuse (no retry discipline).
            unsafe { libc::munmap(addr, size as usize) };
            return Err(VendorError::Hardware("KFD_MMAP", 0));
        }
        Ok(addr as *mut u8)
    }

    /// Unmap a CPU mapping created by [`Kfd::mmap_mem`].
    pub fn unmap_mem(&self, addr: *mut u8, size: u64) -> Result<()> {
        // SAFETY: unmapping a range this process mapped via mmap_mem.
        if unsafe { libc::munmap(addr as *mut libc::c_void, size as usize) } != 0 {
            return Err(VendorError::Hardware("KFD_MUNMAP", std::io::Error::last_os_error().raw_os_error().unwrap_or(0)));
        }
        Ok(())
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
    /// XREF-KFD-DOORBELL: the aperture base is available through
    /// [`Kfd::apertures`], but which aperture window carries the queue
    /// doorbell pages (and whether the written value is the queue AID =
    /// queue_type<<24 | queue_id or the new write-pointer value) is
    /// kernel-internal; first hardware run confirms against the KFD
    /// source / ROCr writer. Until then this seam stays callable but
    /// untrusted.
    pub fn ring_doorbell(&self, aperture_base: u64, doorbell_offset: u64, aid: u32) -> Result<()> {
        if aperture_base == 0 {
            return Err(VendorError::Unsupported("aperture base not available"));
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