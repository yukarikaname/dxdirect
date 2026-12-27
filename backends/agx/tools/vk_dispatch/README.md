# Vulkan->Metal translation-stack per-dispatch cost

Measures the lower half of every dx12->metal chain on macOS (DXVK+MoltenVK
and DXMT both bottom out at Metal): the per-dispatch CPU cost a translated
D3D12/Vulkan app pays through the translation stack + Metal runtime.
Workload shape mirrors the dispatch-bound surface: small compute dispatches.

MoltenVK is built from source at
<ref-repos>/dxmt-compare/MoltenVK
(cmake Release; libMoltenVK.dylib under build/MoltenVK/).

Build + run:
  glslangValidator add.comp -V --target-env vulkan1.2 -o add_comp.spv
  cc -O2 vk_dispatch_bench.c -o vk_dispatch_bench \
     -I/opt/homebrew/include -L/opt/homebrew/lib -lvulkan
  VK_ICD_FILENAMES=<moltenvk build>/moltenvk-local-icd.json ./vk_dispatch_bench add_comp.spv

The ICD json must point library_path at the built dylib (the generated one
hardcodes /usr/local/lib).

Modes: 1 per-dispatch record+submit+wait (naive game loop); 2 batched one CB;
3 pipelined sustained (the dxdirect --pipeline counterpart); 4 record-only CPU.

## KosmicKrisp (the comparison target — owner directive)

Run the SAME bench against KosmicKrisp (Vulkan->Metal 4, what the real
dx12->metal chains use):

  # brew mesa's KosmicKrisp (1.4.363):
  VK_ICD_FILENAMES=/opt/homebrew/share/vulkan/icd.d/kosmickrisp_mesa_icd.aarch64.json \
    ./vk_dispatch_bench add_comp.spv
  # or the standalone 1.4.370.0 build (ref-repos/dxmt-compare):
  VK_ICD_FILENAMES=<ref-repos>/dxmt-compare/kosmickrisp-local-icd.json \
    ./vk_dispatch_bench add_comp.spv

ALWAYS set VK_ICD_FILENAMES — an agx_icd leftover can appear in the
default scan (NOTES anomaly note) and would silently test the wrong
driver.
