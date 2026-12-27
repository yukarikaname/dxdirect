//! Intel vendor module: DRM/GEM (/dev/dri/renderD*) + brw CS seam.
//!
//! Execution model (structurally implemented, hardware-unverified):
//!   alloc  -> DRM_IOCTL_I915_GEM_CREATE (+ mmap at first run)
//!   program-> brw CS-state blob (compiler seam, Mesa nir_to_brw)
//!   dispatch-> GEM_EXECBUFFER2 with a batch carrying the CS state +
//!             MI compute-dispatch commands (XREF-CB encodings at first
//!             run) + a syncobj timeline signal
//!   wait   -> DRM_IOCTL_SYNCOBJ_WAIT (timeline where supported)

pub mod compiler;
pub mod drm;

use super::vendor::{
    CompiledProgram, DispatchArgs, GpuMem, Result, Submission, VendorDevice, VendorError, VendorKind,
};
use drm::IntelDrm;
use std::collections::HashMap;
use std::time::Duration;

pub struct IntelDrmDev {
    drm: IntelDrm,
    programs: HashMap<u64, CompiledProgram>,
    next_program: u64,
    /// Syncobj used as the completion marker for the last submission.
    last_syncobj: u32,
}

impl IntelDrmDev {
    /// Open a render node (e.g. /dev/dri/renderD128).
    pub fn open(render_node: &str) -> Result<Self> {
        Ok(Self {
            drm: IntelDrm::open(render_node)?,
            programs: HashMap::new(),
            next_program: 1,
            last_syncobj: 0,
        })
    }
}

impl VendorDevice for IntelDrmDev {
    fn vendor(&self) -> VendorKind {
        VendorKind::Intel
    }

    fn device_name(&self) -> String {
        format!("intel-drm {}", self.drm.driver)
    }

    fn alloc_gpu(&mut self, size: u64) -> Result<GpuMem> {
        let handle = self.drm.gem_create(size)?;
        // GPU VA model on Intel: objects live in the GTT/PPGTT — the
        // "GPU VA" for execbuffer relocations is the object handle +
        // offset model; cpu_ptr stays None until gem_mmap is wired
        // (XREF at first run).
        Ok(GpuMem { handle: handle as u64, gpu_va: 0, size, cpu_ptr: None })
    }

    fn free_gpu(&mut self, mem: &GpuMem) -> Result<()> {
        // DRM_IOCTL_I915_GEM_CLOSE (nr 0x0a under DRM_COMMAND_BASE) —
        // trivial; left to the first-run wiring pass alongside mmap.
        let _ = mem;
        Err(VendorError::Unsupported("GEM_CLOSE — first-run wiring"))
    }

    fn map_cpu(&mut self, _mem: &mut GpuMem) -> Result<()> {
        Err(VendorError::Unsupported("GEM mmap — XREF i915_gem_create_ext/xe at first run"))
    }

    fn unmap_cpu(&mut self, _mem: &mut GpuMem) -> Result<()> {
        Err(VendorError::Unsupported("GEM munmap — first run"))
    }

    fn upload(&mut self, _mem: &mut GpuMem, _data: &[u8]) -> Result<()> {
        Err(VendorError::Unsupported("upload — pending GEM mmap"))
    }

    fn download(&mut self, _mem: &GpuMem, _dst: &mut [u8]) -> Result<()> {
        Err(VendorError::Unsupported("download — pending GEM mmap"))
    }

    fn load_program(&mut self, prog: &CompiledProgram) -> Result<u64> {
        let id = self.next_program;
        self.next_program += 1;
        self.programs.insert(id, prog.clone());
        Ok(id)
    }

    fn submit_compute(&mut self, _program: u64, _args: &DispatchArgs) -> Result<Submission> {
        // Full path: compile CS state (seam) -> build batch (CS state +
        // MI dispatch + semaphore signal, XREF-CB) -> GEM_EXECBUFFER2.
        // The ioctls are encoded in drm.rs; the batch builder is the
        // documented first-run task.
        Err(VendorError::Unsupported(
            "execbuffer compute batch — drm.rs ioctls encoded; batch builder pending first-run (XREF-CB)",
        ))
    }

    fn wait(&mut self, sub: &Submission, timeout: Duration) -> Result<()> {
        let timeout_nsec = if timeout.as_nanos() > i64::MAX as u128 {
            -1
        } else {
            timeout.as_nanos() as i64
        };
        self.drm.syncobj_wait(sub.id as u32, timeout_nsec)
    }
}