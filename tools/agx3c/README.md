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
- **`--env vulkan` is the integration target and is WIP**: simple SSBO
  compute shaders get through `spirv_to_nir` + system-value + temp lowering
  but stall at the SSBO descriptor deref chain
  (`load_vulkan_descriptor` + `deref_cast/struct/array`). Lowering those
  requires the fork's `hk_nir_lower_descriptors`
  (`src/aurora/vulkan/hk_nir_lower_descriptors.c`, ~4100 lines, coupled to
  the Vulkan device/descriptor-set layout). Porting/extracting that is the
  M2.5 ICD integration step; dxdirect's ICD will own the descriptor-set
  layout, so the lowering will be adapted to dxdirect's binding model
  rather than copied verbatim.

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