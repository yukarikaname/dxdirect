//! AMD shader-compiler chain integration (seam).
//!
//! Chain: DXIL --(dxil-spirv)--> SPIR-V --(Mesa NIR + spirv_to_nir)-->
//! NIR --(ACO)--> AMDGPU ISA (GFX12+/GFX10+ ELF).
//!
//! The tooling exists and is pinned in the reference tree:
//!   - dxil-spirv: reference/native-dx12-linux builds it against system
//!     LLVM (M1L lift: "dxil-spirv against system llvm-21"); the C API
//!     (dxil_spirv_c.h) is what backends/intel/backend.c consumes today.
//!   - ACO: Mesa's AMDGPU compiler (mesa source is a pinned dependency
//!     of the NDX12 build — deps["mesa_rtx"]; the same Mesa tree
//!     provides NIR, spirv_to_nir and ACO).
//!
//! This module is the dxdirect-side seam: it defines the invocation
//! contract and the binary loader. The actual subprocess/toolchain
//! driver is written against the pinned Mesa build recipe in
//! reference/native-dx12-linux (build.py `amd()` target shows the
//! compile+link pattern against mesa_rtx deps).
//!
//! NOT YET RUN: no AMD hardware and no built ACO toolchain on hand;
//! the verification plan (README) lists the exact first-run steps.

use super::super::vendor::{CompiledProgram, Result, VendorError};

/// Invoke the DXIL -> SPIR-V -> NIR -> ACO chain for one compute shader.
///
/// `dxil` = the DXIL blob (D3D12 compute PSO source); `gfx` = target
/// (e.g. "gfx1201" for RDNA4, "gfx1030" for RDNA2). Returns the compiled
/// ISA blob (ACO's ELF/code-object format).
///
/// XREF-TOOLCHAIN: exact CLI/env of the pinned Mesa ACO tools is fixed
/// at first hardware bring-up against the reference build tree.
pub fn compile_compute(dxil: &[u8], gfx: &str, entry: &str) -> Result<CompiledProgram> {
    let _ = (dxil, gfx, entry);
    Err(VendorError::Unsupported(
        "ACO toolchain invocation — seam defined, first-run pending hardware + pinned Mesa build (see module docs)",
    ))
}

/// Load a compiled ACO blob onto the device (code object creation).
/// XREF: KFD/ROCm code-object model (kernel_object table) at first run.
pub fn load_code_object(_isa: &[u8]) -> Result<u64> {
    Err(VendorError::Unsupported("code object creation — XREF ROCm code-object model at first run"))
}