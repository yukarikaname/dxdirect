# D3D12 frontend design

Status: design sketch, first increment planned. This document is the build plan
for the Windows-side D3D12/DXGI frontend that now carries the D3D track
(D3D11 dropped; the Mullion/DXMT forks are removed).

## 1. Position and principles

- Built **in this repository** (C++, per ARCHITECTURE §2.2); reaches the Rust
  native core exclusively through the dxdirect C ABI (`include/dxd.h`, v2).
- COM object shapes follow **Native-DX12-Linux** `src/frontend/runtime.cpp`
  (1,202 lines, proven on real NVIDIA hardware via M1L): `Object` base +
  `Box<I>` + `Typed<I, Vtbl, Kind>` + `Ref<T>` counting + `protected_call` /
  `unsupported` HRESULT discipline.
- **Compute-first**: the first executable path mirrors the proven M1L
  pipeline (DXIL → SPIR-V → NIR → NAK → RM/UVM dispatch → readback), then
  graphics is layered on.
- No Metal, no Vulkan runtime, no translation API in the execution path
  (hard constraints, ARCHITECTURE §1).

## 2. Layers

```
Windows PE (Wine: d3d12.dll, dxgi.dll)
        │  COM vtables (ID3D12Device, ID3D12CommandQueue, …)
frontend/runtime (C++, this repo)
        │  dxd C ABI v2+ (include/dxd.h)
dxdirect core (Rust, crates/dxd-core + dxd-ffi)
        │  Backend trait / C ABI
backends (macOS AGX IOKit · Linux NVIDIA RM/UVM · later AMD/Intel)
```

The frontend is split Windows-side / Unix-side at the same seam Mullion
validated: COM recording happens on the caller thread; the C ABI call is the
only boundary into the Rust core.

## 3. COM object model

Follow runtime.cpp's pattern exactly (it is proven and small):

- `Object` base with `Kind` + `interface_ptr()`; `Box<I>` pairs an interface
  vtable with its object; `Typed<I, Vtbl, K>` derives; `Ref<T>` handles
  AddRef/Release/QI.
- `Kind` values map to dxd-core handles: device, resource (buffer/texture),
  allocator (→ dxd heap once present), list (cmdlist), queue, fence, root
  (root signature), heap (descriptor heap), pipeline.
- Every vtable entry goes through `protected_call`; unimplemented entries use
  `unsupported<F>` returning `E_NOTIMPL` (fail loudly, never silently).

## 4. Interface roadmap (staged, each stage evidence-gated)

**F0 — compute spine (matches M1L proof):**
- `ID3D12Device`: CreateCommittedResource, CreatePlacedResource (subset),
  CreateCommandQueue, CreateCommandAllocator, CreateFence,
  CreateDescriptorRange/Heap (subset), GetDescriptorHandleIncrementSize,
  CreateRootSignature (trivial pass-through), CreateComputePipelineState,
  GetDeviceRemovedReason, CreateCommandList.
- `ID3D12CommandQueue`: ExecuteCommandLists.
- `ID3D12GraphicsCommandList`: ClearState (subset), ResourceBarrier,
  CopyBufferRegion, CopyTextureRegion, SetPipelineState,
  SetGraphicsRootDescriptorTable (compute-relevant subset), Dispatch,
  Close, RecordCommandList.
- `ID3D12Fence`: Signal, WaitUntilCompleted/GetCompletedValue (semantics per
  §5 gap G1).
- Shaders: DXIL blob → `dxd_device_create_shader` (source_kind DXIL).

**F1 — graphics spine:** graphics PSO (render-target formats, blend/raster/
depth state), DrawInstanced/DrawIndexedInstanced, vertex/index buffers,
IB/VB views, sampler heap, SRV/UAV/CBV descriptors, root signatures proper.

**F2 — presentation & DXIL extras:** IDXGISwapChain (IOSurface on macOS,
dmabuf/Wayland on Linux), waitable object/fence cross-signaling, bundles,
32-bit residencies.

## 5. ABI gaps to close (dxd.h v2 → v3)

- **G1 fence/completion objects** — **design settled (ABI v3)**: the core
  queue already owns a monotonic timeline fence (`dxd_device_submit` returns
  the signal value; `dxd_device_queue_wait` blocks on it; mock tests cover
  dispatch→submit→value end-to-end, `crates/dxd-core/tests/core.rs`). D3D12
  fences map onto **(queue, value) pairs** — no new core machinery needed:
  - `dxd_fence_create(device, initial_value) -> dxd_fence*` — records
    (device, value=initial); refcounted, destroyed by the frontend.
  - `dxd_fence_signal(device, list, fence, *out_value)` — submit semantics of
    `dxd_device_submit` plus binding the returned timeline value to the fence
    (D3D12 `queue->Signal(fence, v)` ≡ timeline value v).
  - `dxd_fence_get_value(fence) -> uint64` — last timeline value ≤ queue
    completion (D3D12 `GetCompletedValue`).
  - `dxd_fence_wait(fence, timeout_ns) -> status` — block until queue
    timeline ≥ fence value (D3D12 `WaitUntilCompleted`); `SetEventOnCompletion`
    stays frontend-side (poll the value, set the OS event) so the ABI needs no
    OS-event handles.
  - Cross-queue waits use the existing `dxd_device_submit_after(wait_value)`.
- **G2 descriptor heaps**: v2 exposes descriptor set layouts/sets; D3D12 wants
  heap + GPU-visible handles (CBV/SRV/UAV) with handle increments. Either map
  heaps onto sets or add heap ABI.
- **G3 swapchain/present**: absent from v2; needed by F2.
- **G4 allocators**: COM committed/placed resources need heap placement
  control (dxd-core has buffers/textures; heap-placement ABI likely needed).

Plan: close G1+G2 first (they gate F0), extend the C ABI with versioned
additions (v3), keep the mock backend validating each new surface before any
real backend implements it.

## 6. Build and packaging

- `frontend/` directory: CMake project, C++20, headers-only COM core +
  per-interface translation units; links `libdxd` (dxd-ffi) as a plain
  library.
- PE DLLs: mingw-w64 cross toolchain — Linux x86_64/ARM64 and macOS
  ARM64/ARM64EC (ARCHITECTURE §6); DLL overrides `d3d12=native`,
  `dxgi=native` under Wine.
- Native harness: link the frontend as a plain library for tests without Wine
  (drives the mock backend, then real backends).

## 7. Testing and evidence (per ROADMAP discipline)

- Unit: frontend ↔ mock backend (record/replay determinism, QI/RefCount,
  E_NOTIMPL discipline).
- Conformance: Wine D3D test functions and vkd3d-proton test functions run
  against the frontend (external suites, not vendored).
- Hardware: F0 ends with a DXIL compute dispatch + readback on Linux NVIDIA
  (extending the M1L path) and, when the AGX line unblocks, on macOS AGX.
- No milestone claims game support without a recorded game run (ROADMAP M4.5
  covers the gated Wine game validation).

## 8. Increment status

1. ✅ `frontend/` skeleton: CMake + Makefile + COM core (Object/Box/Typed/
   Ref/protected_call/vtable_source) with host test (d459518).
2. ✅ ABI v3 G1 fences: `dxd_fence_create/signal/get_value/wait/destroy` in
   dxd-core + dxd-ffi + `include/dxd.h` (version bumped to 3); mock-validated
   (core test `fence_signal_wait_and_completed_value`); C smoke test proves
   dispatch→signal→wait→value end to end on the mock backend; C++ RAII
   wrapper `frontend/include/dxd_fe/fence.h` (Signal/GetCompletedValue/
   WaitUntilCompleted/TryGetValue — the ID3D12Fence shape minus vtables).
   G2 (descriptor heaps) design still pending.
3. ✅ F0 slice COM wiring (39e7510): **DirectX-Headers vendored** —
   `third_party/directx-headers/` (Microsoft, MIT, main @ 364a2f44,
   `include/directx` only) compiles on native macOS through
   `frontend/shim/` (winshim.h + rpc/rpcndr/oaidl/ocidl/winapifamily
   stand-ins, `COM_NO_WINDOWS_H`; DEFINE_GUID follows guiddef.h INITGUID
   semantics so exactly one TU — `d3d12_com_iids.cpp` — defines the IIDs).
   PE builds use the mingw toolchain's own windows.h.
   - `tools/gen_d3d12_com.py` parses the vendored d3d12.h (non-Windows `#if`
     branch, depth-aware SAL stripping, base-chain-merged methods) and emits
     `frontend/generated/d3d12_com_gen.inc`: stub macros covering every
     unimplemented slot (35+13+54+5+6+6 methods across the six interfaces).
   - COM classes (`frontend/include/dxd_fe/d3d12_com.h`): Device /
     CommandQueue / CommandList / CommandAllocator / Fence / PipelineState —
     real vtables, refcounts, QI tables, E_NOTIMPL elsewhere.
   - ABI v3.1: `Device::bind_fence` + `dxd_fence_bind` (the
     `ID3D12CommandQueue::Signal` shape — attach a fence to a timeline value
     without submitting).
   - End-to-end on the mock backend (`frontend/test/test_d3d12_com.cpp`):
     CreateCommandQueue/Fence/CommandAllocator/CommandList/
     CreateComputePipelineState → SetPipelineState/Dispatch/Close →
     ExecuteCommandLists → Signal → wait → `GetCompletedValue == 1`; QI /
     refcount discipline; E_NOTIMPL for the unimplemented surface. ctest 3/3
     + make test green; libdxd located via `find_library`
     (`-DDXD_LIBDXD=` override).
   - **On the real GPU** (`make test-agx`, Apple Silicon): the same COM F0
     spine runs against `DXD_BACKEND_AGX` via `select_backend_kind()`
     (`DXD_TEST_BACKEND=agx`, shared header `dxd_fe/backend_select.h`) —
     copies execute as real GPU work (native session + region staging);
     dispatch stays validation-only on both backends; the texture section
     is mock-only (AGX textures pending).
4. ✅ F0.5 bootstrap entry (e4ee2c2): `D3D12CreateDevice` defined natively
   (`frontend/include/dxd_fe/d3d12_entry.h`; adapter enumeration stubbed,
   `select_backend_kind()` picks the backend — mock, or the real GPU with
   `DXD_TEST_BACKEND=agx`). ASAN caught a
   refcount bug in the first cut (create_and_query already transfers exactly
   one reference). `test_d3d12_entry` runs the full compute spine through the
   bootstrapped device; ctest 4/4.
5. ✅ F1a resources (f63df99): `Resource` COM class over dxd buffer/texture
   handles (Map/Unmap via the new `dxd_buffer_map/unmap` ABI, GetDesc,
   GetGPUVirtualAddress via `dxd_buffer/texture_get_gpu_address` — ABI v3.2,
   7461ffc); `CreateCommittedResource/Placed/Reserved`; CommandList
   `CopyBufferRegion` + `ResourceBarrier`. End-to-end: committed buffer pair →
   Map/write → COPY-list copy+barrier → execute → fence wait → dst bit-exact.
6. ✅ F1b descriptor heaps (a92ea5d): `DescriptorHeap` COM class over a
   frontend-only mock handle space (dxd has no heap object yet — ABI v4
   candidate): validated desc + synthesized opaque base, CPU/GPU starts share
   one 64-bit space, heaps spaced 1 MiB apart; `CreateDescriptorHeap` +
   `GetDescriptorHandleIncrementSize` (mock constants 0x20/0x10, documented).
7. ✅ F1c root signatures + binding (e3c00e2): `RootSignature` over a
   documented MOCK blob ('SXRD' v1: {root_index, base_register,
   num_descriptors} triples — the real D3D12SerializeRootSignature parser is
   future work); per-table + combined dxd layouts (RS-owned); heap descriptor
   storage + mock global heap registry (GPU handles self-identifying);
   `CreateShaderResourceView`/`CreateUnorderedAccessView`; RS-aware
   `CreateComputePipelineState` (combined layout, PSO holds the RS ref);
   `SetComputeRootDescriptorTable` (handle → registry → heap entries → dxd
   descriptor set → bind; PSO ref tracked, sets die with the list).
   End-to-end: buffer → SRV → RS → PSO(RS) → bind → Dispatch → execute →
   fence wait. Next (F1d): real root-signature blob parsing, graphics spine
   (DrawInstanced + swapchain) once a real backend lands.
8. ✅ F1d root-signature blob parsing (008c2ea): real RTS0/RTS1 blobs parse
   (serialized-version, parameter tables, descriptor ranges), alongside the
   mock 'SXRD' format.
9. ✅ F1e graphics spine + ABI v3.3 (additive, ABI version stays 3):
   - dxd-core commands: `BindRenderTargets`, `ClearRenderTargetView`
     (f32 bits kept as u32 so `Command` stays `Eq`), `BindVertexBuffer`,
     `BindIndexBuffer` (+ `IndexFormat::{U16,U32}`), `DrawIndexed`,
     `SetPrimitiveTopology`, `CommandList::reset`, and the shared
     `render_target_clear_bytes` (RGBA8 clamp/round, RGBA32F, D32F).
   - ABI v3.3: `dxd_cmdlist_bind_render_targets`, `_clear_render_target`,
     `_bind_vertex_buffer`, `_bind_index_buffer`, `_set_primitive_topology`,
     `_draw_indexed`, `_reset`.
   - Validation in both mock and AGX: render targets need `render_target`
     usage; vertex/index offsets and strides are range-checked; indexed draw
     requires a bound index buffer and a graphics pipeline; bound descriptor
     sets must use the PSO's combined layout. AGX materializes clears into
     the BO mapping (so readback is exact); draws are validation-only.
   - COM: `CreateGraphicsPipelineState` (VS + optional PS, DXBC/DXIL by
     fourcc, RS combined layout or owned empty layout), `CreateRenderTargetView`
     / `CreateDepthStencilView`, `SetGraphicsRootSignature` +
     `SetGraphicsRootDescriptorTable` (shared binder now against the RS
     combined layout), `OMSetRenderTargets` (incl. single-handle range),
     `ClearRenderTargetView`, `IASetVertexBuffers` (GPU-VA registry with
     offset + size bounds), `IASetIndexBuffer` (R16/R32_UINT),
     `IASetPrimitiveTopology`, `DrawInstanced`, `DrawIndexedInstanced`,
     `RSSetViewports`/`RSSetScissorRects` (stored), `SetDescriptorHeaps`,
     `Reset` (drops list-owned sets/refs, resets the native list, applies the
     initial PSO). Descriptor heap handle bases are now 1 MiB aligned so the
     registry decode works for RTV/DSV as well as SRV/UAV.
   - End-to-end test (`test_d3d12_com.cpp`, mock + AGX): 4x4 RGBA8 RT →
     RTV heap → committed VB/IB + Map writes → graphics PSO with real RS →
     viewport/scissor → OMSetRenderTargets → ClearRenderTargetView
     (0.25, 0.5, 0.75, 1 → 64/128/191/255) → IA views/topology → graphics
     root table → DrawIndexedInstanced + DrawInstanced → Close/execute/fence
     wait → staging readback exact; Reset + red clear + DrawInstanced →
     readback exact; indexed draw without an index buffer fails submission
     without advancing the timeline. Rust core adds clear-bytes coverage for
     RGBA8/RGBA32F/D32F, validation failures, and Reset.
10. ✅ F1f graphics lowering state + ABI v3.4 (additive, ABI version stays 3):
    - dxd-core `GraphicsPipelineState` (topology type, sample count, input
      layout with formats and per-instance step rate, rasterizer
      fill/cull/front-ccw/depth-clip, blend enable mask/alpha-to-coverage/
      write masks, depth enable/write/compare, RTV formats, optional depth
      format) with shared `validate()`; `GraphicsPipelineDesc`;
      `Device::create_graphics_pipeline` and
      `Backend::create_graphics_pipeline` (default falls back to
      `create_pipeline`). Commands `SetViewports`/`SetScissorRects`
      (`Viewport`/`ScissorRect`, 16 max).
    - Mock + AGX store lowering state (`graphics_pipeline_state()` on mock);
      draws with a full PSO require the bound render-target count and formats
      to match; legacy `create_pipeline` pipelines are unchanged.
      Viewport/scissor values are validated at record and submit.
    - ABI v3.4: `dxd_graphics_pipeline_desc` (fixed-size arrays: 8 render
      targets, 16 input elements), `dxd_vertex_input_element`,
      `dxd_viewport`, `dxd_rect`, `dxd_device_create_graphics_pipeline2`,
      `dxd_cmdlist_set_viewports`, `dxd_cmdlist_set_scissor_rects`.
    - COM: `CreateGraphicsPipelineState` maps the full D3D12 desc onto ABI
      v3.4 (strict enum/format validation; unsupported states return
      E_INVALIDARG instead of being dropped); `RSSetViewports` /
      `RSSetScissorRects` emit commands (0/NULL clears).
    - Tests: Rust core lowering-state/validation/viewport coverage, C ABI
      v3.4 coverage, frontend F1f end-to-end on mock and AGX.

   Next real triangle: actual hardware execution — AGX render pipeline/VDM
   pass and shader injection (see `backends/agx/NOTES-macos27-G18.md`), and a
   `Backend` implementation over the Linux vendor layer (dxd-linux has
   packet builders only; `NvidiaM1l` returns Unsupported).
11. ✅ F1g Linux backend glue (`dxd-linux::backend::LinuxBackend`):
    - `LinuxBackend` implements `dxd_core::Backend` over any
      `VendorDevice`: buffers/textures via `alloc_gpu`/`free_gpu` with
      on-demand `map_cpu` host mappings, `buffer_gpu_address`/
      `texture_gpu_address` from the vendor GPU VA, shader/layout/set/
      pipeline/fence tables, and the mock/AGX validation rules, including
      full `GraphicsPipelineState` output-format checks on draws.
    - `submit` validates the whole stream first (no partial effects), then
      executes copies/fills/buffer<->texture/texture copies/render-target
      clears over the vendor CPU mapping and runs compute `Dispatch`
      through the `ProgramCompiler` seam -> `load_program` ->
      `submit_compute` -> blocking `wait` (program cached per shader;
      workgroup size from the compiled program's `local_size_*` metadata;
      kernargs are the bound resources' GPU VAs in slot order). Draws are
      validation-only no-ops until vendor graphics packets land.
    - `open_backend(BackendKind)` picks the matching detected render node
      and wraps the vendor device (`NvidiaRm`/`AmdDrm`/`IntelDrm`); dxd-ffi
      `dxd_device_create` routes those kinds to it on Linux (other
      platforms still report unsupported).
    - Tests: `crates/dxd-linux/tests/backend.rs` drives the glue over an
      in-memory `VendorDevice` + `ProgramCompiler` (host buffer round trip
      + map/unmap pairing, copies/fills/texture clear/cross copies, compute
      dispatch compile/load/submit/wait + program caching, stream-level
      validation and atomicity, graphics pipeline state + RT format/count
      and indexed-draw checks).
12. ✅ F1h native NVIDIA RM session + system-memory path
    (`crates/dxd-linux/src/nvidia/rm.rs`, `nvidia/mod.rs`):
    - `RmSession` speaks the open-kernel-module ioctl protocol directly
      through a `RmOps` trait (`LinuxRmOps` = libc open/ioctl/mmap):
      `NV_ESC_CARD_INFO` with PCI vendor/device + char-major 195/minor
      verification, `NV_ESC_REGISTER_FD`, client/device (optional multiple
      VASpaces)/subdevice allocation, `NV01_MEMORY_SYSTEM` with
      page-rounded size and PCI location attributes, `NVOS33`/`NVOS34`
      CPU map/unmap with identity-checked replies, `NV_ESC_RM_FREE`, and
      a poisoned state after any post-start failure (all further calls
      refuse, `Drop` drains).
    - CPU mappings follow the proven per-mapping descriptor protocol: a
      fresh `/dev/nvidiactl` descriptor is opened for each map, passed in
      the `NVOS33` wrapper and used for the fixed `MAP_SHARED|MAP_FIXED`
      mmap; `NVOS34` acknowledges RM's returned `pLinearAddress` and closes
      that descriptor. `reserve` uses `MAP_FIXED_NOREPLACE` PROT_NONE
      slots inside a per-device 1 GiB VA region.
    - `NvidiaM1l` owns the session: discovers the card by `/sys/class/drm`
      render-node BDF (or `/dev/nvidiaN` minor) and matches it against
      `/dev/nvidia0..31`; `alloc_gpu`/`map_cpu`/`unmap_cpu`/`upload`/
      `download`/`free_gpu`/`Drop` work over RM system memory. GPU VA is
      still 0 and `load_program`/`submit_compute`/`wait` remain
      `Unsupported` (next increment: UVM GPU VA + channel/QMD submit).
    - Tests: `tests/rm.rs` (7) + `tests/nvidia_m1l.rs` (6) over the
      shared offline mock (`tests/common/mod.rs`) covering ioctl wire
      offsets, identity failures, poisoning, persistent memory across
      remap and RM-reported unmap addresses; `tests/nvidia_hw.rs`
      (`--ignored`) is the hardware smoke test — passed on the RTX 5060
      host (driver 620.85.02): alloc 8192 B, map, upload, unmap, remap,
      contents persisted, free.
13. ✅ F1i native NVIDIA UVM layer: GPU virtual address space + external
    allocation mappings (`crates/dxd-linux/src/nvidia/uvm.rs`,
    `nvidia/mod.rs`):
    - `RmSession` opens `/dev/nvidia-uvm` twice and runs `UVM_INITIALIZE`
      on the first descriptor plus `UVM_MM_INITIALIZE` (passing the first
      descriptor as `uvmFd`) on the second; queries the GPU UUID through
      `NVOS54` `NV2080_CTRL_CMD_GPU_GET_GID_INFO` on the subdevice and
      calls `UVM_REGISTER_GPU`.
    - Allocates an externally owned `FERMI_VASPACE_A` RM object under the
      device, records the page-aligned GPU VA window RM reports, and
      calls `UVM_REGISTER_GPU_VASPACE`. Allocations then use
      `UVM_CREATE_EXTERNAL_RANGE` on a GPU VA slot plus
      `UVM_MAP_EXTERNAL_ALLOCATION` (`UvmGpuMappingType` 1 =
      ReadWriteAtomic) with the RM memory handle; `UVM_FREE` releases the
      range and mapping together before the RM object is freed.
    - `NvidiaM1l::open` performs the full RM + UVM bring-up; `alloc_gpu`
      assigns GPU VAs from the registered window (2 MiB aligned start,
      bump by RM-returned size), maps the external range and returns the
      non-zero `GpuMem.gpu_va`; `free_gpu`/`Drop` release in reverse
      acquisition order (UVM range, CPU mapping, RM memory), and teardown
      unregisters the VASpace, frees the VASpace object, unregisters the
      GPU, closes the UVM descriptors, then frees subdevice/device/client.
      Any post-start UVM ioctl failure poisons the session (no retry, no
      cleanup ioctls; descriptors are closed on drop).
    - Tests: `tests/uvm.rs` (6) + `tests/nvidia_uvm.rs` (4) over the
      shared mock covering UVM wire layouts, descriptor/ioctl ordering,
      VASpace reply handling, span/argument validation before any ioctl,
      failure poisoning and reverse teardown; `tests/nvidia_hw.rs`
      (`--ignored`) adds a UVM external-allocation round trip — passed on
      the RTX 5060 host (driver 620.85.02): 8192 B at GPU VA
      `0x200000`, 65536 B at `0x202000`, upload/download both, free, clean
      teardown.
14. ✅ F1j native NVIDIA channel/GPFIFO bring-up
    (`crates/dxd-linux/src/nvidia/channel.rs`, `nvidia/mod.rs`,
    `nvidia/uvm.rs`, `nvidia/rm.rs`):
    - `channel.rs` pins the proven channel ABI: `TURING_USERMODE_A`
      (64 KiB mapping, doorbell at `NVC361_NOTIFY_CHANNEL_PENDING` 0x90,
      USERD `GPGet`/`GPPut` at 0x88/0x8c in the 512 B `NVC56F_CONTROL`
      view), `KEPLER_CHANNEL_GROUP_A` (TSG, under the device, with the
      VASpace + graphics engine), `FERMI_CONTEXT_SHARE_A` (under the TSG),
      `AMPERE_CHANNEL_GPFIFO_A` (376 B `NV_CHANNEL_ALLOC_PARAMS`: 8-entry
      ring, USERD memory + 512-aligned offset, `DELAY_CHANNEL_SCHEDULING |
      CLIENT_MAP_FIFO` flag word 0x01000040, `subDeviceId = 1 << slot`)
      and the compute GR object under the channel. All wire layouts are
      pinned by offset/size tests to the driver 620.85.02 probe.
    - `RmSession` gains `alloc_usermode` / `alloc_tsg` /
      `alloc_context_share` / `alloc_channel` / `alloc_compute`, the
      `NV2080_CTRL_CMD_GR_GET_CTX_BUFFER_SIZE`,
      `NVC36F_CTRL_CMD_GPFIFO_GET_WORK_SUBMIT_TOKEN`,
      `NVA06F_CTRL_CMD_GPFIFO_SCHEDULE` and `NVA06C_CTRL_CMD_BIND`
      controls, and `map_cpu_dev` (USERMODE maps through the `/dev/nvidiaN`
      node). `uvm.rs` adds `UVM_REGISTER_CHANNEL` / `UVM_UNREGISTER_CHANNEL`
      with reverse teardown.
    - `NvidiaM1l::bring_up_channel` runs the full proven sequence: USERMODE
      object + fixed CPU mapping (refusing a dirty USERD), TSG + context
      share, arena allocation (ring + USERD, RM memory + UVM GPU VA), the
      channel, the compute GR (class 0xCEC0 on GB206), the context region
      (`GET_CTX_BUFFER_SIZE` total rounded up to 2 MiB, 2 MiB-aligned base,
      `UVM_REGISTER_CHANNEL`), the work submit token and
      `GPFIFO_SCHEDULE { bEnable: 1 }`. `tear_down_channel` reverses it
      (schedule off, UVM unregister, arena free, USERMODE unmap, RM objects
      in reverse); partial failures roll back stepwise and RM ioctl
      failures poison the session per the no-retry discipline.
    - Tests: `tests/channel.rs` (6) over the shared mock covering the
      bring-up event order, region rounding, teardown order, dirty-USERD
      refusal, ctx-size/register-channel failure poisoning;
      `tests/nvidia_hw.rs` (`--ignored`) adds `channel_bringup_smoke` —
      passed on the RTX 5060 host (driver 620.85.02): channel chain
      0x15..0x19, doorbell `usermode+0x90`, region 62,914,560 B (30 × 2 MiB
      — identical to the reference probe), token 0x40000010, USERD empty,
      clean teardown. No GPU work is published, so the test cannot hang
      the card.
15. ✅ F1k native NVIDIA submission spine
    (`crates/dxd-linux/src/nvidia/push.rs`, `nvidia/mod.rs`):
    - `push.rs` pins the DMA_INCR framing (`OPCODE 0x1 << 29 | COUNT <<
      16 | SUBCHANNEL << 13 | METHOD / 4`; host methods on subchannel 0,
      compute on 1), the host method addresses/fields (`MEM_OP_A..D`,
      `SEM_ADDR_LO/HI`, `SEM_PAYLOAD_LO/HI`, `SEM_EXECUTE`) and the GPFIFO
      ring entry encoding (`GP_ENTRY0/1_*`: address bits 2..31 at shift 2
      in the low word, bits 32..39 plus `byte_length / 4` in the high
      word) — all pinned to the driver 620.85.02 field tables.
    - `semaphore_release_pushbuffer` builds the 13-pair host-only flight
      (MEMBAR barrier, L2->sysmem invalidate, 32-bit semaphore `RELEASE`
      with WFI) — the F1k smoke workload exercises ring + doorbell +
      pushbuffer fetch + method execution + completion without touching a
      shader engine.
    - `NvidiaM1l::publish_semaphore_release` writes the pushbuffer, the
      zeroed completion slot and the ring entry, fences, advances the
      USERD `GPPut` counter (entry units, monotonic), fences, then writes
      the doorbell with the work submit token — the proven publication
      order. `wait_completion` sparse-polls the completion slot (1 ms,
      never a busy poll); a timeout wedges the channel (no further
      submission until re-open). The arena is CPU-mapped persistently for
      the channel's lifetime (ring/USERD/push/completion in one mapping).
    - Tests: `tests/publish.rs` (5) over the mock covering the golden
      pushbuffer/ring-entry bytes, GPPut roll, completion observation,
      wedge-on-timeout and remap persistence; `tests/nvidia_hw.rs`
      (`--ignored`) adds `semaphore_release_submission_smoke` — passed on
      the RTX 5060 host (driver 620.85.02): the GPU retired the flight
      within the 1 s budget (`GPGet=0 GPPut=1` — the lazy GSP-RM USERD
      update the M1L forensics documented, confirming the semaphore slot
      as the completion signal).
