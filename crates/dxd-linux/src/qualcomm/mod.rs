//! Qualcomm vendor module: upstream MSM DRM (/dev/dri/renderD*, freedreno
//! / Turnip kernel ABI).
//!
//! Execution model (structurally implemented, hardware-unverified):
//!   alloc  -> GEM_NEW(MSM_BO_WC | MSM_BO_NO_SHARE) -> VM_BIND MAP at an
//!             IOVA from [MSM_PARAM_VA_START, +MSM_PARAM_VA_SIZE) ->
//!             wait bind fence_fd -> GEM_INFO GET_OFFSET -> mmap
//!   submit -> GEM_SUBMIT with one MSM_SUBMIT_CMD_BUF whose `iova` is the
//!             GPU VA of an Adreno command stream (no BO table in
//!             VM_BIND mode)
//!   wait   -> WAIT_FENCE with an absolute CLOCK_MONOTONIC deadline
//!
//! Android vendor kernels usually ship KGSL instead of MSM DRM; that path
//! lives in `dxd-android` (`kgsl`). The Adreno ISA (ir3) compiler and the
//! a6xx+ command stream builder are the first-run task shared by both.

pub mod msm;

use super::vendor::{
    CompiledProgram, DispatchArgs, GpuMem, Result, Submission, VendorDevice, VendorError,
    VendorKind,
};
use msm::MsmDrm;
use std::collections::HashMap;
use std::time::Duration;

pub struct MsmDrmDev {
    drm: MsmDrm,
    programs: HashMap<u64, CompiledProgram>,
    next_program: u64,
}

impl MsmDrmDev {
    /// Open an MSM DRM render node (e.g. /dev/dri/renderD128).
    pub fn open(render_node: &str) -> Result<Self> {
        Ok(Self {
            drm: MsmDrm::open(render_node)?,
            programs: HashMap::new(),
            next_program: 1,
        })
    }

    /// Submit one raw Adreno command stream at its GPU IOVA.
    pub fn submit_ib(&mut self, ib_gpu_va: u64, ib_len: usize) -> Result<Submission> {
        let fence = self.drm.submit_ib(ib_gpu_va, ib_len)?;
        Ok(Submission { id: fence as u64 })
    }
}

impl VendorDevice for MsmDrmDev {
    fn vendor(&self) -> VendorKind {
        VendorKind::Qualcomm
    }

    fn device_name(&self) -> String {
        format!(
            "msm-drm {} chip 0x{:x} gpu 0x{:x}",
            self.drm.driver, self.drm.chip_id, self.drm.gpu_id
        )
    }

    fn alloc_gpu(&mut self, size: u64) -> Result<GpuMem> {
        let (handle, iova, alloc_size, cpu_ptr) = self.drm.alloc_bo(size)?;
        Ok(GpuMem {
            handle: handle as u64,
            gpu_va: iova,
            size: alloc_size,
            cpu_ptr: Some(cpu_ptr),
        })
    }

    fn free_gpu(&mut self, mem: &GpuMem) -> Result<()> {
        let handle = u32::try_from(mem.handle)
            .map_err(|_| VendorError::Internal("MSM GEM handle out of range"))?;
        self.drm.free_bo(handle, mem.gpu_va, mem.size, mem.cpu_ptr)
    }

    fn map_cpu(&mut self, mem: &mut GpuMem) -> Result<()> {
        if mem.cpu_ptr.is_some() {
            return Ok(());
        }
        let handle = u32::try_from(mem.handle)
            .map_err(|_| VendorError::Internal("MSM GEM handle out of range"))?;
        mem.cpu_ptr = Some(self.drm.map_bo(handle, mem.size)?);
        Ok(())
    }

    fn unmap_cpu(&mut self, mem: &mut GpuMem) -> Result<()> {
        if let Some(ptr) = mem.cpu_ptr.take() {
            // SAFETY: ptr was mapped by map_bo/alloc_bo for mem.size bytes.
            if unsafe { libc::munmap(ptr as *mut libc::c_void, mem.size as usize) } != 0 {
                return Err(VendorError::Hardware(
                    "MSM GEM munmap",
                    std::io::Error::last_os_error().raw_os_error().unwrap_or(0),
                ));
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
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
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
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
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
        // Full path: ir3-compile the shader (seam) -> build an a6xx+ CP
        // command stream (CP_SET_DRAW_STATE / SP_CS_* + CP_EXEC_CS) in a
        // GPU BO -> GEM_SUBMIT (VM_BIND iova path, wired in msm.rs).
        // The stream builder is the documented first-run task.
        Err(VendorError::Unsupported(
            "Adreno CP command-stream builder — MSM DRM ioctls wired; a6xx stream + ir3 compiler pending first-run (XREF-A6XX)",
        ))
    }

    fn wait(&mut self, sub: &Submission, timeout: Duration) -> Result<()> {
        let fence =
            u32::try_from(sub.id).map_err(|_| VendorError::Internal("MSM fence out of range"))?;
        self.drm.wait_fence(fence, timeout)
    }
}
