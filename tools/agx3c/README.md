# agx3c — dxdirect's SPIR-V → AGX machine-code shim (WIP)

Compiles a SPIR-V shader to raw Apple GPU (AGX) machine code for a chosen
target chip, linking the MIT-licensed Mesa NIR/SPIR-V frontend and the
aurora-silicon/mesa **aurora-wip** fork's AGX3 compiler
(`ref-repos/mesa`, branch `aurora-wip`; see THIRD_PARTY.md for provenance).

This is the shader-compile backbone dxdirect's Vulkan ICD (M2.5) will use
for Minecraft-class SPIR-V: `VkShaderModule` SPIR-V → NIR → AGX3d machine
code → program blob → direct AGX submission.

## Status (2026-12-29)

- **Builds and links** against the aurora-wip toolchain on macOS
  (`./build.sh`; needs a configured Mesa tree — see build.sh header).
- **Compute via the OpenCL environment is already proven** — but through
  the fork's own `asahi_clc` (which handles its libagx precomp machinery);
  use that tool today for OpenCL-environment SPIR-V. `agx3c --env opencl`
  here does not yet replicate the precomp variant expansion.
- **`--env vulkan` compute WORKS (2026-12-29)**: glslang Vulkan SPIR-V
  (std430 SSBOs) -> `spirv_to_nir` -> dxdirect lowering (system values,
  base-id folding, SSBO deref fold to `load_global`/`store_global`,
  descriptor handles -> `load_preamble` uniform-word table) -> AGX3d
  machine code. Verified: the 50-byte g18g output for a float-add compute
  kernel decodes clean under the AGX3d tables (6 instructions, 0 unknown,
  ends in `end`) and is structurally isomorphic to the fork's Apple-compiler
  oracle for the same algorithm (same 6/16/10/8/8/2 instruction framing,
  same `0x21` prologue / `0xe5` fadd / `0x09` stdev opcodes at the same
  offsets).
- **Build-critical lesson**: the shim MUST compile with Mesa's exact `-D`
  set (extracted from build.ninja by build.sh). `-DHAVE_FUNC_ATTRIBUTE_PACKED`
  packs `nir_instr_type` to 1 byte and changes `sizeof(nir_instr)` (32 vs
  40) — i.e. every NIR field offset. Without it the shim reads garbage
  intrinsic IDs from library-built NIR.
- Descriptor ABI v1: each descriptor = one u64 GPU VA in the shader's
  preamble/uniform word table at halfword offset `binding * 4`
  (`reserved_preamble = 256` halfwords = 64 slots). The dispatch layer
  fills those words with buffer VAs (Apple unified memory) before submit —
  the same mechanism the captured G18G batch kernel uses for its
  per-dispatch parameter table.
- Not yet modeled (fail-closed): UBO/texture/image paths, nested
  struct/array derefs, multiple descriptor sets (binding-only slots).

## What is proven elsewhere (see backends/agx/NOTES-macos27-G18.md)

- The fork's `asahi_clc` compiles SPIR-V kernels to **G18G AGX3d machine
  code on macOS** for all 8 targets (g13g…g18g); the g18g output decodes
  clean under the AGX3d tables (0 unknown opcodes, ends in `end`).
- Their corpus harness passes on macOS: 136 G18G + 136 G17G Apple-compiler
  witness texts decode with no unknown opcodes.

## Usage (once a path is complete)

```sh
./build.sh
./agx3c --env vulkan --target g18g --stage compute -o out.bin --meta out.json module.spv
```

## License

MIT (dxdirect), Copyright (c) 2026 Yukari Kaname. Links MIT-licensed Mesa
and aurora-silicon/mesa code; no GPL code involved.