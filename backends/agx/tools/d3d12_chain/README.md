# End-to-end D3D12-shaped comparison (the dx12->metal chain, measured)

The objective names dx12->metal specifically. A macOS Wine stack is not
feasible here (wine-stable cask disabled by Gatekeeper; no dxc/mingw in
brew; source-built Wine = hours of uncertainty on a freeze-sensitive
machine). The honest proxy, per the measurement plan:

  D3D12 app -> vkd3d-proton -> Vulkan API   [measured on itx: Fedora 45,
                                             RTX 5060, wine-11.23 +
                                             Proton's vkd3d-proton DLLs]
  Vulkan API -> KosmicKrisp -> Metal 4      [measured on the Mac]

vkd3d-proton is OS-independent (same codebase, same Vulkan calls on
Linux and macOS), so its per-dispatch overhead measured on itx bounds
the macOS chain's top half; the Mac's KosmicKrisp numbers bound the
bottom half. The bound:

  dx12->metal per-dispatch >= vkd3d overhead (itx) + KosmicKrisp cost (Mac)

## Files
- d3d12_bench.c — D3D12 compute bench, same 4 modes/shape as
  vk_dispatch_bench.c (o[i]=a[i]+b[i], 64 threads, 2000 dispatches).
  Cross-compile in the ndx12-ubuntu distrobox:
    dxc -T cs_6_0 -E main -Fo add.cso add.hlsl   (dxc 1.10 linux binary)
    (generate add_dxc.h from add.cso: static unsigned char add_dxil[])
    x86_64-w64-mingw32-g++ -O2 d3d12_bench.cpp -o d3d12_bench.exe -ld3d12
  (source is C; the itx sed converts &__uuidof(X) -> IID_X for C++.)
- Run on the itx HOST (not the container — no NVIDIA driver inside):
    WINEPREFIX=$HOME/d3d12pfx WINEDEBUG=-all \
    WINEDLLOVERRIDES="d3d12,d3d12core=n" wine d3d12_bench.exe
  Prefix: wineboot -u; copy Proton's vkd3d-proton DLLs
  (…/Proton - Experimental/files/lib/wine/vkd3d-proton/x86_64-windows/
  d3d12.dll + d3d12core.dll) into drive_c/windows/system32/.
- vk_dispatch_bench.c — the native Vulkan baseline (same shapes) for
  isolating vkd3d's overhead: (D3D12-via-wine cost) - (native Vulkan
  cost) = vkd3d per-dispatch overhead. Vulkan headers: /tmp/vkinc on
  itx (from the Mac's Vulkan-Headers clone); host gcc + libvulkan.

## Status (2026-12-27)
- itx stack: wine-11.23 ✓, Proton vkd3d DLLs ✓, dxc 1.10 ✓ (linux),
  mingw-w64 13 ✓ (container), RTX 5060 + Vulkan 1.4 loader ✓ (host).
- d3d12_bench.exe BUILDS and vkd3d-proton initializes fully on it
  (device caps: "DX Ultimate supported!"; RTX 5060 found). Buffer
  creation fixed (SampleDesc.Count=1 required by vkd3d validation).
- REMAINING: the correctness gate (one dispatch, O[0] must be 2.0)
  read 0.0 — fix candidate applied (descriptor-range APPEND -> 0 for
  the first range; richer diagnostics printing O[0..7]); itx went
  unreachable (ssh banner timeout) before the retest. Resume: rebuild,
  rerun, then modes 1-4, then the native Vulkan baseline subtraction.
