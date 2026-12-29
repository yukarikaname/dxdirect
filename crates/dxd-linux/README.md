# dxd-linux — Linux D3D12 vendor execution layer

dxdirect's Linux line (ARCHITECTURE.md: "Direct3D 12 on macOS and Linux";
Linux = NVIDIA RM/UVM + AMD + Intel through their kernel GPU interfaces,
**no Vulkan runtime, no vkd3d-proton, no DXVK in the D3D path**).

## Layering

```
dxd-core (Backend trait, queues, descriptors)
dxd-ffi  (dxd_device_create: NvidiaRm / AmdDrm / IntelDrm / MsmDrm on Linux)
        |
   backend.rs  (LinuxBackend: dxd-core Backend over VendorDevice,
                resource tables, validated command streams, copies/
                clears over vendor memory, compute dispatch path)
        |
   vendor.rs  (VendorDevice: alloc/map/upload/load/submit/wait)
        |
   +----+---------+------------------+
   amd/           intel/             nvidia/            qualcomm/
   KFD + HSA      DRM/GEM +          RM/UVM — bridged   MSM DRM/GEM +
   packets +      execbuffer +       to the PROVEN      VM_BIND +
   ACO seam       brw CS seam        M1L runtime        submitqueue (code-only;
                                                         live Adreno path is KGSL in dxd-android)
```

## Core-facing glue (`src/backend.rs`)

`LinuxBackend` implements `dxd_core::Backend` on top of any
`VendorDevice`, and `open_backend(kind)` selects the detected vendor node
(`NvidiaRm` / `AmdDrm` / `IntelDrm`); dxd-ffi routes those backend kinds
to it on Linux. Today it provides:

- Buffers and linear textures over `alloc_gpu` / `free_gpu`; host-visible
  buffers map CPU memory on demand (`map_cpu` on first touch, paired
  `unmap_cpu` on destroy) for `write_buffer` / `read_buffer` /
  `map_buffer`; GPU addresses come from `GpuMem::gpu_va`.
- Shaders (DXBC/DXIL/SPIR-V bytes), descriptor layouts/sets, compute and
  graphics pipelines (with the full `GraphicsPipelineState`), timeline
  fences, and the same validation rules as the mock/AGX backends.
- Command execution: buffer copies/fills, buffer<->texture and
  texture->texture copies and RGBA render-target clears read/write the
  vendor memory through its CPU mapping; compute `Dispatch` compiles the
  shader through the `ProgramCompiler` seam, loads it with `load_program`,
  submits `DispatchArgs` (grid, workgroup from the compiled program's
  `local_size_*` metadata, kernargs = bound resources' GPU VAs by slot
  order) and waits (`DISPATCH_TIMEOUT`, blocking vendor wait).
- Graphics draws (`Draw` / `DrawIndexed`) are fully validated (pipeline
  kind, descriptor layout, bound render-target count/formats, index
  buffer, viewport/scissor, vertex/index buffer ranges) and remain no-ops
  until the vendor graphics packet lowering lands.

`NvidiaM1l` now owns a native RM + UVM session (`nvidia/rm.rs`,
`nvidia/uvm.rs`): card identity, client/device/subdevice,
`NV01_MEMORY_SYSTEM` allocations, `NVOS33`/`NVOS34` CPU mappings (fresh
descriptor per mapping), UVM initialization on two `/dev/nvidia-uvm`
descriptors, GPU UUID registration, an externally owned
`FERMI_VASPACE_A` registered with UVM, and per-allocation
`UVM_CREATE_EXTERNAL_RANGE` + `UVM_MAP_EXTERNAL_ALLOCATION`
(ReadWriteAtomic). It implements `alloc_gpu` / `map_cpu` / `unmap_cpu` /
`upload` / `download` / `free_gpu` over it, with real GPU VAs handed out
from the registered window and reverse-order teardown. Verified by
ignored hardware smoke tests on the RTX 5060 test host (driver 620.85.02,
including 8192 B at GPU VA `0x200000` and 65536 B at `0x202000`).
`load_program` / `submit_compute` / `wait` remain `Unsupported` until the
channel/QMD submission layer lands.

Not yet wired: a `ProgramCompiler` implementation for each vendor ISA chain
(so compute dispatch currently returns `Unsupported` on hardware),
channel/GPFIFO submission for `NvidiaM1l`, and vendor packets for
copies/clears/draws.

## Status (owner directive 2026-12-27: implement code now, verify on
borrowed hardware — no AMD/Intel cards on hand)

- Struct layouts + ioctl numbers encoded from vendored uapi headers
  (`crates/dxd-linux/uapi/`: kfd_ioctl.h, i915_drm.h, amdgpu_drm.h, xe_drm.h,
  drm.h — kernel master, fetched 2026-12-27).
- AMD: KFD open/acquire/alloc/map/free/create-queue ioctls implemented;
  HSA 64-byte dispatch packet builder + ring writer written; ACO
  compiler chain = documented seam. XREF markers on every unverified
  constant (queue types, packet header bits, aperture base, ring
  pointer placement, KFD CPU-mmap protocol).
- Intel: GEM_CREATE / EXECBUFFER2 / SYNCOBJ_CREATE/DESTROY/WAIT ioctls
  implemented; brw CS-state emission = documented seam (same chain the
  reference tree drives through Gallium; dxdirect consumes Mesa output
  directly — one less layer). XREF on struct sizes vs kernel version,
  GEM mmap protocol, batch command encodings, Xe driver path.
- NVIDIA: execution bridged to the M1L runtime (bit-exact 3x on the
  RTX 5060 test host); `nvidia/m1l.rs` encodes the proven knowledge: GB206 compute class
  0xCEC0 (B, not A/C), 4 GiB smem-window alignment, QMD 384 B
  (Qmd5_0), ABI drift 615->620 (2 structs), NV01_MEMORY_SYSTEM
  requirement, the completion-signal protocol AND its contamination
  warning (CPU-side concurrent polling of UVM signal slots is an
  observer-effect artifact — 14 ms measured, see NOTES).

## First-run verification plan (per vendor, when hardware arrives)

AMD (any GCN/RDNA card + amdgpu):
1. `Kfd::open` + ACQUIRE_VM on /dev/kfd + render node.
2. GET_PROCESS_APERTURES (encode 0x06) -> aperture base -> doorbell path.
3. Ring allocation + CPU mmap protocol (KFD mmap_offset) -> create_queue.
4. Diff hsa.rs packet offsets against ROCm's kernel_dispatch writer
   (hsa.h); fix XREFs.
5. ACO toolchain invocation against the pinned Mesa tree (reference
   build pattern: build.py `amd()` target).
6. One dispatch (constant-write kernel) + completion-signal poll;
   then bit-exact readback vs CPU model (the M1L discipline).

Intel (any Gen12+ with i915/xe):
1. Render node open + driver detection.
2. GEM mmap protocol (i915_gem_create_ext / xe) — fix XREF.
3. Batch builder: Mesa brw CS-state emission (nir_to_brw compute path)
   + MI dispatch commands + syncobj semaphore signal.
4. SYNCOBJ_WAIT completion; bit-exact readback discipline.

NVIDIA: the M1L runtime already proved the compute path on the RTX 5060
test host. The RM session (`nvidia/rm.rs`, F1h), UVM GPU VA layer
(`nvidia/uvm.rs`, F1i) and channel/GPFIFO bring-up (`nvidia/channel.rs`,
F1j — USERMODE/TSG/context/channel/compute chain, context region, token,
schedule enable; hardware-verified on the RTX 5060), the submission spine
(`nvidia/push.rs`, F1k — DMA_INCR framing, host-only semaphore-release
flight, GPPut/doorbell publication, sparse-poll completion; hardware-proven
on the RTX 5060) are ported. Queued next: QMD 384 B + NVC9C0 compute
prefix, then the NAK `ProgramCompiler` so `LinuxBackend` compute
dispatches reach the GPU.

## Relationship to the reference tree

reference/native-dx12-linux is the vendor knowledge base (its intel
backend drives the same DXIL->SPIR-V->NIR chain through Gallium; its
runtime proved the NVIDIA path). dxd-linux consumes its compiler chain
and encodes its NVIDIA findings — it does NOT link its runtime for
AMD/Intel (those paths are dxdirect-native from day one).