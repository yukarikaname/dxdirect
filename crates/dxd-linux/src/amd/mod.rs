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

/// Ring geometry (power-of-two pages; KFD_MIN_QUEUE_RING_SIZE is 1024 B,
/// so 16 KiB satisfies the documented minimum).
const RING_PAGES: u32 = 4;
const RING_SIZE: u32 = RING_PAGES * 4096;
/// Completion-signal allocation: one page holding the u32 the GPU writes
/// when a flight retires (XREF-KFD-SIGNAL: the exact write mechanism —
/// packet completion_signal semantics — is confirmed at first hardware
/// run; the slot location and poll/wait spine are structural).
const SIGNAL_SIZE: u64 = 4096;

pub struct AmdKfd {
    kfd: Kfd,
    /// The single compute queue (ring GPU VA, queue id, doorbell offset).
    ring_va: u64,
    queue_id: u32,
    doorbell_offset: u64,
    /// CPU mapping of the ring (write packets + write-pointer counter).
    ring_cpu: Option<*mut u8>,
    /// Completion-signal allocation (handle, GPU VA, CPU mapping).
    signal_handle: u64,
    signal_va: u64,
    signal_cpu: Option<*mut u8>,
    programs: HashMap<u64, CompiledProgram>,
    next_program: u64,
    next_submission: u64,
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
            ring_cpu: None,
            signal_handle: 0,
            signal_va: 0,
            signal_cpu: None,
            programs: HashMap::new(),
            next_program: 1,
            next_submission: 1,
        })
    }

    /// Set up the compute queue + completion-signal slot (call once after
    /// open).
    pub fn setup_queue(&mut self) -> Result<()> {
        // Ring allocation: data+counters in one page-aligned GPU alloc,
        // mapped for CPU access (the ring must be CPU-writable).
        let ring = self.kfd.alloc_memory(0, RING_SIZE as u64)?;
        self.kfd.map_memory(ring.0)?;
        let ring_cpu = self.kfd.mmap_mem(ring.0, ring.1, RING_SIZE as u64)?;
        self.ring_cpu = Some(ring_cpu);
        let (queue_id, doorbell_offset) = self.kfd.create_queue(
            ring.1,
            RING_SIZE,
            ring.1 + (RING_SIZE as u64 - 8), // write ptr GPU VA (XREF: pointer-counter placement)
            ring.1 + (RING_SIZE as u64 - 4), // read ptr GPU VA
            ring.1 + (RING_SIZE as u64 - 16), // EOP buffer (XREF minimum)
        )?;
        self.ring_va = ring.1;
        self.queue_id = queue_id;
        self.doorbell_offset = doorbell_offset;

        // Completion-signal slot: one page, CPU-mapped for the poll.
        let signal = self.kfd.alloc_memory(0, SIGNAL_SIZE)?;
        self.kfd.map_memory(signal.0)?;
        let signal_cpu = self.kfd.mmap_mem(signal.0, signal.1, SIGNAL_SIZE)?;
        self.signal_handle = signal.0;
        self.signal_va = signal.1;
        self.signal_cpu = Some(signal_cpu);
        Ok(())
    }

    /// The queue's AID (XREF-KFD-DOORBELL: AID = queue_type<<24 |
    /// queue_id for compute queues — confirmed at first hardware run).
    fn aid(&self) -> u32 {
        (kfd::KFD_QUEUE_TYPE_COMPUTE << 24) | self.queue_id
    }

    /// Push one HSA kernel-dispatch flight on the compute queue: packet
    /// into the ring, write-pointer publish, doorbell ring.
    ///
    /// `kernel_object_va` = GPU VA of the loaded code object entry;
    /// `kernarg_va` = GPU VA of the kernarg blob. Returns the submission
    /// whose id doubles as the expected completion value for
    /// [`Self::wait_submission`] (XREF-KFD-SIGNAL: the value the GPU
    /// writes to the signal slot is kernel-internal; the poll spine
    /// accepts any nonzero write until first-run confirmation).
    pub fn submit_dispatch(
        &mut self,
        kernel_object_va: u64,
        kernarg_va: u64,
        grid: [u32; 3],
        workgroup: [u32; 3],
    ) -> Result<Submission> {
        let ring_cpu = self
            .ring_cpu
            .ok_or(VendorError::Internal("queue not set up"))?;
        let packet = hsa::KernelDispatchPacket::new(
            kernel_object_va,
            kernarg_va,
            grid,
            workgroup,
            0, // completion_signal index (XREF-KFD-SIGNAL)
        );
        let mut writer = unsafe {
            hsa::RingWriter::new(
                ring_cpu,
                RING_SIZE,
                ring_cpu.add(RING_SIZE as usize - 8) as *mut u32,
            )
        };
        writer.push(&packet);
        // SAFETY: the writer's pointers come from the persistent ring
        // mapping; publish + doorbell follow the KFD queue model.
        unsafe { writer.publish() };
        let apertures = self.kfd.apertures()?;
        self.kfd
            .ring_doorbell(apertures.gpuvm_base, self.doorbell_offset, self.aid())?;
        let id = self.next_submission;
        self.next_submission += 1;
        Ok(Submission { id })
    }

    /// Wait for the queue to retire the flight: sparse poll of the
    /// completion-signal slot (any nonzero write; XREF-KFD-SIGNAL).
    pub fn wait_submission(&self, timeout: Duration) -> Result<()> {
        let signal_cpu = self
            .signal_cpu
            .ok_or(VendorError::Internal("queue not set up"))?;
        // SAFETY: the signal page is mapped and GPU-written; the poll is
        // sparse (50 us sleep between reads), never a busy poll.
        let ptr = unsafe { signal_cpu as *const u32 };
        let deadline = Instant::now() + timeout;
        loop {
            let v = unsafe { std::ptr::read_volatile(ptr) };
            if v != 0 {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(VendorError::Timeout);
            }
            std::thread::sleep(Duration::from_micros(50));
        }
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
        if let Some(ptr) = mem.cpu_ptr {
            self.kfd.unmap_mem(ptr, mem.size)?;
        }
        self.kfd.free_memory(mem.handle)
    }

    fn map_cpu(&mut self, mem: &mut GpuMem) -> Result<()> {
        if mem.cpu_ptr.is_some() {
            return Ok(());
        }
        mem.cpu_ptr = Some(self.kfd.mmap_mem(mem.handle, mem.gpu_va, mem.size)?);
        Ok(())
    }

    fn unmap_cpu(&mut self, mem: &mut GpuMem) -> Result<()> {
        if let Some(ptr) = mem.cpu_ptr {
            self.kfd.unmap_mem(ptr, mem.size)?;
            mem.cpu_ptr = None;
        }
        Ok(())
    }

    fn upload(&mut self, mem: &mut GpuMem, data: &[u8]) -> Result<()> {
        // Via the CPU mapping; DMA copy via SDMA queue is the alternative
        // (XREF first run). Map temporarily when not already mapped.
        let already = mem.cpu_ptr.is_some();
        if !already {
            self.map_cpu(mem)?;
        }
        let p = mem.cpu_ptr.expect("mapped above");
        if data.len() > mem.size as usize {
            if !already {
                self.unmap_cpu(mem)?;
            }
            return Err(VendorError::InvalidArgument("upload larger than allocation"));
        }
        // SAFETY: the mapping covers mem.size >= data.len() bytes.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len()) };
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
        if dst.len() > mem.size as usize {
            if !already {
                self.unmap_cpu(&mut local)?;
            }
            return Err(VendorError::InvalidArgument("download larger than allocation"));
        }
        // SAFETY: the mapping covers mem.size >= dst.len() bytes.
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
        // Code-object creation via the ACO seam (compiler.rs); the
        // returned GPU VA lands in the program metadata for submit.
        compiler::load_code_object(&prog.isa)?;
        Ok(id)
    }

    fn submit_compute(&mut self, program: u64, args: &DispatchArgs) -> Result<Submission> {
        let prog = self
            .programs
            .get(&program)
            .ok_or(VendorError::Internal("unknown program handle"))?;
        // The code-object GPU VA comes from the ACO seam's load step;
        // until the toolchain runs, the submission spine stays gated.
        let kernel_object_va = prog
            .meta
            .get("kernel_object_va")
            .copied()
            .ok_or(VendorError::Unsupported(
                "code object not loaded — ACO toolchain seam pending (compiler.rs)",
            ))?;
        // Kernarg blob: the caller packs DispatchArgs.kernargs into a
        // GPU allocation whose VA it reports in meta ("kernarg_va");
        // packing rules are vendor-specific (XREF at first run).
        let kernarg_va = prog
            .meta
            .get("kernarg_va")
            .copied()
            .ok_or(VendorError::Unsupported(
                "kernarg GPU VA not published — pack DispatchArgs.kernargs into a GPU allocation first",
            ))?;
        let _ = &args.kernargs;
        self.submit_dispatch(kernel_object_va, kernarg_va, args.grid, args.workgroup)
    }

    fn wait(&mut self, _sub: &Submission, timeout: Duration) -> Result<()> {
        self.wait_submission(timeout)
    }
}

// SAFETY: `ring_cpu`/`signal_cpu` are addresses into mappings this device
// owns (KFD mmaps at the GPU VA); moving the device across threads only
// moves the addresses, never dereferences them. Owners synchronise access
// (LinuxBackend keeps every vendor device behind its state mutex), matching
// the GpuMem::cpu_ptr contract in vendor.rs.
unsafe impl Send for AmdKfd {}

impl Drop for AmdKfd {
    fn drop(&mut self) {
        // Best effort: destroy the queue first (it references the ring),
        // then close the mappings; the fd close frees the rest.
        if self.queue_id != 0 {
            let _ = self.kfd.destroy_queue(self.queue_id);
        }
        if let Some(ptr) = self.ring_cpu.take() {
            let _ = self.kfd.unmap_mem(ptr, RING_SIZE as u64);
        }
        if let Some(ptr) = self.signal_cpu.take() {
            let _ = self.kfd.unmap_mem(ptr, SIGNAL_SIZE);
        }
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