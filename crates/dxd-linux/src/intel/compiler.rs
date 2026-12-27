//! Intel shader-compiler chain integration (seam).
//!
//! Chain: DXIL --(dxil-spirv)--> SPIR-V --(Mesa NIR + spirv_to_nir)-->
//! NIR --(brw / vec4)--> Intel compute-shader state (CS blob).
//!
//! Reference pattern: reference/native-dx12-linux backends/intel/backend.c
//! drives exactly this chain through Mesa's Gallium (pipe-loader +
//! nir_spirv + pipe_context) — dxdirect consumes Mesa's compiled CS
//! state directly instead of linking Gallium (one less layer, matching
//! the dxdirect execution discipline).
//!
//! XREF-TOOLCHAIN: the brw CS-state emission entry point (Mesa's
//! `brw_cs` / nir_to_brw compute path) is fixed at first hardware run
//! against the pinned Mesa tree; the dxil-spirv C API (dxil_spirv_c.h)
//! is already used by the reference backend.
//!
//! NOT YET RUN: no Intel GPU on hand; verification plan in README.

use super::super::vendor::{CompiledProgram, Result, VendorError};

/// Invoke DXIL -> SPIR-V -> NIR -> brw CS-state for one compute shader.
pub fn compile_compute(dxil: &[u8], gpu_gen: &str, entry: &str) -> Result<CompiledProgram> {
    let _ = (dxil, gpu_gen, entry);
    Err(VendorError::Unsupported(
        "brw CS-state emission — seam defined, first-run pending hardware + pinned Mesa build (see module docs)",
    ))
}