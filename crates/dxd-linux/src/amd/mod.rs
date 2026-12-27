//! AMD vendor module: KFD (/dev/kfd) + HSA packets + ACO toolchain seam.
//!
//! Execution model (all structurally implemented, hardware-unverified):
//!   alloc  -> KFD_ALLOC_MEMORY_OF_GPU + MAP_MEMORY_TO_GPU
//!   program-> ACO ISA blob -> code object (compiler seam)
//!   dispatch-> HSA kernel-dispatch packet on a KFD compute queue ring,
//!             write-pointer publish + doorbell ring
//!   wait   -> completion-signal word poll (HSA packet completion_signal)
//!             with timeout; KFD event ioctls (0x0C/0x0D) are the
//!             interrupt-driven alternative (XREF at first run).

pub mod compiler;
pub mod hsa;
pub mod kfd;

use super::vendor::{
    CompiledProgram, DispatchArgs, GpuMem, Result, Submission, VendorDevice, VendorError, VendorKind,
};
use kfd::Kfd;
use std::collections::HashMap;
use std::os::unix::io::RawFd;
use std::time::{Duration, Instant};

/// Ring geometry (power-of-two pages; XREF: KFD minimum ring rules).
const RING_PAGES: u32 = 4;
const RING_SIZE: u32 = RING_PAGES * 4096;

pub struct AmdKfd {
    kfd: Kfd,
    /// The single compute queue (ring GPU VA, queue id, doorbell offset).
    ring_va: u64,
    queue_id: u32,
    doorbell_offset: u64,
    /// Process aperture base for doorbell writes (GET_PROCESS_APERTURES
    /// not yet encoded — 0 until then; doorbell returns Unsupported).
    aperture_base: u64,
    programs: HashMap<u64, CompiledProgram>,
    next_program: u64,
}

impl AmdKfd {
    /// Open KFD on `gpu_id`, binding to the DRM render node fd.
    pub fn open(gpu_id: u32, drm_fd: RawFd) -> Result<Self> {
        let kfd = Kfd::open(gpu_id, drm_fd)?;
        Ok(Self {
            kfd,
            ring_va: 0,
            queue_id: 0,
            doorbell_offset: 0,
            aperture_base: 0,
            programs: HashMap::new(),
            next_program: 1,
        })
    }

    /// Set up the compute queue (call once after open).
    pub fn setup_queue(&mut self) -> Result<()> {
        // Ring allocation: data+counters in one page-aligned GPU alloc,
        // mapped for CPU access (the ring must be CPU-writable).
        let ring = self.kfd.alloc_memory(0, RING_SIZE as u64)?;
        self.kfd.map_memory(ring.0)?;
        // XREF: CPU mapping of the KFD allocation (mmap_offset protocol —
        // fixed at first run; KFD mmap uses the alloc's mmap_offset).
        let ring_cpu = self.map_kfd(ring.0, ring.1, RING_SIZE as u64)?;
        let write_ptr_cpu =
            unsafe { ring_cpu.add(RING_SIZE as usize - 8) } as *mut u32; // XREF: pointer-counter placement
        let (queue_id, doorbell_offset) = self.kfd.create_queue(
            ring.1,
            RING_SIZE,
            ring.1 + (RING_SIZE as u64 - 8), // write ptr GPU VA (XREF placement)
            ring.1 + (RING_SIZE as u64 - 4), // read ptr GPU VA
            ring.1 + (RING_SIZE as u64 - 16), // EOP buffer (XREF minimum)
        )?;
        self.ring_va = ring.1;
        self.queue_id = queue_id;
        self.doorbell_offset = doorbell_offset;
        Ok(())
    }

    // SAFETY-contract helper: CPU-map a KFD allocation (mmap with
    // mmap_offset). XREF: exact mmap protocol at first run.
    fn map_kfd(&self, _handle: u64, _va: u64, _size: u64) -> Result<*mut u8> {
        Err(VendorError::Unsupported(
            "KFD allocation CPU mmap — XREF mmap_offset protocol at first hardware run",
        ))
    }
}

impl VendorDevice for AmdKfd {
    fn vendor(&self) -> VendorKind {
        VendorKind::Amd
    }

    fn device_name(&self) -> String {
        format!("amd-kfd gpu {}", self.kfd.gpu_id)
    }

    fn alloc_gpu(&mut self, size: u64) -> Result<GpuMem> {
        let (handle, va) = self.kfd.alloc_memory(0, size)?;
        self.kfd.map_memory(handle)?;
        Ok(GpuMem { handle, gpu_va: va, size, cpu_ptr: None })
    }

    fn free_gpu(&mut self, mem: &GpuMem) -> Result<()> {
        self.kfd.free_memory(mem.handle)
    }

    fn map_cpu(&mut self, _mem: &mut GpuMem) -> Result<()> {
        Err(VendorError::Unsupported("KFD CPU map — XREF at first run"))
    }

    fn unmap_cpu(&mut self, _mem: &mut GpuMem) -> Result<()> {
        Err(VendorError::Unsupported("KFD CPU unmap — XREF at first run"))
    }

    fn upload(&mut self, mem: &mut GpuMem, data: &[u8]) -> Result<()> {
        // Via the CPU mapping once map_cpu is wired; DMA copy via SDMA
        // queue is the alternative (XREF).
        match mem.cpu_ptr {
            Some(p) if !data.is_empty() => {
                // SAFETY: caller contract — mapping valid for mem.size.
                unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len()) };
                Ok(())
            }
            _ => Err(VendorError::Unsupported("upload — map the allocation first")),
        }
    }

    fn download(&mut self, mem: &GpuMem, dst: &mut [u8]) -> Result<()> {
        match mem.cpu_ptr {
            Some(p) if !dst.is_empty() => {
                // SAFETY: caller contract — mapping valid for mem.size.
                unsafe { std::ptr::copy_nonoverlapping(p, dst.as_mut_ptr(), dst.len()) };
                Ok(())
            }
            _ => Err(VendorError::Unsupported("download — map the allocation first")),
        }
    }

    fn load_program(&mut self, prog: &CompiledProgram) -> Result<u64> {
        let id = self.next_program;
        self.next_program += 1;
        self.programs.insert(id, prog.clone());
        // Code-object creation via the ACO seam (compiler.rs).
        compiler::load_code_object(&prog.isa)?;
        Ok(id)
    }

    fn submit_compute(&mut self, _program: u64, _args: &DispatchArgs) -> Result<Submission> {
        // Full path: build KernelDispatchPacket (hsa.rs) -> push to ring
        // -> publish write pointer -> ring doorbell. Blocked on the
        // aperture-base encoding (GET_PROCESS_APERTURES) and the CPU
        // ring mapping — both XREF'd at first hardware run.
        Err(VendorError::Unsupported(
            "HSA ring submit — seam complete in hsa.rs/kfd.rs; pending aperture base + ring mmap (XREF first run)",
        ))
    }

    fn wait(&mut self, _sub: &Submission, _timeout: Duration) -> Result<()> {
        Err(VendorError::Unsupported("completion-signal wait — pending first-run wiring"))
    }
}

/// Wait helper for the completion-signal word (used once wait is wired):
/// poll the u32 at the signal GPU VA's CPU mapping until it equals the
/// packet's completion value, or timeout.
pub fn wait_signal(cpu_ptr: *const u32, want: u32, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        // SAFETY: caller contract — cpu_ptr valid and GPU-written.
        let v = unsafe { std::ptr::read_volatile(cpu_ptr) };
        if v == want {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(VendorError::Timeout);
        }
        std::thread::sleep(Duration::from_micros(50));
    }
}