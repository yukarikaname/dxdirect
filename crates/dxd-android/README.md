# dxd-android — Android vendor kernel GPU interfaces (Vulkan-free)

dxdirect's Android line drives the GPU kernel driver directly through its
UAPI ioctls — no Vulkan runtime, no vendor userspace driver
(`libgsl.so` / `libGLESv2_adreno.so` / `libvulkan_*`), no translation layer.
The owner directive (ROADMAP): bypass Vulkan; target Qualcomm Adreno, ARM
Mali and PowerVR; code first, verify on borrowed hardware. First-run order:
KGSL → kbase → PVR.

## Layering

```
dxd-core (Backend trait, queues, descriptors)
dxd-ffi  (dxd_device_create: 6 AdrenoKgsl / 7 MaliKbase / 8 PowerVr)
        |
dxd-android  detect() / open() / open_backend(kind)
        |
   +----+------------+-------------------+
   kgsl.rs           kbase.rs            pvr.rs
   /dev/kgsl-3d0     /dev/mali0          /dev/dri/renderD* (powervr)
   Adreno 6xx+       CSF (arch>=10)      mainline drm/imagination
   a6xx CP + ir3     JM (arch<=9)        Rogue/D-Series VM/HWRT
        |
   dxd-linux::backend::LinuxBackend (shared resource/command-stream glue)
```

Each vendor module implements `dxd_linux::vendor::VendorDevice`. The shared
`LinuxBackend` glue lives in `crates/dxd-linux/src/backend.rs`; the FFI
routes `AdrenoKgsl` / `MaliKbase` / `PowerVr` to `dxd_android::open_backend`
and `MsmDrm` (Qualcomm Linux) to `dxd_linux::open_backend`.

## What is wired (and what is not)

| Path | Kernel ioctls | CPU alloc/map/copy | Submission | Hardware status |
|---|---|---|---|---|
| KGSL (Adreno) | open, GETPROPERTY, DRAWCTXT_CREATE/DESTROY, GPUOBJ_ALLOC/FREE/INFO/SYNC, GPUMEM_SYNC_CACHE, GPU_COMMAND, READTIMESTAMP_CTXTID, WAITTIMESTAMP_CTXTID | **yes** (`KgslDev`) | raw `submit_ib` wired; `submit_compute` = Unsupported until a6xx CP stream builder + ir3 compiler | **probed live** (see below) |
| kbase (Mali) | CSF/JM VERSION_CHECK, SET_FLAGS, GET_GPUPROPS, tracking mmap, MEM_ALLOC/FREE/SYNC, JIT_INIT (CSG/queue/tiler ioctls encoded) | yes (`KbaseDev`) | `submit_compute` = Unsupported until Panfrost NIR→CSF stream | no device (no `/dev/mali0` on probe phone) |
| PVR (`drm/imagination`) | DRM_VERSION, PVR DEV_QUERY, CREATE_BO / GET_BO_MMAP_OFFSET, VM/CONTEXT/FREE_LIST/SUBMIT_JOBS encoded | open + GPU info query only | Unsupported until D-Series stream + compiler | no device |

### Qualcomm Linux (`dxd-linux::qualcomm`, `BackendKind::MsmDrm`)

Code-only path for Android/Linux kernels that expose the upstream MSM DRM
render node instead of KGSL (`CONFIG_DRM_MSM=y`): open, GET/SET_PARAM, VM_BIND
enable, submitqueues, GEM_NEW / VM_BIND MAP / GEM_INFO / mmap, GEM_SUBMIT
with `MSM_SUBMIT_CMD_BUF` (`iova` in the IB), WAIT_FENCE, cleanup. The
live probe device (Pixel 7 Pro `alioth`, SM8250) has `CONFIG_QCOM_KGSL=y`
and `CONFIG_DRM_MSM is not set`: `/dev/dri/renderD128` there is the display
KMS node driven by `msm_drm`, not a GPU driver — so KGSL is the usable
interface on that device and MSM DRM stays code-only until a kernel with
DRM MSM GPU support is available.

### Live KGSL evidence (Pixel 7 Pro, 2026-12-29, shell uid, raw syscalls)

Device: `alioth` SM8250 / Snapdragon 870 / Adreno 650 (`Adreno650v3`),
userspace Android, KernelSU root available (`su -c`), kernel
`4.19.157-perf`, KGSL `3.14.3.1`. `/dev/kgsl-3d0` is `0666`; a static
raw-syscall probe (no NDK/libc) ran as uid 2000:

- `GETPROP_VERSION` → 3.14.3.1; `GETPROP_DEVICE_INFO` → device_id 1,
  chip_id `0x06050002`, MMU 256 KiB pages, GMEM `0x120000`
- `DRAWCTXT_CREATE` → id 13
- `GPUOBJ_ALLOC` (0x1000, `USE_CPU_MAP | align 12`) → id 2, mmapsize 0x1000
- `mmap(id << 12)` → `0x7fffff000`, CPU write `0xdeadbeef` / readback OK
- post-mmap `GPUOBJ_INFO` → `gpuaddr = 0x7fffff000` (with `USE_CPU_MAP` the
  GPU VA equals the user mapping address; pre-mmap read is 0)
- `GPUOBJ_SYNC` rc 0 (`obj_len` 24), `GPUMEM_SYNC_CACHE` rc 0,
  `GPUOBJ_FREE` rc 0, `READTIMESTAMP_CTXTID` ts 0, `DRAWCTXT_DESTROY` rc 0

`KgslDev` encodes exactly this path, plus the tinygrad-proven submission
shape (context flags `PREAMBLE | PWR_CONSTRAINT | NO_FAULT_TOLERANCE |
NO_GMEM_ALLOC | priority 8 | preempt finegrain`; one `KGSL_CMDLIST_IB`
command object in `IOCTL_KGSL_GPU_COMMAND`; wait via queued timestamp +
`WAITTIMESTAMP_CTXTID`). `/dev/dri/renderD128` from shell is `EACCES`
(`graphics_device`, root opens OK) and is not a GPU render node on this
kernel.

## Provenance and licenses

No uapi header text is vendored. Struct layouts and ioctl numbers were
re-implemented from fetched reference headers and cross-checked against C
translation units (struct sizes and `_IOC` numbers asserted in unit tests):

- KGSL: `msm_kgsl.h` from `tinygrad/tinygrad` (`extra/qcom_gpu_driver/`,
  MIT repo), lineage `linux/kgsl-3d0.h`
- kbase: `mali_kbase_ioctl.h`, `mali_kbase_csf_ioctl.h`,
  `mali_base_common_kernel.h` (ARM, `GPL-2.0 WITH Linux-syscall-note`);
  ABI facts encoded, no header text copied into the MIT tree
- PVR: `include/uapi/drm/pvr_drm.h` (`(GPL-2.0-only WITH
  Linux-syscall-note) OR MIT`, Copyright (c) 2023 Imagination Technologies
  Ltd.) and `include/uapi/drm/drm.h` (MIT)
- Submission/bring-up sequences: Mesa `freedreno` KGSL and `pan_kmod`
  `kbase_kmod.c`, tinygrad `ops_qcom.py` — knowledge references only

## Known gaps / next tasks

1. **Adreno a6xx+ CP command-stream builder + ir3 compiler**: KGSL kernel
   path is wired and probed; `submit_compute` returns `Unsupported` until
   the CP microcode stream (`CP_SET_DRAW_STATE` / `SP_CS_*` / `CP_EXEC_CS`)
   and ir3 shader compile land. First-run task on the probe phone.
2. **PowerVR architecture split**: `pvr.rs` targets the modern
   Rogue/D-Series architecture through mainline `drm/imagination`. Shipping
   Android kernels (including stock Pixel) may expose the proprietary
   `pvrsrvkm` driver instead (`/dev/pvrsrv*`); that vendor shim is a
   separate later seam, not the legacy SGX/Midgard interface.
3. **kbase 32-bit / `EXEC_VA` / fixed-address paths**: encoded in the
   ioctls, not wired into `KbaseDev` (first-run).
4. No Android cross test harness on this machine (no NDK); `cargo check
   --target aarch64-linux-android` passes and the raw-syscall probe is the
   on-device verifier.
