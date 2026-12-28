# Direct-AGX Vulkan on macOS — Research Charter & Findings

> **Path note:** absolute paths like `/Volumes/Lenovo/...` in this
> document refer to the original research machine layout. Remap the
> prefix to your own checkout root when reproducing.

Date: 2026-12-24 · Machine: Mac mini M6 (Mac18,5), macOS 27.3 (26C62), 16 GB RAM
Status: **M0/M1 complete** · Originally a personal research repo (local-only by direction); merged into dxdirect — see [THIRD_PARTY.md](../../THIRD_PARTY.md). All code/comments in English.

## 1. Goal

Run Linux games **natively** on macOS:

- A Vulkan ICD that submits **directly to Apple's AGX GPU** — not through the
  public Metal API (no Vulkan→Metal translation layer).
- Presentation via a Wayland-on-Cocoa compositor (cocoa-way rootless / Wawona
  lineage): each xdg-toplevel becomes a native NSWindow.
- Long-term separate track: a Linux ABI runtime so Linux ELF game binaries can
  actually execute on macOS. **No such runtime exists anywhere today** (verified
  by search); interim options are VM-based (steamac/libkrun+Venus) or remote
  waypipe (demoed, see §8).

## 2. Rejected backends (per direction, 2026-12-24)

- **MoltenVK** — Vulkan→Metal translation. Rejected.
- **KosmicKrisp / mesa-kosmickrisp / Khronos_AppleICDs "active runtime"** —
  Rejected. Evidence from their own README: execution chain is "Mesa Vulkan
  runtime, VTN, NIR, and **Metal execution** → Apple GPU driver", and the repo
  states "**Not a private Apple AGX submission path in the active runtime**"
  (direct-AGX work there is historic research only). Same category as MoltenVK.

## 3. Verified ecosystem (GitHub API checks, 2026-12-24)

| Project | Stars | Relevance |
|---|---|---|
| J-x-Z/cocoa-way | 1103 | Native macOS Wayland compositor (vendored+patched Smithay), Metal renderer, **rootless per-app NSWindow mode**, waypipe/SSH/Apple-Container transports, clipboard/CoreAudio relays. Installed here (2.1.5). GPL-3.0. Active (pushed 2026-12-17). |
| Wawona/Wawona | 298 | Native Wayland compositor for Apple + Android platforms (Swift+Rust, Nix-flake build). Active (pushed 2026-12-23). Cloned to <workspace>/Wawona. |
| Wawona/iLand | 1 | **GBM/EGL/DRM-over-IOSurface+ANGLE** userland compat layer. Mode A = in-window present (App-Store safe); Mode B = framebufferd/SkyLight replacement (SIP off, desktop-host). Fork of corebedtime/iland. Cloned to <workspace>/iLand. |
| Wawona/Relay | 2 | Linux VMs / OCI-in-VM, "Mode A WASI. No QEMU, no UTM". |
| fxgl/steamac | 3774 | SteamOS on Apple Silicon via libkrun + **Venus** (virtio-Vulkan) — local VM GPU path. |
| Anonymous137-sudo/Khronos_AppleICDs | 13 | Metal-execution Vulkan ICD + AO46 OpenGL 4.6 research. Contains `agx_private_winsys_capture.py` — **LLDB tracer for Apple's private AGX winsys calls** (prior art for private-interface tracing). |
| AsahiLinux mesa fork | — | Open-source AGX driver for **Linux**; the best public map of AGX command-stream formats. Not macOS. Reference material for Path 2. |

- **No off-the-shelf direct-AGX Vulkan ICD for macOS exists.** GitHub searches
  ("agx vulkan", "iogpu vulkan", "apple gpu vulkan icd direct", "agx command
  stream", "iogpu reverse engineering") returned 0 relevant hits.
- "Vinix", "Linux ABI runtime on macOS", "Mesa macOS AGX wrap.dylib":
  **not found** — treat as non-existent until proven otherwise.

## 4. Local inventory (this machine, macOS 27.3)

- `IOGPU.framework` binary lives **only in the dyld shared cache** (on-disk
  `Versions/A/` contains Resources only). `dlopen()` from a CLI tool resolves
  it from the cache ✓. `strings`/`otool`/class-dump on the on-disk path are
  useless → **runtime reflection is the only inventory method**.
  Tools shipped: `tools/agx_inventory.m`, `tools/agx_api_dump.m`
  (build: `clang -o tool tool.m "$(xcrun --show-sdk-path)/usr/lib/libobjc.A.tbd"`).
- Related private frameworks present: `AGXCompilerCore`, `AGXGPURawCounter`,
  `MetalTools`, `MetalSerializer`, `MetalMetrics`, `GraphicsServices`.
- Kernel side: `AGXFirmwareKextG13GRTBuddy`, `G14GRT/XRTBuddy`,
  `G15CRTBuddy.kext` — AGX firmware loaders (G15 = current M-series gen).
- Full runtime dump: **`inventory/ioGPU-api-dump.txt`** (338 lines): 46
  `IOGPU*` ObjC classes + method/property/ivar surface of key classes.

### Key surface (M1 findings)

- `IOGPUMetalDevice` (92 methods): `initWithAcceleratorPort:`,
  `newCommandQueueWithDescriptor:`, `newIOCommandQueueWithDescriptor:error:`,
  `newEventWithOptions:`, `newLateEvalEvent`, `getExternalGPUProperties:transferRate:`.
  Ivars: **`_deviceRef : ^{__IOGPUDevice=}`** (raw C struct = kernel boundary),
  `_acceleratorPort : I`, `_acceleratorService : @"MTLIOAccelService"`,
  `_storageCreateParams` (ShmemPools: segmentList / kernelCommand / sideband /
  hwResourcePools / akResourceList), `_commandBufferStoragePool` (inline struct,
  gpuStorageQueue + os_unfair_lock), `_configBits`, `_deviceBits`, `_accelID`,
  `_segmentByteThreshold`, `_textureRam`, `_videoRam`.
- `IOGPUMetalCommandQueue` (25 methods): **`submitCommandBuffers:count:` /
  `_submitCommandBuffers:count:`** (the actual submission entry),
  `initWithDevice:descriptor:`, `initWithDevice:descriptor:args:argsSize:`
  (args = private payload), `addResidencySets:count:`, `setCompletionQueue:`,
  `dispatchAvailableCompletionNotifications`.
- Metal-4 generation: `IOGPUMetal4CommandQueue` (34 methods),
  `IOGPUMetal4CommandAllocator`, `IOGPUMetal4CommandBuffer`,
  `IOGPUMetal4Render/Compute/MachineLearningCommandEncoder`.
- Resources/sync: `IOGPUMetalBuffer/Texture/Heap/ResidencySet/Resource/
  PooledResource`, `IOGPUMTLFence/Event/LateEvalEvent`,
  `IOGPUMetalDeviceShmem(Pool)`, `IOGPUMetalIOCommandQueue/IOHandleRaw/
  IOHandleCompressed`, `IOGPUMetalIndirectCommandBuffer`.
- Public `MTL*`/`MPS*` classes (MTLCommandQueue, MTL4CommandBuffer, …) appear
  in the same runtime → the public Metal framework is a thin layer over
  IOGPUMetal*.

### M2 progress — private struct/signature material (type encodings, 2026-12-24)

- `IOGPUMetalCommandQueue initWithDevice:descriptor:args:argsSize:` exposes a
  private struct directly in its signature:
  **`IOGPUDeviceNewCommandQueueArgs = { char[1024]; int; unsigned char;
  unsigned char; char[2]; }`** (struct at parameter offset 32, `argsSize` at
  offset 40). The 1024-byte blob is presumably the kernel-facing queue-creation
  argument region.
- `submitCommandBuffers:count:` = `(id *array, unsigned long long count)`.
- `initWithAcceleratorPort:` takes a plain `int` port (matches ivar
  `_acceleratorPort`).
- Queue descriptor is an ObjC object; candidate =
  **`MTLCommandQueueDescriptorInternal`** (13 properties: qosLevel,
  commitQueue, commitSynchronously, completionQueue,
  disableCrossQueueHazardTracking, disableAsyncCompletionDispatch,
  devicePartition, isOpenGLQueue, disableIOFencing,
  enableLowLatency{Signal,Wait}SharedEvent, lockParameterBufferSizeToMax,
  commitsWithQoS; 15 ivars incl. `_maxCommandBufferCount`, `_logState`).
- Full dump with type encodings: `inventory/ioGPU-api-dump.txt` (415 lines).

## 5. Two candidate submission paths

### Path 1 — private IOGPU user-space driver (call IOGPUMetal* directly)

ICD → IOGPUMetalDevice/CommandQueue/encoders, skipping the public Metal
framework.

- (+) Apple's battle-tested command generation and kernel submission; no need
  to RE the AGX command-stream formats.
- (−) Private ObjC ABI; descriptor structs undocumented (`descriptor:`,
  `args:argsSize:` payloads); breaks across macOS updates; still
  "Metal-shaped" semantics one level down.

### Path 2 — raw AGX command streams (Asahi-style) + own submission

ICD → SPIR-V/NIR → AGX command streams (Asahi's open driver documents formats)
→ submit via the IOGPU kernel user client (mach traps around the
`__IOGPUDevice` / `_acceleratorPort` boundary).

- (+) No Metal semantics; maximum control; knowledge portable.
- (−) macOS-side submission path is uncharted; memory model, fences and
  kernel traps must be RE'd; highest risk.

**Decision gate: after M3.**

## 6. Milestones

- **M0 ✓** Ecosystem verification; Metal-execution backends rejected; local
  capability audit (sudo-less constraints noted: brew-only installs).
- **M1 ✓** Class/method/property/ivar runtime dump (tools + inventory file).
- **M2 ✓ complete** Struct-level RE: `method_getTypeEncoding` dump →
  `IOGPUDeviceNewCommandQueueArgs = {char[1024]; int; uchar; uchar; char[2]}`,
  submission signature `(id* array, u64)`, `MTLCommandQueueDescriptorInternal`
  surface. **Submission tracing done via a DYLD_INSERT_LIBRARIES tracer**
  (`tools/submit_tracer.m`, IMP-swizzle of
  `-[IOGPUMetalCommandQueue submitCommandBuffers:count:]`) instead of lldb:
  3 submits captured, command buffers = `AGXG18GFamilyCommandBuffer`
  (`inventory/spike-traced.txt`). The lldb batch route was abandoned: this
  machine's `~/.lldbinit` loads Unreal Engine formatters from a missing
  volume and stalls at `run`. Remaining: full `__IOGPUDevice` layout (first
  16 qwords hexdumped in `inventory/spike-run.txt`).
- **M3 ✓ substantially complete** `tools/agx_spike.m` (own process, no
  entitlements needed): `MTLCreateSystemDefaultDevice()` returns
  **`AGXG18GDevice`** with chain
  `AGXG18GDevice → AGXG18GFamilyDevice → IOGPUMetalDevice → _MTLDevice`;
  queue = `AGXG18GFamilyCommandQueue → IOGPUMetalCommandQueue`. Private ivars
  read live: `_deviceRef → ^{__IOGPUDevice}` (hexdumped), `_acceleratorPort`,
  `_accelID`, `_configBits`; factories `+registerDevices` and
  `+registerAcceleratorService:` found (M4 entry points). **Real GPU work
  verified**: clear-render → blit readback → `PIXEL_VERIFY: PASS` (BGRA
  191,128,64,255 exact). Open quirk: command buffers report
  `status=Error(4)` with `error=nil` despite correct, verified GPU work;
  device `headless=0`, `lowPower=0` (headless hypothesis disproved).
- **M4 (in progress)** Path-1 groundwork. Key discovery: the AGX generation
  classes (`AGXG18GDevice` / `AGXG18GFamilyDevice` /
  `AGXG18GFamilyCommandQueue` on M6) **do not exist after loading IOGPU
  alone** — Metal.framework registers them lazily during device creation.
  `AGXG18GDevice` declares exactly one method: `initWithAcceleratorPort:`
  (an override of the IOGPUMetalDevice base — which is why base-class hooks
  did not fire during `MTLCreateSystemDefaultDevice()`).
  `AGXG18GFamilyDevice` declares 255 methods (the full generation API:
  pipeline/library/accelerator-structure/tensor creation,
  `newCommandQueueWithDescriptor:`, shader-compiler access, feature
  queries); `AGXG18GFamilyCommandQueue` declares 15 (`commandBuffer*`,
  `initWithDevice:descriptor:`, counters, priorities). Class methods: 0 on
  all three — `+registerDevices` / `+registerAcceleratorService:` (base
  class only) are NOT called during device creation, so the real path runs
  through generation-level internals. Next: lazy-hook the generation
  overrides (`tools/init_trace.m` v2: poll for class registration, then
  swizzle) to capture the queue-creation sequence; dump
  `MTLIOAccelService` (the accelerator-service client referenced by the
  `_acceleratorService` ivar).

  **Progress (v2/v3 hooks, 2026-12-24)**: queue-creation sequence captured -
  `-[AGXG18GFamilyCommandQueue initWithDevice:descriptor:]` fires with
  `descClass=MTLCommandQueueDescriptorInternal` (confirms the M2 descriptor
  hypothesis end-to-end). `MTLIOAccelService` dumped: only 9 methods, the
  key one being **`initWithAcceleratorPort:deviceClass:`** (int port +
  Class) plus `acceleratorPort`/`registryID` getters and hot-unplugged
  lifecycle markers (`_wasTerminated`, `_safeEject*`). Reconstructed private
  init flow: kernel-assigned accelerator port → `MTLIOAccelService(port,
  deviceClass)` → `-[AGXG18GDevice initWithAcceleratorPort:]` → device;
  queues via `newCommandQueueWithDescriptor:` +
  `-[AGXG18GFamilyCommandQueue initWithDevice:descriptor:]`. Remaining
  unknown: who constructs MTLIOAccelService and how the port/registryID
  handshake happens (kernel IOGPU user client?). v3 adds that hook with
  dladdr-resolved native backtraces to reveal the creation chain.

  **Backtrace analysis (v3, 2026-12-24)**: both
  `-[MTLIOAccelService initWithAcceleratorPort:deviceClass:]` (port=11267,
  deviceClass=AGXG18GDevice) and `-[AGXG18GDevice initWithAcceleratorPort:]`
  (same port) fire **inside the same Metal.framework internal function**
  (Metal+0x1c48c0 / +0x1c4e44), driven through libdispatch (chain:
  Metal+0x154f0 → +0x1c50d8 → +0x1c49a4 → dispatch → +0x1c48c0). The port is
  dynamic per process (11011 → 11267 across runs): kernel-assigned per
  connection. The private bootstrap therefore lives inside Metal.framework's
  device-discovery worker, below the ObjC layer visible to runtime
  reflection. Full trace: `inventory/spike-init-trace.txt`.

  Two routes to reproduce the bootstrap without the public API:
  - **(a) IOKit handshake RE**: fishhook-rebind the IOKit entry points
    (IOServiceOpen / IOConnectCallStructMethod / …) inside Metal.framework's
    symbol pointers, run device creation, and log the exact IOKit service
    name + method selectors used to obtain the accelerator port; then
    replicate the handshake standalone. (Plain DYLD_INSERT interposition
    will not work under two-level namespace - needs pointer rebinding.)
  - **(b) Hybrid bootstrap (pragmatic)**: use Metal once to create the
    device, extract `_deviceRef` / `_acceleratorPort` / generation classes
    via runtime reflection, then drive IOGPUMetal*/AGXG18G* selectors
    directly (objc_msgSend) for all queues/encoders/submissions - the hot
    path never touches public Metal. The spike + tracer already prove
    submissions flow through `IOGPUMetalCommandQueue`.
  Decision deferred to the M4 exit gate; (b) unblocks an ICD skeleton sooner.

  **Route (b) PoC — SUCCESS (2026-12-24)**: `tools/agx_poc.m` proves the
  hybrid-bootstrap concept end-to-end (output: `inventory/poc-run.txt`;
  traced run: `inventory/poc-traced.txt`):
  - P1 bootstrap via public Metal ONCE: device class `AGXG18GDevice`;
    `_acceleratorPort` (dynamic per process: 11011/16131 observed) and
    `_deviceRef` extracted by reflection.
  - P2 **second command queue created 100% through private selectors**:
    `MTLCommandQueueDescriptorInternal` alloc/init →
    `-[AGXG18GFamilyCommandQueue alloc] initWithDevice:descriptor:` →
    instance class `AGXG18GFamilyCommandQueue` (init_trace hook fires from
    the PoC's own call path - no MTL* wrapper involved).
  - P3 command buffer via the private `commandBuffer` selector →
    `AGXG18GFamilyCommandBuffer`.
  - P4 (opt-in, `AGX_POC_ENCODE=1`) texture via private
    `newTextureWithDescriptor:` → `AGXG18GFamilyTexture`; the private
    `renderCommandEncoderWithDescriptor:` step then SIGSEGVs - the encoder
    path needs more RE and stays opt-in.
  - P5 **lifecycle discovery**: `commit` alone schedules submission
    (internally reaching `submitCommandBuffers:count:`). Manual submit
    after commit double-submits and trips
    `failed assertion _completedCallbacksDone == false` in
    `-[IOGPUMetalCommandBuffer didCompleteWithStartTime:endTime:error:]`
    (reproducible: rc=134 via `AGX_POC_MANUAL_SUBMIT=1`); submit without
    commit traps (SIGTRAP). Correct private flow = commit-only
    (rc=0, `POC_DONE`).
  - Status quirk now consistent across paths: minimal/empty command buffers
    report status=4 (Error) with a nil error object on BOTH public and
    private paths, while the M3 spike's real GPU work also returned
    status=4 with verified-correct pixels - status is unreliable for
    minimal buffers in this stack; verify via the error object + data
    readback instead.

  M4 exit-gate input: route (b) is proven for the queue/buffer/commit
  lifecycle. Remaining for a minimal ICD: encoder-level work (P4 crash RE),
  buffer/memory allocation selectors (`IOGPUMetalBuffer`/`Heap` creation),
  and the route (a) IOKit port handshake if a fully Metal-free bootstrap is
  desired.

  **P4 encoder SIGSEGV — root-caused via bisection (2026-12-24)**:

  - Crash reports (`~/Library/Logs/DiagnosticReports/agx_poc-*.ips`) pinpoint
    the fault chain: `AGXMetalG18G` frame
    `AGX::ContextCommon<AGX::HAL400::{Encoders,Classes,ObjClasses,
    DataBufferAllocator}>::newCommand(unsigned long, bool)` ← SIGSEGV, under
    `AGX::RenderContext<...>::beginRenderPass()` ←
    `-[AGXG18GFamilyRenderContext
    initWithCommandBuffer:descriptor:subEncoderIndex:framebuffer:]` ←
    `-[AGXG18GFamilyCommandBuffer renderCommandEncoderWithDescriptor:]`.
  - The generation implementation ships in `/System/Library/Extensions/
    AGXMetalG18G.bundle` (17 bundles: AGXMetal13_3, G13X, G14G/X, G15G_B0/C0,
    G15X_M1/M2, G16G_A0/B0, G16X, G17G/P/X, **G18G**, G19P). Its
    `Contents/MacOS` is EMPTY - the bundle carries GPU-runtime metallibs
    (`runtime.gen18.metallib`, `ei_rt_hal400.metallib`, `tensor.metallib`,
    `ds.binary.metallib.g18g-a0`, raytracing/vft runtimes, ...); the
    AGXMetalG18G code image itself is dyld-cache-only (nm/otool need cache
    extraction; crash-report symbols are the working map for now).
  - Bisection results: T1 (texture usage flags matched to the spike,
    RenderTarget|ShaderRead) still SEGV → flags not the cause. T1b: the raw
    descriptor IS properly defaulted by `init`
    (`_maxCommandBufferCount=64, _qosLevel=2, _devicePartition=0`) →
    descriptor hypothesis rejected. **T2 (public `[dev newCommandQueue]` +
    everything else private) = rc=0 POC_DONE**: private texture
    (AGXG18GFamilyTexture), private encoder creation
    (**AGXG18GFamilyRenderContext**), clear pass encoded via private
    selectors, commit-only submission (`inventory/poc-t2.txt`).
  - Conclusion: `[dev newCommandQueue]` performs extra queue setup that the
    bare `initWithDevice:descriptor:` skips; the command-buffer HAL context
    (ContextCommon/DataBufferAllocator) requires it. ICD stance: queue
    creation stays public-bootstrap (once per device); every hot-path object
    is private-selector-driven. Next RE step: diff ivars of a
    public-created vs bare-init queue to identify the missing setup.
  - Crash-report intel (mechanisms): submit-without-commit traps inside
    `-[IOGPUMetalCommandBuffer fillCommandBufferArgs:commandQueue:]` via
    `dispatch_group_leave.cold` (completion-group accounting); completion
    notifications flow through
    `IOGPUNotificationQueueDispatchAvailableCompletionNotifications` (mach
    message dispatch) → `-_MTLCommandQueue commandBufferDidComplete:...` →
    `-[IOGPUMetalCommandBuffer didCompleteWithStartTime:endTime:error:]`
    (where the `_completedCallbacksDone` assertion lives).
  - Resource allocator selectors mapped (`inventory/ioGPU-api-dump.txt`,
    708 lines): `newBufferWithLength:options:`,
    `newBufferWithBytes:length:options:`, `newBufferWithDescriptor:`,
    **`newBufferWithIOSurface:`**,
    `newBufferWithBytesNoCopy:length:options:deallocator:`,
    `newBufferWithLength:options:placementSparsePageSize:`,
    `newHeapWithDescriptor:`, `newCounterHeapWithDescriptor:error:`,
    `newTextureWithDescriptor:`,
    **`newTextureWithDescriptor:iosurface:plane:` (+ `:slice:` variant)**,
    `newTextureViewPoolWithDescriptor:error:`,
    `newTextureLayoutWithDescriptor:isHeapOrBufferBacked:` — the IOSurface
    entry points are the zero-copy interop handles for the windowing track.

  **P3b buffer allocation — SUCCESS (2026-12-24)**: `newBufferWithLength:
  options:` sent via objc_msgSend to the device INSTANCE allocates an
  **`AGXG18GFamilyBuffer`**; a 16-byte contents write/readback verifies
  usability (PASS, `inventory/poc-run.txt`); the traced run confirms the
  full private cycle (buffer + submit traces, rc=0). Two gotchas learned
  the hard way:
  - the selector must go to the instance, not the class (unrecognized-
    selector abort otherwise);
  - options must be plain `MTLResourceStorageModeShared`: OR-ing in
    `MTLResourceUsageRead|Write` trips `Invalid cacheMode 3` inside the
    private buffer init.
  - The assertion leaked the full private buffer ABI (13 params):
    `-[IOGPUMetalBuffer initWithDevice:pointer:length:alignment:options:
    sysMemSize:gpuAddress:gpuTag:placementSparsePageSize:
    placementSparseResidencyBytes:args:argsSize:deallocator:]` - the real
    resource-allocation entry point for the ICD.

  **Queue ivar diff — result (2026-12-24)**: public-created vs bare-init
  queues are **structurally identical**: 53 ivars each; the only meaningful
  difference is `_globalTraceObjectID` (sequential creation counter). Both
  carry the full dispatch infrastructure (`_commandQueue
  ^{__IOGPUCommandQueue=}`, `_commandQueueDispatch`,
  `_completionQueueDispatch`, `_commandQueueEventSource`,
  `_commandBufferSemaphore`, `_submittedGroup`, pending/submitted arrays +
  locks; `inventory/queue-diff.txt`, tool: `tools/agx_queue_diff.m`). The
  missing HAL setup behind the P4 SEGV is therefore NOT ObjC-visible queue
  state - it lives at the C level, most plausibly driven by descriptor
  fields the raw descriptor leaves nil (`_commitQueue`, `_completionQueue`,
  `_logState` = 0x0) or by post-init C registration the public wrapper
  performs. Next RE step: capture the public path's descriptor (hook
  `initWithDevice:descriptor:` under init_trace during
  `[dev newCommandQueue]`) and diff its fields. The ICD stance is
  unaffected: public queue bootstrap (T2) + private hot path.

  **M4 exit gate — Vulkan ICD skeleton: SUCCESS (2026-12-24)**:
  `icd/agx_icd.c` (pure C, no ARC/ObjC deps) is a user-level Vulkan ICD
  that bootstraps the private AGX stack (dlopen Metal →
  MTLCreateSystemDefaultDevice → AGXG18GDevice) and exposes it as one
  VkPhysicalDevice. Installed at `~/.local/share/vulkan/icd.d/
  agx_research.json` (no SIP change, no root). Evidence:
  `inventory/vulkaninfo-agx-icd.txt`.
  - loader-free selftest (`icd/icd_selftest.c`): full enumeration path,
    deviceName "Apple AGX (AGXG18GDevice) agx_icd skeleton", 16 GB heap,
    1 queue family (graphics|compute|transfer);
  - `VK_ICD_FILENAMES=... vulkaninfo --summary`: **rc=0**, GPU0 = the
    skeleton (vendorID 0x41475831, apiVersion 1.3.0);
  - bare `vulkaninfo --summary` (XDG discovery, no env vars): **rc=0**,
    the skeleton enumerates alongside the machine's other drivers.
  Loader-compatibility lessons (each found via crash report / loader
  warning):
  - dispatchable handles MUST be real heap pointers - the loader's
    `terminator_CreateDevice` dereferenced an integer sentinel
    (KERN_INVALID_ADDRESS at 0x41475803);
  - a manifest api_version ≥ 1.1 requires loader interface v5+ and
    `vkEnumerateInstanceVersion` (policy LDP_DRIVER_7);
  - required entrypoints the loader demands:
    `vkGetPhysicalDeviceImageFormatProperties(+2)`,
    `vkGetPhysicalDeviceSurfaceSupportKHR`.
  Scope: enumeration + properties only - no real submission yet
  (vkQueueSubmit is a no-op stub). Next ICD steps: real buffer/texture
  allocation via the mapped private selectors, command encoding through
  AGXG18GFamilyRenderContext (the T2 path), then queue submission.

  **Side discovery — KosmicKrisp already installed on this machine**:
  bare `vulkaninfo` shows GPU0 = "Apple M6", driverName **KosmicKrisp**,
  apiVersion 1.4.363, from `/opt/homebrew/lib/libvulkan_kosmickrisp.dylib`
  (ICD jsons: `/opt/homebrew/share/vulkan/icd.d/
  kosmickrisp_mesa_icd.aarch64.json` and `~/.local/share/vulkan/icd.d/
  kosmickrisp.json`). Per the Khronos_AppleICDs analysis its execution
  backend is Metal - i.e. exactly the category the direction excluded.
  It remains available as fallback/comparison; agx_icd is the direct-AGX
  binding track.

  **P6 full private execution — PASS (2026-12-24)**: with
  `AGX_POC_EXEC=1` the PoC drives the entire GPU chain through private
  selectors (public bootstrap + public queue creation only, the T2 path):
  private texture (`AGXG18GFamilyTexture`) + private buffer
  (`AGXG18GFamilyBuffer`) + command buffer + **render encoder
  (`AGXG18GFamilyRenderContext`, 185 declared methods)** clear pass +
  **blit encoder (`AGXG18GFamilyBlitContext`, 49 methods)** texture→buffer
  copy + commit + `waitUntilCompleted` → **pixel readback 191,128,64,255 =
  exact clear color → `GPU_EXEC_VERIFY: PASS`**
  (`inventory/poc-exec-run.txt`). The ICD now has a verified private
  execution template: alloc → encode → submit → readback. The API dump
  grew to 1070 lines with all generation classes mapped.

  Three RE findings from getting P6 to pass:
  - **The AGXG18GFamily* encoder classes LIE about `respondsToSelector:`**
    - both copy selectors return NO despite being declared in the method
      list (diagnostics in `inventory/poc-exec-run.txt`: responds9=0,
      responds10=0, both selectors enumerated as declared). Earlier
      "silent skips" (unended encoders → invalid command buffer →
      status=4, zero pixels) were caused by respondsToSelector guards.
      Rule: never guard encoder methods with respondsToSelector - call
      them directly; they dispatch fine.
  - **Manual `(CopyFn)objc_msgSend` casts with struct args corrupt the
    call** - the abort exception showed a garbage selector ("òåÙ").
    Fix: declare an unchecked `@protocol` view of the private method
    (`AgxBlitCopyPrivate` in `tools/agx_poc.m`) and let clang generate
    the ABI-correct message send.
  - The generation blit class declares the **9-part** texture→buffer
    selector (no `options:`); the SDK header's `options:` variant is the
    buffer→texture one. MTLOrigin/MTLSize type-encode as `{?=QQQ}`
    (24 bytes each on arm64 - NSInteger/NSUInteger fields).

  **Descriptor diff — hypothesis refuted (2026-12-24)**: init_trace now
  dumps descriptor ivars at every `initWithDevice:descriptor:` under
  `AGX_TRACE_DESC=1`; running agx_queue_diff under it captured the
  public-path and the raw descriptor: **0 field diffs** (16 vs 16 fields,
  identical incl. nil-ness; `inventory/queue-desc-diff.txt`). The
  bare-init queue's C-level gap is therefore post-init registration in
  the public `newCommandQueue` wrapper, NOT descriptor-driven.
  Consequence: the ICD keeps the public queue bootstrap (P6 proves it
  sufficient); the bare-init path stays a curiosity needing C-level
  tracing (cache-image disassembly) to fully explain.

  **ICD real execution — PASS (2026-12-24)**: `agx_icd.c` split into a
  pure-C Vulkan ABI layer + `agx_exec.m` (ObjC private-stack bridge
  carrying the P6 patterns: protocol-typed struct-arg calls, no
  respondsToSelector guards on encoder classes, commit-only lifecycle).
  Implemented: vkAllocateMemory (private `AGXG18GFamilyBuffer`,
  Shared-only options), vkMapMemory (contents), vkCreateImage (private
  `AGXG18GFamilyTexture`), vkCreateBuffer/requirements/bind, command
  pools/buffers, vkBeginCommandBuffer (private command buffer),
  vkCmdClearColorImage (private render encoder), vkCmdCopyImageToBuffer
  (private blit encoder), vkQueueSubmit (commit), vkQueueWaitIdle
  (waitUntilCompleted). The selftest drives the full path through
  standard Vulkan entry points: **pixels 191,128,64,255 exact →
  `ICD_GPU_VERIFY: PASS`** (evidence: `inventory/icd-exec-selftest.txt`).
  Real GPU work now flows through the ICD onto the private AGX stack.
  Debugging lessons:
  - ARC lifetime: msgSend results are autoreleased (+0) and the C caller
    has no autoreleasepool - the bridge must return
    `(__bridge_retained void *)obj` (+1 handoff; applied to
    new_buffer/new_texture/new_command_buffer) or pointers dangle.
  - The one blocking bug was in the TEST, not the ICD: a missing
    `commandBufferCount = 1` made the ICD honestly allocate zero command
    buffers, so `Begin(NULL)` correctly returned
    VK_ERROR_INITIALIZATION_FAILED. Runtime fprintf diagnostics located
    the silent path in two cycles.
  Scope notes: single queue family/memory type, BGRA8-unorm images only,
  no fences/semaphores, leak-by-design teardown, not thread-safe.

  **ICD compute path — PASS (2026-12-24)**: the ICD now exposes a full
  Vulkan compute flow on the private AGX stack: vkCreateShaderModule
  (SPIR-V stored, not compiled), vkCreateDescriptorPool /
  SetLayout / AllocateDescriptorSets / UpdateDescriptorSets (buffer
  bindings tracked per set), vkCreateComputePipelines, vkCmdBindPipeline,
  vkCmdBindDescriptorSets, vkCmdDispatch. Pipeline compilation goes
  through public Metal (MSL source → library →
  **AGXG18GFamilyComputePipeline**); dispatch runs on the private
  **AGXG18GFamilyComputeContext** encoder. The skeleton maps any valid
  shader module to a built-in fill kernel (SPIR-V → MSL compilation is
  out of scope, documented); the selftest verifies all 256 written bytes
  (0xC0 + (gid & 15)) after a 256-thread dispatch: **COMPUTE_VERIFY:
  PASS** alongside the P2 render PASS (evidence:
  inventory/icd-exec-selftest.txt; dump now 1160 lines).

  RE findings from the compute path:
  - **AGXG18GFamilyComputeContext declares NO single-argument
    `dispatchThreads:`** (unrecognized-selector abort) — only the
    two-MTLSize variants: `dispatchThreadgroups:threadsPerThreadgroup:`
    and `dispatchThreads:threadsPerThreadgroup:` (87 methods total).
    Vulkan vkCmdDispatch maps to
    dispatchThreadgroups(1,1,1) × threadsPerThreadgroup(x,y,z).
  - `setComputePipelineState:` and `setBuffer:offset:atIndex:` dispatch
    fine on the generation context (the crash was only at dispatch).
  - MSL library compilation via public Metal works from the ICD context
    (headless, dlopen'd dylib): AGXG18GFamilyComputePipeline created.

  **ICD Part 4 — buffer copy + fences: PASS (2026-12-24)**:
  vkCmdCopyBufferToBuffer maps to the private
  `-[AGXG18GFamilyBlitContext copyFromBuffer:sourceOffset:toBuffer:
  destinationOffset:size:]` (all-scalar args; routed through the
  protocol-typed bridge). VkFence support with skeleton semantics: the
  fence signals SYNCHRONOUSLY at vkQueueSubmit (waitUntilCompleted on
  every committed command buffer via the bridge), with the full state
  machine verified (create → NOT_READY; submit → signaled; reset →
  NOT_READY; wait on unsignaled → VK_TIMEOUT). Selftest copies a
  1024-byte CPU-written pattern buffer→buffer, byte-exact:
  **COPY_FENCE_VERIFY: PASS** (all four parts green, rc=0; evidence:
  inventory/icd-exec-selftest.txt). ICD verified surfaces now: render
  (clear+blit), compute (dispatch), buffer copy, fence sync.

  Demo track recheck (same session): SuperTux alive 4h37m, 687k frames,
  toplevels=1 — but redraw fps degraded 66 → 17. Root-caused: the CPU
  cap (affinity 0-5, confirmed still in effect on pid 3149) halves the
  cores available to llvmpipe; vmstat shows r=12-14 runnable tasks at
  us≈90% (capped llvmpipe threads queuing) + waypipe zstd threads
  (9.5k ctx/s). The 932% `ps pcpu` is the lifetime average including
  the pre-cap era. Trade-off is by design (cap exists to stop the
  773-930% CPU burn while the RTX idles); raising fps would need the
  guest GPU path (blocked: nvidia EGL wayland / zink / gamescope, see
  GPU-path investigation) or uncapping. Demo left capped and running
  as pipeline evidence.

  **GPU-demo route status (2026-12-24)**: container DNS RESOLVED -
  after the distrobox container recreation, in-container resolution
  works (DNS_OK for crates.io/mirrors). Insight: the container's
  resolv.conf still carries the systemd-resolved stub (127.0.0.53), so
  podman 6's pasta network proxy handles DNS via the host resolver;
  the earlier "container DNS failure" was most likely the host's own
  transient WiFi/resolved outage after the reboot, not the stub. A
  user-level `~/.config/containers/containers.conf` with
  `[network] dns_servers` was added anyway (harmless; not observably
  applied). Custom waypipe builds are unblocked; a baseline build was
  started in the container. waypipe wp_presentation investigation: the
  server side dispatches requests through a big (WaylandInterface,
  OPCODE) match in `tracking.rs` (WlRegistry handling ~line 1623,
  WlCompositor::create_surface ~1808); generated wp_presentation
  message code already exists in `wayland_gen.rs` (client-forwarding
  direction). A server-side advertisement patch (registry global +
  clock_id/started events + feedback objects) looks tractable (~100-200
  lines in tracking.rs) but is unattempted - next session.

  Note: end-to-end input-latency measurement for the demo is currently
  blocked by the headless Mac mini (CGEvent injection needs a routed
  display; `screencapture` also fails) - logged in the backlog.
- **M4 exit gate** Path 1 vs Path 2 go/no-go; then Vulkan ICD skeleton
  (`~/.local/share/vulkan/icd.d/*.json` — user-level, no SIP change) exposing
  a real physical device to `vulkaninfo`.
- **M5** (separate track) Linux ABI runtime for native Linux game binaries —
  does not exist anywhere; interim: steamac-style libkrun+Venus VM or remote
  waypipe (demoed).

## 7. Risks

- Private ABI instability across OS updates → pin OS version; re-run the
  scripted dumps after every update (tools are committed in `tools/`).
- Signing/validation: user-level ICD dylib + JSON in `~/.local/share/vulkan/
  icd.d/` loads without SIP changes; dlopen of private frameworks from
  unsigned dev binaries works (proven by the inventory tools). App Store
  distribution is out of scope.
- Legal: personal research on this machine only; **no push/PR/issue, no
  redistribution** (per instruction).
- Performance unknown until M3.

## 8. Parallel windowing track (working already)

- cocoa-way rootless mode: each xdg-toplevel → native NSWindow (Metal
  renderer on Apple M6).
- **Demo (2026-12-23/24)**: SuperTux 0.6.3 (Fedora 45 test host, RTX 5060) →
  waypipe server → SSH reverse tunnel over a 2.5GbE direct link to the test host →
  waypipe-darwin client (zstd) → cocoa-way native window on the Mac mini.
  Telemetry: **65.9 commits/s, 11 307 frames submitted, live_toplevels=1**;
  guest CPU 773 % (llvmpipe software GL).
- Improvement backlog:
  - waypipe-darwin builds without dmabuf/video features → forces `--no-gpu`;
    the **RTX 5060 sits idle** while the guest renders via llvmpipe. Options:
    enable dmabuf + ffmpeg video encode with a VideoToolbox decode path on
    darwin, or an NVENC-encode/VT-decode variant.
  - Headless Mac mini: `screencapture` fails ("could not create image from
    display") → rely on `cocoa-wayctl` telemetry for evidence.
  - Input-latency measurement pending (needs uinput injection on the guest or
    the wayprobe barcode harness).

### GPU-path investigation for the demo (2026-12-24, in progress)

- Fedora's `waypipe` 0.11.2 **does** include dmabuf support (binary strings
  show a `zwp_linux_dmabuf_v1` implementation); ssh mode nonetheless forces
  `--no-gpu` because waypipe-darwin lacks the dmabuf feature. Manual
  client/server mode works over the 2.5GbE direct link (zstd/zstd).
- Root cause of software rendering: under waypipe, EGL's **wayland platform
  exposes only Mesa swrast** (`eglinfo` inside the waypipe app environment:
  "EGL driver name: swrast") — the NVIDIA EGL wayland platform does not
  initialize against waypipe's advertised protocols. NVIDIA EGL *does* work
  under waypipe via the **GBM platform** (RTX 5060, GL 4.6.0 NVIDIA
  620.85.02): DRM-level access is fine; the wayland-level binding is the gap.
- Mitigation applied: demo CPU capped (`taskset -c 0-5`, `renice +10`) while
  the GPU path is investigated.
- Routes under test (all currently blocked; root causes identified):
  - mesa EGL + **zink** (GL over NVIDIA Vulkan): `vulkaninfo` inside the
    waypipe app environment DOES enumerate the RTX 5060, but zink still
    fails with `ZINK: failed to choose pdev` even with explicit
    `MESA_VK_DEVICE_SELECT=10de:2d05` — mesa 26.3's zink device filter
    rejects the NVIDIA device in this context. Needs deeper debug
    (`ZINK_DEBUG=all`) or a mesa patch; shelved.
  - **gamescope** as a nested GPU compositor under waypipe: starts and loads
    its scripts, then fails with "Your Wayland compositor does NOT support
    wp_presentation/presentation-time ... Falling back to X11" →
    `xdg_backend: Couldn't create Wayland objects. Failed to create backend.`
    Fixable in principle by patching waypipe to advertise wp_presentation
    (source at /volumes/lenovo/developer/waypipe), but that needs a waypipe
    rebuild (container DNS currently broken) — shelved.
  - Patching waypipe's dmabuf advertising so the NVIDIA EGL wayland platform
    binds at all: deepest rabbit hole; shelved.
- Decision: the demo stays software-rendered with the CPU cap above; these
  findings are recorded for a future session. The research track (M4) takes
  priority.
- Custom waypipe build deferred: distrobox container DNS broke after the host
  reboot (podman copied the systemd-resolved stub `127.0.0.53` into the
  container). Fedora's build already covers dmabuf, so the custom build was
  nice-to-have only.

## 2026-12-24: wp_presentation synthesis — direction bug fixed; native-track perf analysis

### waypipe synthesis patch (v2 architecture)
v1 bug: synthesized events were written into `dst` of the server-side FromWayland
path, which flows toward the CLIENT, not the app. weston received a malformed
registry.global event -> "invalid object 2" -> connection died -> gamescope still
rejected (never saw the global).

v2 (correct, compiles, builds on the test host in 8.4s): all synthesis on the SERVER side,
injected into the FromChannel (client->app) stream only:
- global advertisement: piggybacks the first relayed wl_registry.global event
  (syncobj-replay pattern), name 0xFFFFFFFF, version 2, gated !on_display_side
- bind (name 0xFFFFFFFF): swallowed (never forwarded), creates WpPresentation
  object, sets synth_clock_id_pending; insertion contains-guarded (idempotent)
- clock_id + presented: delivered by a process_way_msg WRAPPER after the inner
  handler returns Done, only for FromChannel on server side; pending state
  consumed only when bytes are actually written (NeedsSpace-safe)
- presented trigger: surface commit queues feedback ids into
  synth_present_pending (deduplicated); wrapper drains and emits
  CLOCK_MONOTONIC timestamps, removes the object (presented is a destructor evt)
- works with an UNPATCHED display-side client (e.g. waypipe-darwin on Mac)
  because the server synthesizes locally. NOT tested at runtime (streaming demo
  track deprioritized per user directive 2026-12-24); kept as the reference
  implementation for cocoa-way, which will need the same synthesis for
  VK_KHR_present_wait clients (gamescope, DXVK present-wait).

### Native-track performance analysis (FEX+AGX+cocoa vs DXMetal+FEX+Wine)
User question: perf difference between running LINUX games natively on Mac
(FEX + AGX Vulkan ICD + cocoa-way) vs WINDOWS games on Mac (FEX + D3DMetal +
Wine, i.e. CrossOver/GPTK/Whisky stack). Both are local execution; streaming
is explicitly out of scope.

Layer-by-layer:
1. CPU (shared, dominant): x86 games -> FEX JIT ~50-70% of native x86 CPU.
   Both tracks pay this equally for CPU-bound games -> similar fps.
   ONLY exception: ARM64-native Linux games skip FEX (~100% CPU) -> biggest
   theoretical Linux-track win (ARM64 Windows games are rare).
2. GPU API: Windows: D3D->Metal (Apple D3DMetal ~60-85% eff). Linux:
   Vulkan->AGX direct (skips D3D layer, ~90-100% theoretical); old D3D titles
   via DXVK (D3D->Vulkan ~85-95%, mature) -> architecturally one less lossy
   layer. Theoretical Linux advantage ~10-30%.
3. GPU driver: Windows: Apple Metal driver (decade of optimization: tile
   memory, compression, scheduling). Linux: reverse-engineered AGX driver —
   today a SKELETON (4 surfaces, no SPIR-V compilation -> 0 real games render).
   Even complete, driver immaturity eats most of the API-layer advantage.
4. Compatibility layer: Wine mature (5-15% overhead). Linux track has NOT
   solved "Linux binaries on macOS": VMs get virtual GPUs (no AGX access ->
   ICD useless); FEX is Linux-hosted (Darwin port = huge); no Darwin Linux
   ABI layer exists. THIS is the binding constraint, not perf.

Verdict (same Mac, GPU-bound game, Windows track = 100% baseline):
- Today: Windows track playable (~100%); Linux track = 0% (unplayable).
- Theoretical ceiling when ICD completes: Vulkan-native ~100-130%,
  D3D-via-DXVK ~90-120%, ARM64-native CPU-bound ~150-200%.
- Reality discount (driver immaturity + unresolved Linux-on-Mac env):
  expect 50-80% of theoretical for the foreseeable future.
- The CPU bottleneck is SHARED (FEX), so per-game fps differences are modest;
  the real difference today is playability, not speed.

Next steps for the native track (in impact order):
1. ICD SPIR-V compilation (SPIRV-Cross -> MSL -> MTLDevice newLibraryWithSource
   runtime compile) — without it zero real games render. Needed regardless of
   the environment decision.
2. Linux-on-Mac environment decision: research whether macOS 26
   Virtualization.framework exposes GPU/Metal to Linux VMs (determines whether
   a VM-based track can ever use AGX, or whether the native ABI path is the
   only one).
