# dxd-linux — Linux D3D12 vendor execution layer

dxdirect's Linux line (ARCHITECTURE.md: "Direct3D 12 on macOS and Linux";
Linux = NVIDIA RM/UVM + AMD + Intel through their kernel GPU interfaces,
**no Vulkan runtime, no vkd3d-proton, no DXVK in the D3D path**).

## Layering

```
dxd-core (Backend trait, queues, descriptors)   <- glue: next layer, after hardware verification
        |
   vendor.rs  (VendorDevice: alloc/map/upload/load/submit/wait)
        |
   +----+---------+------------------+
   amd/           intel/             nvidia/
   KFD + HSA      DRM/GEM +          RM/UVM — bridged to the
   packets +      execbuffer +       PROVEN M1L runtime;
   ACO seam       brw CS seam        knowledge encoded in m1l.rs
```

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
- NVIDIA: execution bridged to the M1L runtime (bit-exact 3x on itx);
  `nvidia/m1l.rs` encodes the proven knowledge: GB206 compute class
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

NVIDIA: already proven via M1L (itx); the native RM/UVM backend is a
follow-up starting from m1l.rs constants.

## Relationship to the reference tree

reference/native-dx12-linux is the vendor knowledge base (its intel
backend drives the same DXIL->SPIR-V->NIR chain through Gallium; its
runtime proved the NVIDIA path). dxd-linux consumes its compiler chain
and encodes its NVIDIA findings — it does NOT link its runtime for
AMD/Intel (those paths are dxdirect-native from day one).