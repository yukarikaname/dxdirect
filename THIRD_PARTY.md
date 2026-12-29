# Third-party components and provenance

This repository is licensed MIT (see [LICENSE](LICENSE)), but it is **not**
uniformly "all our own code". This file lists every component with a
different origin, its license/provenance status, and the rules that apply
to it.

## Vendored code

| Path | Origin | License | Status |
|---|---|---|---|
| `third_party/directx-headers/` | [microsoft/DirectX-Headers](https://github.com/microsoft/DirectX-Headers) @ `364a2f4` | MIT (own `LICENSE` + `PROVENANCE.md`) | Vendored, compliant as-is |
| `backends/agx/refs/asahi_drm.h` | asahi Linux UAPI (`aurora-silicon/linux`, `include/uapi/drm/asahi_drm.h`) | MIT **or** GPL-2.0-only (dual; SPDX header in file) | Reference copy, dual-licensed → MIT-compatible; not compiled into dxdirect |

## Encode-only uapi references (no header text vendored)

| Path | Origin | License | Status |
|---|---|---|---|
| `crates/dxd-linux/src/qualcomm/msm.rs` | `include/uapi/drm/msm_drm.h` + `drm.h` (torvalds/linux), Mesa freedreno KGSL/MSM knowledge | MIT (msm_drm.h, drm.h) | Structs/ioctls re-encoded in own Rust (ABI facts); no header text copied |
| `crates/dxd-android/src/kgsl.rs` | `msm_kgsl.h` from `tinygrad/tinygrad` (`extra/qcom_gpu_driver/`, KGSL uapi lineage), tinygrad `ops_qcom.py` sequence knowledge | MIT repo (uapi header lineage) | Structs/ioctls re-encoded; no header text copied; probe-verified on Pixel 7 Pro |
| `crates/dxd-android/src/kbase.rs` | ARM `mali_kbase_ioctl.h`, `mali_kbase_csf_ioctl.h`, `mali_base_common_kernel.h`; Mesa pan_kmod `kbase_kmod.c` knowledge | Headers `GPL-2.0 WITH Linux-syscall-note` (uapi); Mesa MIT | ABI facts re-encoded in own Rust, no header text copied into the MIT tree; knowledge-reference use only |
| `crates/dxd-android/src/pvr.rs` | `include/uapi/drm/pvr_drm.h` (Copyright (c) 2023 Imagination Technologies Ltd.) + `drm.h` | `(GPL-2.0-only WITH Linux-syscall-note) OR MIT`; drm.h MIT | Structs/ioctls re-encoded; no header text copied |

## Adapted code

| Path | Origin | License | Status |
|---|---|---|---|
| `crates/dxd-agx/src/render/` | asahi Linux M5 graphics backend ([aurora-silicon/linux](https://github.com/aurora-silicon/linux) @ `e50ba38b24140fc0751b811ea093c8f843bcec76`): `drivers/gpu/drm/asahi/m5/render_desc.rs` (GPL-2.0-only **OR** MIT), `drivers/gpu/drm/asahi/m5/render.rs` (MIT), `drivers/gpu/drm/asahi/m5/resources/graphics_job.rs` (GPL-2.0-only **OR** MIT — constants/profile only) | Dual-licensed → used under the **MIT** option | Adapted into dxdirect (visibility/docs adapted, kernel plumbing dropped); per-file SPDX headers kept at the top of each source file. The upstream files remain under their original licenses; this adaptation is MIT per the dual-license grant |

## Merged in-repo research code (same owner, different repos)

| Path | Origin | Notes |
|---|---|---|
| `backends/agx/` | The owner's `agx-g16` sandbox ("A sandbox for exploring the M4 GPU"), merged as the backend-lineage reference | Original README + credits kept in `backends/agx/README.md`. The reverse-engineering *method* credits third parties (Alyssa Rosenzweig's asahi blog series, Mesa's asahi driver) — those are references/inspiration, no code copied from them. No external LICENSE file applies: the code is the owner's own work |
| `research/agx-vulkan/` | The owner's `agx-vulkan-research` local-only research repo, merged as the frontend-lineage research record | Same ownership; the original "local-only" status is superseded by this merge |

## External tools used to produce data (not vendored)

| Tool | Origin | Relation to this repo |
|---|---|---|
| `applegpu` | [allbilly/applegpu](https://github.com/allbilly/applegpu) (upstream: dougallj/applegpu) | **No license declared**: the upstream repository contains no LICENSE/COPYING file (GitHub API reports `license: null`; verified 2026-12-27). Earlier notes calling it "MIT-style" were an unverified assumption and are corrected here. It is used strictly as a *tool* on the research machine (rebuilt locally from source for our own use); **no applegpu code is vendored or redistributed in this repository** |

## Recorded GPU data (captures) — provenance

The files `backends/agx/refs/*.cap` and `backends/agx/refs/m6_fill_stream23.bin`
are **recordings made on the owner's own machine** (macOS 27.3, M6 /
AGXG18G), produced by running applegpu's capture tooling
(`iokit_capture.dylib` + sample harnesses) against *our own test
dispatches* (add/mul/fill/tri compute samples and our own command
streams):

- Content: GPU command-stream verb structures, uniform/window records and
  memory images of those workloads — protocol-level data captured from
  live GPU memory. **Not Apple-compiled code, not Apple binaries, not
  Apple shader source.** (`m6_fill_stream23.bin` is 32 KiB of which only
  the first 256 bytes are non-zero: command words + small window records;
  see NOTES "Stream structure note".)
- Why redistributed: they are the primary evidence for the reverse-
  engineered submission format and are embedded (`include_bytes!`) as
  reference payloads in `crates/dxd-agx` (`backend.rs`, examples).
- Residual risk acknowledged: the recorded verb grammar encodes
  observations of a proprietary interface; the files are kept for
  interoperability research, consistent with the notes' position.

## Toolchain dependencies (built out-of-tree, MIT)

The shader-compile path (`tools/agx3c`) links, at build time, static
libraries from out-of-tree checkouts — nothing is vendored into this repo:

- **Mesa** (MIT), `gitlab.freedesktop.org/mesa/mesa`, checked out at
  `ref-repos/mesa`. NIR, the SPIR-V frontend (vtn), and utility libraries.
- **aurora-silicon/mesa** (MIT, a Mesa fork), branch `aurora-wip`, the
  same checkout's `aurora` remote. The AGX3 compiler
  (`src/aurora/compiler`: isel/pack/compose/encode for G15–G18) and the
  AGX2/AGX3b/AGX3c/AGX3d ISA tables. Their G17G/G18G native witness corpus
  (`src/aurora/compiler/test/native/g18g`, Apple-compiler machine code) is
  used as an offline decode oracle only; it is not redistributed here.

Both are MIT and compatible with this tree. When dxdirect later adapts
code from either (e.g. descriptor lowering for the Vulkan ICD), the copied
files will carry their MIT headers and be listed here with provenance.

Full license texts for every linked third-party component live in
[`THIRD_PARTY_LICENSES/`](THIRD_PARTY_LICENSES/): `mesa-mit.txt` (Mesa +
aurora-silicon fork, with component copyright notes),
`spirv-tools-khronos.txt` (Apache-2.0), `zstd.txt` (BSD terms of the
BSD/GPL dual license). Any distributed dxdirect binary that statically
links these must ship that directory alongside it.

## Excluded proprietary artifacts

| Artifact | Status |
|---|---|
| Compiled AGX machine code extracted from Apple's `AGXMetalG18G.bundle` (`backends/agx/refs/g18g-metallib/*.bin`) | **Proprietary Apple output — not distributed.** The extraction tool (`extract_kernel.py`) and our kernel inventory metadata stay in the repo; the extracted `.bin` files are gitignored and exist only as local research evidence. See `backends/agx/refs/g18g-metallib/README.md` |

## Gitignored reference trees (knowledge sources, not code sources)

`reference/` holds pinned external checkouts used as *knowledge bases*
(Native-DX12-Linux — GPL-3.0-or-later; vkd3d-proton; dxpk; etc.). They are
deliberately excluded from this repository.

**Licensing rule:** anything read from `reference/` may inform *knowledge*
(interface shapes, protocol semantics, measured behavior), but **GPL or
otherwise incompatible code must not be copied into this MIT tree** without
an explicit license decision. Where `docs/ARCHITECTURE.md` says "borrow",
it means borrowing design knowledge and re-implementing, not copying code.

## Apple-adjacent material in notes

`backends/agx/NOTES-macos27-G18.md` documents reverse-engineering findings
about Apple's private GPU stack (interfaces, command formats, timings).
These are factual observations recorded for interoperability research; no
Apple code or binaries are distributed with them.
