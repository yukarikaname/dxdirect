# agx-vulkan-research

Research track: **run Linux games natively on macOS** via a Vulkan ICD
bound directly to Apple's private AGX stack (no Metal execution
backend), plus the supporting reverse-engineering toolchain and the
Linux-app-streaming demo track.

Status snapshot: 2026-12-24. Full narrative + evidence index:
[FINDINGS.md](FINDINGS.md). Originally a local-only research repo;
merged into dxdirect as the frontend-lineage research record (see
[THIRD_PARTY.md](../../THIRD_PARTY.md)).

## What works today

- **Vulkan ICD skeleton with real GPU execution** (`icd/`):
  user-level install (`~/.local/share/vulkan/icd.d/agx_research.json`,
  no SIP change), enumerated by `vulkaninfo` as
  "Apple AGX (AGXG18GDevice) agx_icd". Verified execution surfaces
  (selftest, all PASS):
  - P2 render: clear + blit via private AGXG18GFamily{Render,Blit}Context
    encoders → exact pixel readback
  - P3 compute: private AGXG18GFamilyComputePipeline/ComputeContext,
    256-thread dispatch → exact byte-pattern readback
  - P4: buffer→buffer copy via private blit selector + VkFence state
    machine (skeleton semantics: fences signal synchronously at submit)
- **Private-stack RE toolchain** (`tools/`): runtime class/method/ivar
  dumps (IOGPU is dyld-cache-only), DYLD tracers (submission + init
  sequence + descriptor dumps), latency PoCs.
- **Demo track**: SuperTux 0.6.3 (Fedora host "itx", RTX 5060) streamed
  via waypipe-darwin → cocoa-way native macOS windows over a 2.5GbE
  direct link (687k+ frames; software-rendered guest, CPU-capped).

## Layout

```
icd/            agx_icd.c (Vulkan ABI) + agx_exec.{h,m} (ObjC private
                bridge) + icd_selftest.c + agx_research.json + fixbuild.sh
tools/          agx_api_dump.m, agx_inventory.m/.c, agx_spike.m,
                agx_poc.m, agx_queue_diff.m, submit_tracer.m,
                init_trace.m (+ built dylibs, gitignored)
inventory/      evidence dumps: API dump (1160+ lines), traces,
                selftest outputs, queue diffs
docs/           wp_presentation_patch_plan.md (gamescope GPU-demo route)
FINDINGS.md     the running research log (read first)
```

## Build & test

```sh
# ICD (needs brew: vulkan-headers; Xcode clang)
VH=$(brew --prefix vulkan-headers)/include
clang -dynamiclib -O2 -fobjc-arc -o icd/libagx_icd.dylib \
    icd/agx_icd.c icd/agx_exec.m -I"$VH" \
    -framework Metal -framework Foundation
clang -O2 -o /tmp/icd_selftest icd/icd_selftest.c -I"$VH"
/tmp/icd_selftest icd/libagx_icd.dylib        # expect P2/P3/P4 PASS, rc=0
vulkaninfo --summary                          # expect the agx_icd device

# RE tools (any process; IOGPU loads from the dyld shared cache)
SDK=$(xcrun --show-sdk-path)
clang -o /tmp/agx_api_dump tools/agx_api_dump.m "$SDK/usr/lib/libobjc.A.tbd"
/tmp/agx_api_dump | less                       # 1160+ line class dump
clang -fobjc-arc -dynamiclib -o tools/submit_tracer.dylib \
    tools/submit_tracer.m "$SDK/usr/lib/libobjc.A.tbd"
DYLD_INSERT_LIBRARIES=tools/submit_tracer.dylib /tmp/agx_spike
```

## Key constraints (from direction)

- Merged into dxdirect (public repo); provenance and licensing:
  [THIRD_PARTY.md](../../THIRD_PARTY.md).
- No MoltenVK / KosmicKrisp as the target backend (Metal execution is
  the excluded category); direct-AGX binding is the research track.
- Code and comments in English.
- itx host access: `ssh yukari@10.10.10.2` (2.5GbE direct link; mDNS
  flaky). Dev container: `distrobox enter dev` (waypipe source at
  /volumes/lenovo/developer/waypipe).

## Next frontiers

1. wp_presentation server patch → gamescope GPU-demo route
   (docs/wp_presentation_patch_plan.md; container baseline build).
2. SPIR-V compilation path in the ICD (the turning point for real Vulkan
   apps) or Vulkan-WSI/swapchain surface.
3. Input-latency measurement harness (blocked on headless-Mac input
   injection options).
