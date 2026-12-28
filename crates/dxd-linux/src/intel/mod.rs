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
        // GEM_CREATE_EXT with NEEDS_CPU_ACCESS: the object is CPU-mapped
        // for upload/download (the dxdirect execution model).
        let (handle, alloc_size) = self.drm.gem_create_ext_cpu(size)?;
        // GPU VA model on Intel: objects live in the GTT/PPGTT — the
        // "GPU VA" for execbuffer relocations is the object handle +
        // offset model; gpu_va stays 0.
        Ok(GpuMem {
            handle: handle as u64,
            gpu_va: 0,
            size: alloc_size,
            cpu_ptr: None,
        })
    }

    fn free_gpu(&mut self, mem: &GpuMem) -> Result<()> {
        if let Some(ptr) = mem.cpu_ptr {
            self.drm.gem_unmap(ptr, mem.size)?;
        }
        let handle = u32::try_from(mem.handle)
            .map_err(|_| VendorError::Internal("GEM handle out of range"))?;
        self.drm.gem_close(handle)
    }

    fn map_cpu(&mut self, mem: &mut GpuMem) -> Result<()> {
        if mem.cpu_ptr.is_some() {
            return Ok(());
        }
        let handle = u32::try_from(mem.handle)
            .map_err(|_| VendorError::Internal("GEM handle out of range"))?;
        mem.cpu_ptr = Some(self.drm.gem_mmap(handle, mem.size)?);
        Ok(())
    }

    fn unmap_cpu(&mut self, mem: &mut GpuMem) -> Result<()> {
        if let Some(ptr) = mem.cpu_ptr {
            self.drm.gem_unmap(ptr, mem.size)?;
            mem.cpu_ptr = None;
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
        Ok(id)
    }

    fn submit_compute(&mut self, _program: u64, _args: &DispatchArgs) -> Result<Submission> {
        // Full path: compile CS state (seam) -> build batch (CS state +
        // MI dispatch + semaphore signal, XREF-CB) -> GEM_EXECBUFFER2.
        // The ioctls are encoded in drm.rs; the batch builder is the
        // documented first-run task.
        Err(VendorError::Unsupported(
            "execbuffer compute batch — GEM/execbuffer/syncobj ioctls wired; MI batch builder pending first-run (XREF-CB)",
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