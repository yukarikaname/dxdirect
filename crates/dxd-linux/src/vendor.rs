//! Common vendor-execution surface for the Linux D3D12 backend.
//!
//! The layering (ARCHITECTURE.md): dxdirect's core speaks a Backend trait;
//! a Linux backend sits between the core and the VENDORS' kernel interfaces
//! (AMD KFD, Intel DRM/GEM, NVIDIA RM/UVM). This module defines the small
//! vendor-agnostic operations every kernel interface must expose, so the
//! core-facing glue never learns vendor specifics.
//!
//! Status: kernel-interface code is written from the uapi headers vendored
//! in reference/uapi/ (kfd_ioctl.h, i915_drm.h, amdgpu_drm.h, xe_drm.h,
//! drm.h). NO device verification has run yet — no AMD/Intel hardware on
//! hand (owner directive 2026-12-27: implement code now, verify when cards
//! are borrowed). Every unverified constant carries an XREF comment.

use std::time::Duration;

/// Vendor identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VendorKind {
    Amd,
    Intel,
    Nvidia,
    /// Qualcomm Adreno through the upstream MSM DRM kernel interface
    /// (Linux desktop / aarch64 Linux with CONFIG_DRM_MSM).
    Qualcomm,
    /// Qualcomm Adreno through KGSL (/dev/kgsl-3d0, Android vendor kernels).
    Adreno,
    /// ARM Mali through kbase (/dev/mali0).
    Mali,
    /// PowerVR through mainline drm/imagination.
    PowerVr,
}

impl VendorKind {
    pub fn name(self) -> &'static str {
        match self {
            VendorKind::Amd => "amd",
            VendorKind::Intel => "intel",
            VendorKind::Nvidia => "nvidia",
            VendorKind::Qualcomm => "qualcomm",
            VendorKind::Adreno => "adreno",
            VendorKind::Mali => "mali",
            VendorKind::PowerVr => "powervr",
        }
    }
}

/// Errors from any vendor layer.
#[derive(Debug)]
pub enum VendorError {
    /// ioctl/open failed (errno).
    Io(&'static str, i32),
    /// The vendor path cannot do this yet (documented seam).
    Unsupported(&'static str),
    /// The device rejected it (kernel-side error code).
    Hardware(&'static str, i32),
    /// A wait timed out.
    Timeout,
    /// Internal invariant / layout assumption broken.
    Internal(&'static str),
    /// The caller passed invalid arguments (no kernel call made).
    InvalidArgument(&'static str),
}

impl std::fmt::Display for VendorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VendorError::Io(w, e) => write!(f, "{w}: errno {e}"),
            VendorError::Unsupported(w) => write!(f, "unsupported: {w}"),
            VendorError::Hardware(w, e) => write!(f, "{w}: kernel error {e}"),
            VendorError::Timeout => write!(f, "timeout"),
            VendorError::Internal(w) => write!(f, "internal: {w}"),
            VendorError::InvalidArgument(w) => write!(f, "invalid argument: {w}"),
        }
    }
}

impl std::error::Error for VendorError {}

pub type Result<T> = std::result::Result<T, VendorError>;

/// One GPU allocation (vendor handle + GPU VA + optional CPU view).
#[derive(Debug)]
pub struct GpuMem {
    /// Vendor handle (KFD memory handle / GEM handle / RM client mem).
    pub handle: u64,
    /// GPU virtual address (KFD va_addr / i915 offset within GTT / RM VA).
    pub gpu_va: u64,
    pub size: u64,
    /// CPU-visible pointer when mapped (None for GPU-only allocations).
    pub cpu_ptr: Option<*mut u8>,
}

// All fields are Copy (a raw pointer included — it identifies the same
// mapping, never transfers ownership), so GpuMem is Copy+Clone.
impl Clone for GpuMem {
    fn clone(&self) -> Self {
        *self
    }
}
impl Copy for GpuMem {}

// SAFETY: `cpu_ptr` is just an address into a vendor mapping; moving a
// GpuMem across threads only moves the address, never dereferences it.
// Owners synchronise access to the mapping (LinuxBackend keeps every
// allocation behind its state mutex).
unsafe impl Send for GpuMem {}

/// A compiled compute program (vendor ISA blob + entry metadata).
///
/// The compiler chains live in each vendor's `compiler` module:
/// DXIL -> SPIR-V (dxil-spirv) -> vendor NIR pass -> vendor ISA
/// (ACO for AMD, brw/CS for Intel). The blob format is vendor-native.
#[derive(Debug, Clone)]
pub struct CompiledProgram {
    pub vendor: VendorKind,
    /// Vendor ISA binary (ACO ELF/ISA for AMD; brw CS blob for Intel;
    /// NAK-compiled code for the NVIDIA M1L path).
    pub isa: Vec<u8>,
    /// Entry-point name (e.g. "main").
    pub entry: String,
    /// Compiler metadata the submission path needs (workgroup limits etc.).
    pub meta: std::collections::HashMap<String, u64>,
}

/// One compute dispatch request.
#[derive(Debug, Clone, Default)]
pub struct DispatchArgs {
    /// Grid size in workgroups (x, y, z).
    pub grid: [u32; 3],
    /// Workgroup size in threads (x, y, z).
    pub workgroup: [u32; 3],
    /// Kernel arguments blob (vendor kernarg layout).
    pub kernargs: Vec<u8>,
    /// Buffers the kernel reads/writes, in GPU-VA order (kernargs must
    /// reference these by GPU VA — vendor kernarg packing rules differ).
    pub buffers: Vec<GpuMem>,
    /// Optional completion marker location (vendor-specific; AMD: the
    /// HSA completion signal word; Intel: a syncobj timeline point).
    pub completion: Option<GpuMem>,
}

/// A submitted dispatch (vendor wait handle: KFD queue doorbell id,
/// Intel syncobj handle, NVIDIA channel/RM notification).
#[derive(Debug, Clone, Copy)]
pub struct Submission {
    pub id: u64,
}

/// The vendor-agnostic execution surface. Implemented by:
///   amd::AmdKfd      (/dev/kfd + HSA packets, ACO programs)
///   intel::IntelDrm  (/dev/dri/renderD* + GEM/execbuffer, brw CS programs)
///   nvidia::NvidiaM1l(RM/UVM — execution bridged via the proven M1L
///                     runtime; knowledge encoded in nvidia::m1l)
pub trait VendorDevice: Send {
    fn vendor(&self) -> VendorKind;

    /// Human-readable device name (for logs/evidence).
    fn device_name(&self) -> String;

    /// Allocate GPU-visible memory of `size` bytes (page-aligned inside).
    fn alloc_gpu(&mut self, size: u64) -> Result<GpuMem>;

    /// Free an allocation.
    fn free_gpu(&mut self, mem: &GpuMem) -> Result<()>;

    /// Map an allocation for CPU access (upload/download paths).
    fn map_cpu(&mut self, mem: &mut GpuMem) -> Result<()>;

    /// Unmap a CPU mapping.
    fn unmap_cpu(&mut self, mem: &mut GpuMem) -> Result<()>;

    /// Upload `data` into an allocation (CPU path or DMA, vendor's choice).
    fn upload(&mut self, mem: &mut GpuMem, data: &[u8]) -> Result<()>;

    /// Download an allocation's current contents.
    fn download(&mut self, mem: &GpuMem, dst: &mut [u8]) -> Result<()>;

    /// Load a compiled program onto the device (returns a device-side
    /// program handle packed into `Submission.id`-adjacent state; AMD:
    /// code object + kernel object table entry).
    fn load_program(&mut self, prog: &CompiledProgram) -> Result<u64>;

    /// Submit one compute dispatch. Non-blocking.
    fn submit_compute(&mut self, program: u64, args: &DispatchArgs) -> Result<Submission>;

    /// Wait for a submission to complete.
    fn wait(&mut self, sub: &Submission, timeout: Duration) -> Result<()>;
}

/// Page-size helper (all vendor interfaces are page-granular).
pub fn page_align_up(n: u64) -> u64 {
    (n + 4095) & !4095
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_align() {
        assert_eq!(page_align_up(0), 0);
        assert_eq!(page_align_up(1), 4096);
        assert_eq!(page_align_up(4096), 4096);
        assert_eq!(page_align_up(4097), 8192);
    }
}
