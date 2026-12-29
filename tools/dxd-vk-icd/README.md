# dxd-vk-icd — dxdirect's Vulkan ICD skeleton (M2.5 start)

A loadable Vulkan ICD (`libdxd_vk.dylib`) that makes the Khronos loader
enumerate the Apple AGX GPU **through dxdirect** — no Metal, no
Vulkan-runtime dependencies in the device path. Device detection is pure
IOKit (`AGXAccelerator` services, same discovery as `crates/dxd-agx`).

## Status (2026-12-29): LOADER ENUMERATION PROVEN

```sh
./build.sh
VK_ICD_FILENAMES=$PWD/build/dxdirect.json vulkaninfo --summary
```

reports:

```
GPU0:
	apiVersion         = 1.3.0
	driverVersion      = 1
	vendorID           = 0x106b        (Apple)
	deviceID           = 0x0018        (G18)
	deviceType         = PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU
	deviceName         = dxdirect G18G
```

## Honest, fail-closed skeleton

- one `VkPhysicalDevice` per detected AGXAccelerator service
- unified-memory heap (DEVICE_LOCAL + host visible/coherent/cached,
  conservative 4 GiB until the real allocator lands)
- ONE queue family, **COMPUTE only** — graphics stays hidden until the
  VS/UVS + graphics-program path is proven (then the family grows
  VK_QUEUE_GRAPHICS_BIT and the pipeline objects light up)
- every feature bit `VK_FALSE`; `vkCreateDevice` refuses enabled
  features; submission/pipeline entry points are absent from the
  dispatch table (the loader treats them as unsupported)
- loader-terminator-required queries it cannot support (sparse image
  formats, surface support, image format properties) fail closed

## What grows here next (the real libdxdirect_vk)

1. compute queue submission on the proven native path (TRAP0/batch
   replay machinery in `crates/dxd-agx`), with shaders compiled by
   `tools/agx3c` (SPIR-V → AGX3d, decode-verified)
2. buffer/memory objects over dxd-agx BO allocation
3. graphics: VS UVS lowering + `agx3_g18g_graphics_program_generate`
   assembly, render passes, the swapchain (IOSurface)
4. descriptor sets on dxdirect's preamble/uniform-word ABI v1
   (see `tools/agx3c/README.md`)

## Files

- `dxd_vk_icd.c` — the ICD (C, vulkan.h from brew vulkan-headers;
  IOKit/CoreFoundation for detection)
- `build.sh` — builds `libdxd_vk.dylib` + `build/dxdirect.json`
  (manifest with the absolute dylib path; the loader requires one)
- `dxdirect.json` — manifest template (`TOOLS_DIR` placeholder)

## License

MIT, Copyright (c) 2026 Yukari Kaname.