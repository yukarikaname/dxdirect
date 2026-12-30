# Roadmap

Scope (ADR-0003, ADR-0006): **D3D12 on macOS and Linux, Vulkan on macOS only**
(Linux Vulkan is already served natively by Mesa; D3D11 is dropped), direct-to-GPU,
Rust-first. Milestones are evidence-gated: each ends with a runnable artifact and
recorded output. No milestone claims game support without a recorded game run.

## M0 — Repository, architecture and core skeleton (done)

- Project repo `dxdirect` initialized; agx-g16 and agx-vulkan-research merged in
  (`backends/agx/`, `research/agx-vulkan/`).
- Decisions recorded: ADR-0002 (Rust core), ADR-0003 (scope); the former
  source-selection and D3D11-reinstatement ADRs were removed by ADR-0006.
- `crates/dxd-core` Rust skeleton: buffer/resource model, validated command recording,
  fence timeline, `Backend` trait, mock backend tests; `crates/dxd-ffi` C ABI with a
  passing C smoke test (`tools/test-c-abi.sh`).

## M1 — macOS AGX bring-up on this machine (G18, macOS 27)

First direct-GPU evidence on Apple Silicon:

1. Service-name probing for AGX generations (done: G13–G18; `dxd-agx::chip`
   parses every known variant/revision and `enumerate_agx_services` scans all
   `AGXAccelerator*` subclasses from the IOKit registry; per-generation
   capability matrix in `crates/dxd-agx/src/chip.rs`).
2. Fence completion: macOS 27 IOSurface `WAIT_SIGNALED_VALUE` times out; queue-side
   `WAIT_EVENT` retires correctly (done, recorded in triangle diagnostics).
3. Pixel proof: render pass must land visible pixels in an IOSurface (sentinel-prefill
   readback). **In progress** — commands retire but surfaces still read back untouched;
   investigating surface transaction/APPEND_TRANSACTION (`kIOReturnBadArgument`) and
   render-target mapping on G18.
4. Success criterion: HLSL-authored (DXIL) shader reaches an IOSurface, verified by
   readback, with no Metal and no Vulkan calls in the process.

## M1L — Linux NVIDIA compute smoke test on the RTX 5060 test host

Prove the dxil-spirv → SPIR-V → NIR → NAK → RM/UVM pipeline on our own hardware. Compile
inside a **distrobox** on the test host (Ubuntu 26.04 container), not on the Fedora host.

Status (2026-12-25):

1. ✅ CPU checks green in the distrobox (12/12; `NDX12_TEST_ROOT` must be a
   container-local root-owned dir — `/var/tmp`; `/tmp` shows as uid 65534 and
   `$HOME` as uid 1000 inside the rootless container, both failing the
   fetch-receipt ownership check for euid 0).
2. ✅ Pinned deps fetched (669 MB cache, receipt PASS) and **built** for the `rtx`
   target in ~124 s (targeted ninja/cmake: NAK/nil libs + dxil-spirv against system
   llvm-21; `deps.json` written, `BUILD_EXIT=0`). intel/amd deferred to M6.
3. Hardware vs pins: the test host GPU is **GB206 RTX 5060 = PCI 10de:2d05, SM120 (compute
   cap 12.0), driver 620.85.02 (open kernel module)**; upstream is pinned to
   **RTX 4090 = 10de:2684, SM89 (Ada), driver 615.78.08**. The pinned Mesa NAK
   **already supports Blackwell** (`sm120_instr_latencies`, `BLACKWELL_COMPUTE_A
   = 0xCDC0`, `BLACKWELL_A = 0xCD97`, Blackwell QMD paths) — the lift is gates +
   retarget, not new compiler capability.

Gate inventory for the local lift (all in the test-host checkout `~/dxdirect-ref/native-dx12-linux`):

- `backends/nvidia/runtime/native_bootstrap.py`: `host['model'].endswith('GeForce
  RTX 4090')`, `host['card']['device'] == 0x2684`, driver string must appear in
  `/proc/driver/nvidia/version`, and `abi.json`'s `probe.headers` provenance must
  equal `nvidia-open-gpu-kernel-modules <driver> export (hashes in SOURCE_LEDGER.md)`
  — so **abi.json must be regenerated from 620.85.02 headers** (probe:
  `tools/abi/nvidia_probe.c`; headers not on the test host yet — fetch the matching
  NVIDIA tag or extract from Fedora's nvidia-open source).
- `backends/nvidia/runtime/linux_backend.py`: `CARD_GPU_PROFILE` vendor/device check.
- `backends/nvidia/compiler/affine/nvidia_batch_compile.c` (+ `parallel_sort/base`):
  `nv_device_info{device_id=0x2684, chipset=0x192, sm=89, cls_compute=0xc9c0}` and
  a hard `sm != 89` guard → retarget to GB206 (`device_id=0x2d05, sm=120,
  cls_compute=0xCDC0`, warp/smem limits from nil's GB20x profile).
- Plan/admission: the bootstrap is a hash-pinned one-shot executor (`BOOTSTRAP_ENTRY_PIN`
  self-hash, interpreter/runtime/library/abi pins, admission binding, owner-GO
  evidence). A local experiment regenerates the plan from live host probes + re-pins
  after patching (the CPU-only tests show the plan dict shape). Owner GO = this
  local experiment, authorized by the machine owner.

Run + evidence plan: smallest `affine-u32` workload → GPU readback vs CPU reference
→ record driver ABI version, QMD/NAK output, completion mechanism, readback hash.
Known risk: RM/UVM ABI drift 615→620 and Blackwell QMD differences (the abi
regeneration + probe comparison surfaces both).

### M1L lift progress (2026-12-25, test-host checkout commit 845ab9f, tool: `tools/m1l-lift.py`)

Done (all CPU-side, reproducible via `podman exec -u 1000:1000 ndx12-ubuntu python3 ~/m1l-lift.py`):

1. ✅ **620.85.02 headers fetched** (codeload tarball; the Mac's git fetch hits a
   proxy sha256/sha1 mismatch, tarball works) and **abi.json regenerated**: all 73
   closure headers present, `probe.headers` → `…620.85.02 export…`. **ABI drift
   615→620 = 2 structs** (`NV_CHANNEL_GROUP_ALLOCATION_PARAMETERS` 28→32 B, new
   `hObjectError`@0; `NV_CTXSHARE_ALLOCATION_PARAMETERS` 12→16 B), **0 constants** —
   both sit on the channel-allocation path, so runtime blob builders must be checked.
2. ✅ Gates patched: bootstrap model/device (`RTX 5060`/`0x2d05`), `CARD_GPU_PROFILE`,
   and the *actually linked* compiler entry `dxil_shared/compile.c` (its own `main`;
   `nvidia_batch_compile.c`'s main is GC'd as `legacy_spirv_main`) via `NDX12_SM=120`
   → `device_id=0x2d05, cls_compute=0xCDC0`; QMD buffer made adaptive.
3. ✅ Re-pin chain: `ABI_SHA` constants (replacement_inputs/mapping_flags), 54
   `@PACKAGE@` entries of `runtime_inputs.json`; **libndxwords.so rebuild is
   byte-identical to the upstream pin** (`a60ddcb4…`, 13848 B).
4. ✅ **SM120 compile green**: `affine_u32.hlsl` → DXC → DXIL reader → NIR → NAK:
   960 B code, 60 instrs, 24 GPRs, 0 spills, real Blackwell NAK IR (`shf.l`/`iadd3`/
   `isetp` + delay annotations). SM89 regression still green.
5. ⚠️ **Blackwell QMD = 384 B vs Ada 256 B** (`nak_qmd_size_B` via `Qmd5_0`) — the
   upstream fixed 256 B buffer would have silently failed; adaptive buffer caught it.

6. ✅ **Full pinned pipeline green** (test-host commit 6a04236, tool:
   `tools/m1l-build-pipeline.py`): `build.py --targets rtx` →
   `{"status": "OFFLINE_BUILD_CPU_VERIFIED", "gpu": "NOT_RUN"}` on the lifted
   tree. Required re-pinning `sources.lock.json` + `tools/runtime/templates.json`
   and canonicalizing abi.json to the installer's `encode()` form (indent=2,
   sort_keys — otherwise `repin_json` re-encoding changes the hash and the
   installed `ABI_SHA` binding breaks). SM89 artifacts rebuild **byte-identical
   to the upstream pins** — the rebuilt toolchain is deterministic.

7. ✅ **Blackwell runtime wiring CPU-verified** (test-host commit 594d0ba, tool:
   `tools/m1l-runtime-blackwell.py` + `tools/qmd-blackwell-table.py`): full
   `build.py --targets rtx` → `OFFLINE_BUILD_CPU_VERIFIED` with the Blackwell
   path live — Qmd5_0 seed validation (major=5, QMD_TYPE=GRID_CTA, group 0x1f,
   SHIFTED4/6 program+cbuffer addresses) against the installed 384 B artifact,
   compare_affine sm120 branch, CDC0 push class, 960 B/384 B profile check in
   verify.py (normal + optimized). Field table extracted from the pinned Mesa
   (`clcdc0qmd.h` @ d1e369d8) with semantics cross-checked against `nak/qmd.rs`
   macros; all NVC9C0 push method addresses verified identical in NVCDC0.
   Installer quirks handled: templates artifact rows must mirror build.py's
   receipt serialization; `inspect_affine` has a second hidden 256 B check;
   repin_json makes package-level stale artifact hashes self-heal at install.

8. ✅✅ **M1L GPU READBACK PROOF** (test-host commit c0c7ed0): the full native path
   executed on the real RTX 5060 and the output is **bit-exact vs the CPU
   reference** — 128/128 words match `affine_reference.expected()`; official
   `native_bootstrap.py --execute` reached phase CLOSED / owners 0 with the
   evidence bundle committed (identity.json, bootstrap-events.json,
   control.bin, input/output/guard slot images). Tool chain:
   `tools/m1l-lift.py` → `tools/m1l-runtime-blackwell.py` →
   `tools/m1l-plan-builder.py` (+ `m1l-exec-harness.py`, `m1l-alloc-probe.py`).

   620.85.02/GB206 driver discoveries (each a documented LOCAL M1L patch):
   - compute class **BLACKWELL_COMPUTE_B 0xCEC0** (g_gpu_class_list.c: GB206
     uses B, not A); ADA_COMPUTE_A and BLACKWELL_COMPUTE_A → NOT_SUPPORTED
   - shader shared-memory window must be **4GB-aligned on Hopper+** (NVK:
     `1ULL<<32`); Ada's 0xfe000000 → Xid 69 at SET_SHADER_SHARED_MEMORY_WINDOW_B
   - **NV01_MEMORY_SYSTEM** required (LOCAL_USER → INVALID_ARGUMENT 0x1F)
   - GET_CTX_BUFFER_INFO denied (0x1B) → REPORTED_TOTAL_SIZE region profile
   - map replies normalized (MAPPING_DIRECT + CACHING CACHED); arena map
     identity aligned with the M1 layer's discipline (handles+length only)
   - GSP-RM updates USERD GPGet/GPPut lazily → ring checks accept observed
   - kernel 7.3 statx st_dev ≠ maps major:minor → libndxwords image check
     relaxed to inode+path+RX
   - rm_arena.py carries its own ABI_SHA (missed by the first re-pin pass)

Landed in dxd-linux (F1h): native RM session (`nvidia/rm.rs`) — card
identity, client/device/subdevice, `NV01_MEMORY_SYSTEM`, `NVOS33`/`NVOS34`
per-mapping-descriptor CPU maps — wired into `NvidiaM1l` for
alloc/map/upload/download/free; hardware smoke test passed on the RTX 5060
host (driver 620.85.02).

Landed in dxd-linux (F1i): native UVM layer (`nvidia/uvm.rs`) — UVM
initialize + MM initialize on two `/dev/nvidia-uvm` descriptors, GPU UUID
via `NVOS54` `NV2080_CTRL_CMD_GPU_GET_GID_INFO`, `UVM_REGISTER_GPU`,
externally owned `FERMI_VASPACE_A` + `UVM_REGISTER_GPU_VASPACE`,
`UVM_CREATE_EXTERNAL_RANGE` / `UVM_MAP_EXTERNAL_ALLOCATION` / `UVM_FREE`
with `ReadWriteAtomic` mappings, and reverse teardown. `NvidiaM1l` brings
UVM up in `open`, hands out real GPU VAs from the registered window and
maps every allocation. Hardware smoke test passed on the RTX 5060 host:
8192 B at `0x200000`, 65536 B at `0x202000`, upload/download and free.

Landed in dxd-linux (F1j): native channel/GPFIFO bring-up
(`nvidia/channel.rs`, `nvidia/mod.rs`) — the full proven object chain:
`TURING_USERMODE_A` (doorbell at usermode+0x90, USERD `GPGet`/`GPPut` at
0x88/0x8c), `KEPLER_CHANNEL_GROUP_A` + `FERMI_CONTEXT_SHARE_A` under the
VASpace, `AMPERE_CHANNEL_GPFIFO_A` (8-entry ring, USERD memory,
`0x01000040` flag word, `subDeviceId = 1 << slot`), compute GR 0xCEC0
under the channel, `GET_CTX_BUFFER_SIZE` → 2 MiB-rounded region +
`UVM_REGISTER_CHANNEL`, work submit token and `GPFIFO_SCHEDULE` enable.
`bring_up_channel` / `tear_down_channel` with stepwise rollback and
poisoning discipline. Hardware smoke passed on the RTX 5060 host: region
62,914,560 B (identical to the reference probe), token 0x40000010, USERD
empty, clean teardown — no engine work published.

Landed in dxd-linux (F1k): native submission spine (`nvidia/push.rs`,
`nvidia/mod.rs`) — DMA_INCR framing + host method fields pinned to the
620 field tables; host-only semaphore-release pushbuffer (MEMBAR + L2
invalidate + 32-bit RELEASE/WFI); `publish_semaphore_release` (pushbuffer
+ ring entry + monotonic GPPut + doorbell with the submit token, in the
proven order) and `wait_completion` (sparse 1 ms poll, wedge on timeout).
Hardware proof on the RTX 5060 host: the GPU retired the flight within
1 s — `GPGet=0 GPPut=1`, confirming the lazy GSP-RM USERD update and the
semaphore slot as the completion signal.

Remaining for M1L execution (next increment):

- dxd-linux compute path: QMD 384 B + NVC9C0 compute prefix (SET_OBJECT
  0xCEC0, 4 GiB-aligned shader windows, SEND_PCAS_A/B) on top of the F1k
  spine; `load_program`/`submit_compute`/`wait` still return `Unsupported`.
  Then wire a NAK `ProgramCompiler` for `LinuxBackend` so a compute
  `Dispatch` reaches the GPU.
- Graphics: vendor 3D class / graphics packet lowering for `Draw` /
  `DrawIndexed` (currently validated no-ops) toward the first D3D12 triangle.

## M2 — First D3D12 triangles (+ macOS Vulkan triangle) on direct GPU

Status (2026-12-29), macOS AGX track:
- ✅ M1: dxdirect renders a native triangle on M6/G18G (`render_session`
  replays the captured G18G setup; GPU-verified `00 00 ff ff`). The render
  setup sequence IS the program (NOTES).
- ✅ M2 encode foundation: `render/` (G17/G18 TA+fragment descriptor encoder,
  oracle-verified) + `render/author.rs` (dxdirect authors its OWN render-pass
  descriptors from authored parameters — 512×512, offline-tested, distinct
  from the captured triangle).
- ✅ M2 method-1 template rewrite (`render_template.rs`, 44 setup calls, 26
  classified regions, no cross-region VAs) + synthetic render-stream
  assembler (`render_stream.rs` rebuilds both captured G18G streams
  byte-for-byte: 0x7d0 B long / 0x8c B short, section layout pinned in NOTES).
- ✅ **M2 method-1 GPU proof** (2026-12-29): dxdirect AUTHORS its own triangle
  geometry on M6/G18G — rewriting only the vertex payload changes the rendered
  8x8 view exactly as authored (fullscreen 64/64 red, centered 8, corner 6 +
  cleared center). Output view decoded (8x8 BGRA8 at OutputHeap +0x200, clear
  `00 00 00 ff`, triangle `00 00 ff ff`); uniform probe negative (color baked
  in the captured fragment program). Example `render_template_rewrite`.
- ✅ M1–M6 family map: `chip.rs` + dynamic IOKit scan (G13–G18, all known
  variants); open/probe + BO alloc shared ABI across family; HAL300 render
  gated to G17G/X + G18 (G17P/A18 Pro reports HAL200); G18G capture replay
  gated to G18 with `UnsupportedChip` fail-closed. G13–G16/G17P command-stream
  encoders (HAL_LEGACY/HAL200) are still open — no Rust encoder yet.
- ✅ **M2 shader-authoring chain GPU-PROVEN** (2026-12-30): all three stages
  execute authored machine code on the M6 render path — compute (trap0
  bit-exact), **VS** (authored half-triangle geometry lands pixel-exact;
  agx3c's VS unit is byte-isomorphic to the captured one: rld prefix,
  uvsw words, clr and the ldimm 1.0f colour constant all identical), and
  **FS with linked colour epilog** (authored `vec4(0,1,0,1)` paints GREEN
  64/64; fcoord FS paints the hardware gl_FragCoord spatial pattern).
  agx3c `--fs-epilog` (epilog NIR via agx_nir_fs_epilog + secondary/
  no-preamble compile + gate-aware byte link; `no_stop` main fall-through;
  `--no-promote` for capture injection) and `--fs-epilog` GPU proofs in
  NOTES "AUTHORED FRAGMENT/VERTEX SHADER EXECUTES". Root causes of the
  old "paints nothing" era: main kept its terminal `end` (halted before
  the epilog) and a pixel program exiting without a tile transaction
  never resolves.
- ✅ M2.5 ICD: vulkaninfo enumerates "dxdirect G18G"; compute execution
  through vkQueueSubmit (trap0 + bit-exact verify in-submit); memory/
  buffer roundtrips; in-process agx3c shader compile selftest.
- ✅ macOS GPU user-client API surface fully decoded offline (2026-12-30):
  60-selector IOGPUDeviceUserClient table + 14 traps + AGX device-info
  methods 0x100..0x112; NO selector takes render commands for
  unprivileged clients (architecture B confirmed); parseSegmentList is
  a stub — the real submit entry is processCommandBuffer with three
  shmem ids (NOTES). The M2 wall is now precisely: the AGXG18G-side
  consumer of the app-level stream regions (agxk_3d_*) and/or the
  NEW_RESOURCE heap/view authoring layer.
- ✅ **M2 resource-management layer: first parameters GPU-proven**
  (2026-12-30): the differential-capture method (metal_tri2.m env-sized
  variants; every capture keeps the identical 29-region layout) +
  one-shot GPU probes located and PROVED the live carriers: RT
  dimensions (shmem#2 0x104d98000 +0x60c/+0x610 → 4x4 fcoord gradient),
  clear color (res.13 0x104dbc000 +0x470 float4 → green background),
  pixel format (res.13 +0x622: 0xc6 BGRA8 ↔ 0xe4 RGBA8 → red→blue
  channel swap), vertex geometry (heap +0x800), shader code (library
  slots — FS green 64/64, VS half-triangle). One frame carried
  dxdirect-authored size+clear+geometry; the full parameter set is byte
  patches. Productized as `RenderTemplate::set_rt_size /
  set_clear_color / set_pixel_format` (+ existing `set_heap_vertices`),
  fail-closed on carrier identity, roundtrip-tested. Also decoded: the
  complete user-client API surface (60 selectors + 14 traps), the
  kext-side kernel-command grammar (u64 typed header + 192B HWKC +
  2512B render record — kext-internal, never captured), and the
  dump-diff proof that rebuilt execution records never land in
  user-visible memory (the authoring surface IS setup + resources).
- ⏭️ M2 next layer: viewport/scissor + MSAA/depth carriers; resolve-layout
  byte (res.13 +0x624) encoding; then fully-synthesized setup sequences
  (author all 44 calls from scratch — the dynamic-draw path) and the
  ICD graphics objects (VkImage/RenderPass/Framebuffer/Pipeline) on the
  template engine. Each is GPU-dependent and sizable.
- Measured dispatch-layer goal already met meanwhile: dxdirect-authored is
  ~60x over the dx12→metal translation stack and ~5% over native Metal 4 at
  matched K (NOTES scorecard). A game demo needs M2-complete + M3 (Vulkan ICD).

Two parallel tracks:

- **macOS AGX**: port `backends/agx` knowledge into the Rust AGX backend; build Mesa's
  NIR → AGX compiler as a library on macOS; D3D12 (DXIL) clear+draw triangles and a
  Vulkan compute/triangle through `libdxdirect_vk`; pixel-verify via readback.
- **Linux NVIDIA**: bridge the D3D12 frontend onto the M1L backend;
  clear + draw a triangle into a buffer. (No Vulkan work on Linux — Mesa serves it.)

Success criterion: HLSL shaders (DXIL from D3D12) reach a readback
buffer or screen through dxdirect on each platform, and on macOS a Vulkan SPIR-V shader
does too via the ICD — no Metal, no Vulkan runtime in the D3D path (verified via
`DYLD_PRINT_LIBRARIES`/`ltrace`).

## M2.5 — macOS Vulkan ICD productization

- Fold `research/agx-vulkan` into `libdxdirect_vk` over the shared Rust AGX backend.
- `vulkaninfo` enumerates the device; compute fill + verified readback; then render
  passes, graphics pipeline, swapchain via IOSurface/cocoa-way.
- No MoltenVK, KosmicKrisp or Metal in the process; verify with `DYLD_PRINT_LIBRARIES`.

## M3 — D3D12 feature completion (both OSes)

- D3D12: vertex/index buffers, descriptors/root signatures, draw/draw-indexed, pipeline
  state objects, fences, timeline semaphores; input assembler, constant buffers,
  textures/samplers, render targets/depth, blend/raster/depth state, SRV/UAV,
  map/dirty regions.
- Linux Wayland swapchain and macOS IOSurface swapchain.
- Run simple D3D12 samples under Wine on both OSes (Wine D3D test functions as
  the conformance baseline); macOS Vulkan conformance subset passes.

## M4 — Real D3D12/Vulkan games and apps

- The D3D12 frontend path (command lists/allocators/queues, descriptor heaps, PSO
  caching, shader cache for DXIL).
- First real games: a D3D12 title on Linux NVIDIA and macOS AGX; a
  Vulkan title on macOS via the ICD.
- **Primary macOS target (2026-12-29): Minecraft Java Edition.** Mojang is
  moving Java from OpenGL to **Vulkan** (26.2-snapshot-1 experimental renderer,
  26.3 "graphic API" option, summer-2026 switch). Its Vulkan renderer emits
  SPIR-V, so the chain is Minecraft → `libdxdirect_vk` ICD → SPIR-V→NIR→AGX →
  direct AGX submit. This makes the NIR→AGX shader compiler (M2 prerequisite)
  the critical path; see NOTES "shader-authoring frontier".

## M4.5 — Wine game validation (gated on M2/M3)

Gated: only after dxdirect's D3D12/Vulkan path (no Metal) works under Wine.

- Precompiled Wine for macOS; test game: any D3D12 title that launches under
  Wine (community setups as needed).
- Compare against DX12/Vulkan→Metal translation stacks (e.g. DXVK+MoltenVK,
  DXMT/Mullion — external projects, not vendored) on the same machine.

## M5 — Performance baseline and comparison

- Compare on identical hardware/workloads:
  - dxdirect direct backend,
  - DXMT/Mullion on Metal (macOS) and DXVK/vkd3d-proton on Vulkan (Linux),
  - MoltenVK/KosmicKrisp for Vulkan on macOS, Mesa Vulkan on Linux,
  - native Windows where available.
- Measure CPU frame time (submission/validation), GPU time, shader compile time, memory.

## M6 — AMD / Intel Linux backends and polish

- AMD: direct DRM/AMDGPU submission (radeonsi/ACO as source reference and stepping stone).
- Intel: Iris/BRW stepping stone, then direct.
- macOS: present, resize, vsync, multi-threaded command recording.

## Immediate next actions

Status 2026-12-26 (see `backends/agx/NOTES-macos27-G18.md` for the full mechanism
log). The macOS AGX path went from "render-pass hang" to **real GPU execution in
pure Rust**:

1. [M1] **Native TRAP0 path fully cracked and ported to Rust** (`crates/dxd-agx`):
   - BO allocation via sel-0x09 (root-caused the kIOReturnIPCError: IOConnectCallMethod's
     struct counts are `size_t`, not u32);
   - pure-Rust replay of the captured add-compute (PASS 5/5, ~40 ms/run): queue
     bring-up, VA learning, resource restores, trap0 {2,1,0,cb0,cb1};
   - dxdirect-controlled execution: own input data, CDM thread-count words,
     **single-byte shader opcode rewrites** (fadd↔fmul↔ffma, located by
     m6_add/m6_mul/m6_sub/m6_fma/m6_copy capture diffs), **GPU-proven binding
     redirection** (rid = resource_rid + byte offset), persistent
     `NativeSession` with multiple leak-free dispatches;
   - **AgxBackend executes real GPU copies** (region-staged, chunked to the
     16 KiB budget, host fallback for denormal/-0/NaN payloads and oversizes).
   Remaining M1 frontiers: bind fresh large resources (rid latches at first
   creation; parent/cookie semantics open), author whole kernels (full G18G
   instruction encoding), then the graphics spine (VDM/render passes) and the
   legacy TRAP4 render stall.

   Graphics-spine update (2026-12-28): the G17/G18-era render encode side is
   now IN TREE — `crates/dxd-agx/src/render/` adapts the public asahi Linux
   M5 graphics backend (aurora-silicon/linux @ e50ba38; MIT / GPL-OR-MIT,
   attribution in THIRD_PARTY.md): `G17pRenderParameters` + the oracle-
   verified 73/89-write TA/fragment register programs + the M5 82/90-write
   remap + the 0x9c0/0x2240 firmware descriptor builders + the verified
   256x256 reference triangle profile and descriptor-graph layout. 15 offline
   tests pin register counts, descriptor sizes/boundaries and the profile.
   G18 (M6) reports the same HAL300 command stream as M5 (asahi uapi), so
   this is the encode side the native submission path needs; wiring the
   descriptor graph into G18G queue publication (and the G18 graphics-scratch
   deltas) is the next increment toward triangle pixels.

   M1 LANDED (2026-12-28): dxdirect's own native path renders the triangle.
   `crates/dxd-agx/src/{cap.rs,render_session.rs}` parse the G18G capture
   (`refs/tri_m6.cap`) and replay it through dxdirect's IOKit bindings —
   setup calls with VA learning, 26 resource-region restores, trap-aux
   descriptors, TRAP0 submit, expected-output poll. The ignored test
   `dxdirect_renders_the_g18g_triangle` PASSES on this M6/G18G (BGRA red
   `00 00 ff ff`, 0.16 s, compute path green after — no wedge). First
   dxdirect-native graphics execution on macOS. Remaining Mac work: M2 full
   pipeline (VS/PS, MRT, depth/stencil, textures), M3 Vulkan ICD, then the
   measured head-to-head.
2. [M1L] test host: distrobox deps installed; Native-DX12-Linux CPU checks green
   (12/12); pinned deps built for `rtx`; next: lift the 4090 gate to the RTX
   5060 (SM120), compute readback.
3. [Core] Descriptor/binding model + textures + graphics command stream
   done; frontend F0–F1f green (COM classes, D3D12CreateDevice, ABI v3.1–v3.4,
   real RS parsing, RTV/DSV, full graphics PSO lowering state, viewport/
   scissor commands, clear, IA views, indexed draw, Reset; mock + AGX
   validation end-to-end, clears materialized on AGX). `dxd_device_create
   (DXD_BACKEND_AGX)` opens the real GPU on macOS; C ABI test round-trips a
   buffer through real AGX memory. Next: actual hardware execution for real
   triangle pixels (AGX render pipeline + shader injection; Linux `Backend`
   over the vendor layer) and then wire Wine's d3d12.

## Linux vendor expansion — owner directive 2026-12-27: support NVIDIA + AMD + Intel simultaneously

Owner directive: the Linux D3D12 backend must support NVIDIA, AMD and Intel
(not NVIDIA-only indefinitely). Reality check recorded up front:

- **Hardware**: the test host has ONLY the RTX 5060 (lspci: one VGA, GB206; no AMD/Intel
  iGPU). The Mac is Apple silicon. We have NO AMD/Intel GPU on hand — device
  validation for those vendors needs borrowed/remote hardware or trusting
  reference data. Stated plainly, not hidden.
- **NDX12 reference maturity** (reference/native-dx12-linux, v0.1.9):
  NVIDIA = the only qualified execution path (community benchmarks + our M1L
  bit-exact readback). AMD = CPU-side checks only (144-line RadeonSI adapter;
  "AMD GPU benchmark has not yet been qualified"; "Full AMD frontend and
  device execution have not been qualified"). Intel = early Iris Xe exploration
  (966-line Gallium/Iris backend; "does not yet include a qualified Intel GPU
  performance benchmark"; "does not establish GPU execution"). So the
  vendor-specific kernel-interface work for AMD/Intel is OURS to build, using
  Mesa as the compiler reference (ACO for AMD, brw/ANV-NIR for Intel) and
  NDX12's scaffolds as starting points, not as proven code.
- **Plan** (same lift pattern M1L proved on NVIDIA: gates + retarget + ABI
  re-pin + exec-harness):
  1. NVIDIA first (in progress): M1L timed harness on the test host → head-to-head vs
     NDX12 benchmark v0.1.9 on the same RTX 5060.
  2. AMD: KFD (amdgpu compute queues via /dev/kfd — a clean userspace HSA
     interface, unlike NVIDIA's RM ioctl maze) + ACO (NIR→AMDGPU ISA).
     Compile-and-execute affine smoke test when AMD hardware is available.
  3. Intel: i915/xe DRM exec + Mesa NIR→brw. Same smoke-test pattern.
  4. The dxdirect execution discipline (pre-encoded streams, batched
     submits, zero per-dispatch API processing — the proven Mac win) lives
     ABOVE the vendor layer and applies to all three vendors unchanged;
     each vendor backend is only "how to talk to that kernel".
- **NVK relationship** (recorded per owner question): we do NOT run through
  NVK/Mesa's Vulkan stack — we sit one layer below it (direct RM/UVM), while
  sharing the same NAK-level compiler code and driver-ABI knowledge. Going
  via NVK would re-add a translation layer and re-join the category we beat.

## Android — owner directive 2026-12-27: bypass Vulkan, direct vendor kernel GPU interfaces

Owner directive: add Android support to the roadmap — BYPASS VULKAN,
targeting PowerVR (Pixel 11's GPU, per owner), Qualcomm (Adreno) and
MediaTek (Mali). Same philosophy as the Linux line: dxdirect's
execution discipline sits on vendor kernel interfaces; no Vulkan
runtime in the path.

### Vendor kernel interfaces (all three have OPEN kernel drivers)
| Vendor | Kernel interface | Compiler/ISA reference | Status |
|---|---|---|---|
| Qualcomm (Adreno) | KGSL — /dev/kgsl-3d0, uapi lineage include/uapi/linux/kgsl-3d0.h; a6xx+ command streams. Linux kernels with `CONFIG_DRM_MSM=y` expose the upstream MSM DRM render node instead (`dxd-linux::qualcomm`, `BackendKind::MsmDrm`). | Mesa freedreno: ir3 compiler + KGSL/MSM submission code (open) | **KGSL implemented + probed live on Pixel 7 Pro**; MSM DRM implemented code-only; CP stream builder + ir3 compiler pending |
| PowerVR (Pixel 11) | Mainline `drm/imagination` (`/dev/dri/renderD*`, DRM driver `powervr`): modern Rogue/D-Series VM/HWRT/free-list architecture, **not** legacy SGX/Midgard ioctls. Android stock kernels may still ship the proprietary `pvrsrvkm` driver (`/dev/pvrsrv*`); that shim is a separate later seam. | PowerVR ISA docs + Imagination open tooling (least public of the three) | owner-designated Pixel 11 target; `pvr_drm.h` UAPI encoded, open + GPU-info query wired, VM/BO/service paths pending first-run |
| MediaTek (Mali) | ARM open mali-kbase (/dev/mali0); CSF command-stream queues (arch >= 10) and JM job slots (arch <= 9) | Panfrost/PanVK NIR chain (Valhall CSF; NIR is the shared intermediate) | `kbase` UAPI encoded + CPU alloc/map wired; CSF/JM stream builder pending first-run |

### Architecture
- New crate `crates/dxd-android` (pattern of crates/dxd-linux): vendor
  modules kgsl / pvr / kbase, each implementing the vendor execution
  surface (dxd-linux's VendorDevice trait shape, or dxd-core's Backend
  directly once the glue layer lands).
- Shader chain: DXIL -> SPIR-V (dxil-spirv, pinned) -> NIR -> vendor ISA
  (ir3 for Adreno; PowerVR compiler for PVR; Panfrost-style NIR->CSF
  output for Mali). Same shape as the Linux line's ACO/brw seams.
- The precondition for "bypass Vulkan" holds for all three: open
  kernel drivers exist (KGSL upstream, PVR KMD open-sourced by
  Imagination, mali-kbase open-sourced by ARM).

### Implementation status (2026-12-29)
- `crates/dxd-android` landed: `kgsl.rs`, `kbase.rs`, `pvr.rs` encode the
  uapis (ioctl numbers + struct sizes C-checked against fetched headers),
  `KgslDev` / `KbaseDev` / `PvrDev` implement `dxd_linux::vendor::VendorDevice`
  and share `LinuxBackend`; `dxd-ffi` routes `DXD_BACKEND_ADRENO_KGSL = 6`,
  `DXD_BACKEND_MALI_KBASE = 7`, `DXD_BACKEND_POWERVR = 8` to
  `dxd_android::open_backend`, and `DXD_BACKEND_MSM_DRM = 5` to
  `dxd_linux::open_backend`.
- Qualcomm Linux MSM DRM (`dxd-linux::qualcomm::msm`): code-only path for
  kernels enabling `CONFIG_DRM_MSM` (open, params, VM_BIND, submitqueues,
  GEM_NEW + VM_BIND MAP + GEM_INFO + mmap, GEM_SUBMIT with `MSM_SUBMIT_CMD_BUF`,
  WAIT_FENCE). Turnip/freedreno is **not** a runtime dependency: it is used
  only as KGSL ioctl-sequence + ir3 compiler knowledge.
- Live probe (Pixel 7 Pro `alioth`, SM8250 / Snapdragon 870 / Adreno 650,
  kernel `4.19.157-perf`, Android userspace, KernelSU root available):
  `CONFIG_QCOM_KGSL=y`, `# CONFIG_DRM_MSM is not set`; `/dev/kgsl-3d0`
  `0666`, `/sys/class/kgsl/kgsl-3d0/gpu_model` = `Adreno650v3`;
  `/dev/dri/renderD128` is driven by `msm_drm` (display KMS node, not a GPU
  driver; shell open EACCES, root open OK). Raw-syscall probe as uid 2000:
  KGSL 3.14.3.1, device_id 1, chip_id 0x06050002, MMU 256 KiB pages, GMEM
  0x120000, DRAWCTXT_CREATE → 13, GPUOBJ_ALLOC(USE_CPU_MAP) + mmap + CPU
  readback OK, post-mmap GPUOBJ_INFO gpuaddr == user mapping address,
  GPUOBJ_SYNC / GPUMEM_SYNC_CACHE / GPUOBJ_FREE / READTIMESTAMP /
  DRAWCTXT_DESTROY all rc 0. `/dev/mali*` absent.
- Next on-device step (needs the borrowed phone again): build the a6xx CP
  command stream + ir3 compute path on KGSL, bit-exact readback vs CPU.

### Verification plan (hardware required)
- Probe phone has only KGSL; mali-kbase and PVR remain code-only until
  borrowed hardware with `/dev/mali0` or a `powervr` render node is on hand.
- First-run order (documentation density): KGSL (Adreno) -> mali-kbase
  (Mali) -> PVR (PowerVR; least public documentation, highest risk).
- Bit-exact readback vs CPU model is the acceptance gate, same
  discipline as M1L on NVIDIA.

### Why this line exists
The end goal (Windows D3D12 programs on Android — the Winlator-class
compatibility story) needs a Vulkan-free D3D12 execution foundation;
and dxdirect's direct-execution discipline (proven on Mac: 0.108-0.6
us/dispatch, 57-99.8% below the translation stacks) is vendor-agnostic
by design — Android vendors plug into the same core.
