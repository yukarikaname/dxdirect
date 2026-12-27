# Architecture

## 1. Goal and constraints

Run **Direct3D 12 on macOS and Linux**, plus **Vulkan on macOS**, at native speed, with
commands going straight to the GPU through kernel interfaces (ADR-0003, ADR-0006):

- **macOS / Apple Silicon**: D3D12 and Vulkan on the Apple AGX GPU through IOKit
  only. No Metal API, no Metal command buffers, no AIR shaders compiled by the Metal
  driver, and no MoltenVK/KosmicKrisp for Vulkan.
- **Linux**: D3D12 on NVIDIA (RM/UVM), AMD and Intel through their kernel GPU
  interfaces. No Vulkan runtime, no vkd3d-proton, no DXVK in the D3D path. Linux Vulkan
  is already served natively by Mesa (RADV/NVK/ANV) and is out of scope.

Hard constraints:

- No Metal, MoltenVK, KosmicKrisp or any Metal-execution backend.
- No Vulkan API boundary inside the D3D execution path (an internal NIR IR is fine).
- No VM. Processes execute natively on the host CPU.
- D3D12 (both OSes) and the macOS Vulkan ICD are peers over one common
  device/queue/resource model. D3D11 is out of scope.
- **Linux Vulkan is out of scope**: Mesa already serves it natively.
- **Mesa source is a reference**: NIR, `spirv_to_nir`, and the vendor compilers (NAK, ACO,
  BRW, asahi AGX) are reused at source level as NIR → machine-code libraries; Mesa's
  kernel-submission code references the AMD/Intel backends. No Gallium driver or Vulkan
  runtime is instantiated by them.

## 2. Layers

```
 ┌─────────────────────────────────────────────────────────────────────┐
 │ Applications (macOS and Linux)                                      │
 │   Windows PE under Wine (Linux x86_64/ARM64, macOS ARM64+FEX)       │
 │   Vulkan apps                       native test harnesses           │
 └──────────────┬───────────────────────────────┬──────────────────────┘
        COM / D3D12 / DXGI                 Vulkan 1.0-1.3 subset
 ┌──────────────▼──────────────────┐   ┌────────▼───────────────────────┐
 │ D3D12 frontend (built here)     │   │ Vulkan ICD frontend (macOS)    │
 │  d3d12.dll dxgi.dll             │   │  libdxdirect_vk (ICD loader)   │
 │  state, recording, descriptors, │   │  from research/agx-vulkan      │
 │  root signatures, shader cache, │   │  instance/device/queue/cmd/    │
 │  feature queries                │   │  memory/descriptor sets/swap   │
 └──────────────┬──────────────────┘   └────────┬───────────────────────┘
                │ dxdirect native ABI (§4)      │
 ┌──────────────▼───────────────────────────────▼──────────────────────┐
 │ dxdirect native core (Rust, C ABI, ADR-0002/0003/0006)              │
 │   device, heap/resource, descriptor sets, pipeline, command list,   │
 │   fence/timeline, swapchain                                        │
 │   shader service: DXIL/SPIR-V -> SPIR-V/NIR -> vendor binary     │
 └───────┬───────────────────────┬───────────────────────┬─────────────┘
         │                       │                       │
 ┌───────▼────────┐   ┌──────────▼─────────┐   ┌─────────▼───────────┐
 │ macOS AGX      │   │ Linux NVIDIA       │   │ Linux AMD / Intel   │
 │ IOKit IOGPU    │   │ /dev/nvidiactl     │   │ /dev/dri/renderD*   │
 │ AGX commands   │   │ RM/UVM channels    │   │ AMDGPU / i915 / xe  │
 │ AGX NIR comp.  │   │ NAK                │   │ ACO / BRW           │
 └────────────────┘   └────────────────────┘   └─────────────────────┘
```

The frontend is responsible for D3D semantics and recording. Backends receive already
validated, D3D-agnostic work: memory objects, shader binaries, pipelines, command records,
fences.

### 2.1 API frontends

- **D3D12**: a D3D12/DXGI frontend built in this repository on Windows
  PE; records D3D operations and calls the native core through the C ABI. Its COM
  shapes follow Native-DX12-Linux's proven subset, extended toward the full graphics
  surface. On Linux the host is Wine; on macOS it is ARM64 Wine (ARM64EC
  libraries for x86_64 games through FEX).
- **Vulkan (macOS only)**: an ICD (`libdxdirect_vk`) exporting the Vulkan loader entry
  points, built on the same direct AGX backend and shader pipeline as the D3D paths. The
  `research/agx-vulkan` skeleton (already loads an `agx_research` ICD in `vulkaninfo`)
  is the bootstrap. Linux Vulkan is out of scope — Mesa serves it natively.
- **Native harnesses**: small Rust programs to test a backend without Wine or a Vulkan
  loader.

### 2.2 Language and boundary

Summary:

- **Rust** for new native code: `dxd-core` (device/queue/command model), AGX and future
  vendor backends, the Vulkan ICD core, test harnesses.
- **C++** for the Windows-side D3D12/DXGI frontend (built here; Windows-PE-oriented).
  It reaches Rust through a C ABI.
- **C/C++** libraries are linked as-is: Mesa NIR and vendor compilers, `dxil-spirv`,
  `vkd3d-shader`, IOKit via `objc2`/raw FFI.

## 3. Source selection

### 3.1 Frontend: D3D12/DXGI (built here)

With D3D11 dropped and the Mullion/DXMT forks removed from the repository,
the D3D12/DXGI frontend is built in this repo. Its COM shapes — device/queue/command-list
vtables, descriptor and root-signature handling, shader cache, presentation logic —
follow Native-DX12-Linux's proven compute-centric subset (§3.2), extended toward the
full graphics pipeline surface. The seam design (Windows-side recording separated from
the native execution side, command records crossing a C ABI) follows the bridge shape
Mullion validated; the recorded-work format is dxdirect's own (§4).

### 3.2 Native-DX12-Linux: backend and shader-pipeline reference

`reference/native-dx12-linux` (GPL-3.0-or-later) proves that a D3D12 COM subset can
execute without Vulkan/VKD3D:

- DXIL → SPIR-V (`dxil-spirv`) → NIR (`spirv_to_nir`) → NAK → NVIDIA SASS;
- GPU memory, channels and submissions through `/dev/nvidiactl`, `/dev/nvidia-uvm` and RM
  ioctls;
- experimental AMD (`radeonsi` pipe_screen) and Intel (Iris pipe-loader/pipe_context)
  adapters;
- Linux dmabuf present helper (`Ndx12CreatePresentResource`, `Ndx12ExportPresentResource`).

It is **not** a drop-in frontend base, but it is the frontend *shape* reference:

- `src/frontend/runtime.cpp` is ~1,200 lines implementing a compute-centric subset of
  `ID3D12Device`/command list/queue vtables; no full graphics pipeline surface (we
  extend exactly this seam).
- Device creation is gated to the validated RTX 4090 PCI ID at this revision.
- The build is pinned to an Ubuntu 26.04 container with Mesa, dxil-spirv, DXC,
  DirectX-Headers, NVIDIA open headers and generated FFX tables.
- NVIDIA runtime is Python-heavy; AMD is CPU-adapter validation only; Intel is an early
  testbed.

Borrow (knowledge, not code — see [THIRD_PARTY.md](../THIRD_PARTY.md)): the
NIR/vendor compiler pipeline, RM/UVM submission knowledge, present helpers,
and its evidence-first test discipline. Native-DX12-Linux is GPL-3.0-or-later
and lives only in the gitignored `reference/` tree; **no GPL code may be
copied into this MIT repository** — designs and measured behavior are
re-implemented from scratch, never transcribed.

### 3.3 Shader pipeline

All APIs use one shader path:

```
DXIL (SM6.x)  ─┬─ dxil-spirv ────────> SPIR-V ─> Mesa spirv_to_nir ─> NIR
Vulkan SPIR-V ─┘                                              │
                                                          ┌────────────────────┼───────────────────┐
                                                          │ NAK (NVIDIA)       │ AGX (Apple)       │
                                                          │ ACO (AMD)          │ BRW (Intel)       │
                                                          └────────────────────┴───────────────────┘
```

- Use `dxil-spirv` for DXIL (proven in Native-DX12-Linux); it targets SPIR-V. No DXBC
  path is targeted; DXIL (SM6.x) and Vulkan SPIR-V are the only inputs.
- Use Mesa's `spirv_to_nir` and vendor compiler back ends **as source-referenced
  libraries**: NIR → binary compilers only; no Vulkan runtime or Gallium
  driver is created by them.
- D3D input/output lowering, bindless descriptors, root-constant GLSL/HLSL push constants
  and Y-flip/clip-space adjustments live in dxdirect's lowering layer, not in the vendor
  compilers.
- No AIR output, no Metal shader compilation.

Open item: AGX compiler integration on macOS. Mesa's asahi compiler is designed for the
Linux UAPI but its NIR → AGX binary stage is self-contained C; we will build it as a
native library and drive it directly. The fallback is a slow custom AGX assembler for the
first triangle only (from `agx-g16`).

### 3.4 Backends

| Backend | Submission | Shader compiler (Mesa source reference) | First target |
|---|---|---|---|
| macOS AGX | IOKit direct (`backends/agx`, `research/agx-vulkan` knowledge) | asahi AGX (NIR → AGX) | M1 pixel proof, M2 D3D12+Vulkan triangle |
| Linux NVIDIA | RM/UVM ioctls, GPFIFO/QMD | NAK | M1L compute readback on RTX 5060 (itx) |
| Linux AMD | DRM render node; AMDGPU submission (radeonsi as stepping stone) | ACO | M6 |
| Linux Intel | DRM render node; Iris as stepping stone | BRW | M6 |

## 4. Backend contract (draft)

The native core exposes one C ABI; backends implement it:

- `dxd_device_create(backend_kind, adapter, flags)` / `dxd_device_destroy`
- `dxd_alloc`, `dxd_free`, `dxd_map`, `dxd_unmap`, `dxd_flush`, `dxd_invalidate`
- `dxd_heap_create` / descriptor-set style binding (maps D3D11 slots and D3D12
  descriptors/root arguments into backend descriptor buffers)
- `dxd_shader_create(stage, bytecode_kind, bytes, reflection, options)`
- `dxd_pipeline_create(graphics|compute, shaders, state)`
- `dxd_command_begin/end`, `dxd_cmd_copy`, `dxd_cmd_draw`, `dxd_cmd_draw_indexed`,
  `dxd_cmd_dispatch`, `dxd_cmd_barrier`, `dxd_cmd_clear_*`
- `dxd_queue_submit(cmds, waits, signals)` / `dxd_queue_wait_fence`
- `dxd_swapchain_create`, `dxd_swapchain_acquire`, `dxd_swapchain_present`

The contract is deliberately close to D3D12's device/queue/list model; Vulkan is mapped
onto it by the ICD frontend.

Threading rule: API calls validate and record on the application thread; a queue encoding
thread encodes records into backend command buffers; a completion thread waits for GPU
completion and releases retired allocations.

## 5. Presentation

- **Linux**: swapchain images allocated in the backend (VRAM), exported as dmabuf or
  copied into a Wayland shm buffer; target Wayland first, X11 later.
- **macOS**: IOSurface-backed textures presented through a CoreAnimation layer or through
  cocoa-way's Wayland surface; never a `CAMetalLayer`.
- The frontend's presenter (scaling, gamma) stays shared; only the layer/commit function
  changes.

## 6. Platform integration

- **Linux + Wine**: build `d3d12.dll`, `dxgi.dll` as PE DLLs. Wine's loader
  picks them via DLL overrides (`d3d12=native`, `dxgi=native`). Backend
  runs in the Wine Unix process and uses host kernel interfaces directly.
- **macOS + Wine ARM64**: same PE DLLs built as ARM64/ARM64EC; x86_64 games run through
  FEX, ARM64 native games and ARM64EC DLLs run natively. The native core is a macOS dylib
  loaded by the Unix side (the Windows-side recorder / Unix-side executor split is the
  IPC shape; target functions are ours).
- **Native harness**: a plain-library build of the frontend for tests without Wine.

## 7. Testing and evidence

- Unit tests per layer; external conformance suites (vkd3d-proton test functions,
  Wine D3D test functions) run against the frontend, plus render/readback tests per
  backend.
- GPU claims require actual execution on the named GPU, driver and OS, with verified
  output (no "builds => works").
- Performance claims must record physics/OS/driver, shader cache state, resolution and
  frame-time, and compare against the same game under DX12→Vulkan→Metal translation
  stacks (e.g. DXVK+MoltenVK, DXMT/Mullion) and under Windows.
- Targets for the first GPU milestones live in [ROADMAP.md](ROADMAP.md).
