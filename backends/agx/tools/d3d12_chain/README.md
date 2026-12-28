# End-to-end D3D12-shaped comparison (the dx12->metal chain, measured)

The objective names dx12->metal specifically. A macOS Wine stack is not
feasible here (wine-stable cask disabled by Gatekeeper; no dxc/mingw in
brew; source-built Wine = hours of uncertainty on a freeze-sensitive
machine). The honest proxy, per the measurement plan:

  D3D12 app -> vkd3d-proton -> Vulkan API   [measured on the test host: Fedora 45,
                                             RTX 5060, wine-11.23 +
                                             Proton's vkd3d-proton DLLs]
  Vulkan API -> KosmicKrisp -> Metal 4      [measured on the Mac]

vkd3d-proton is OS-independent (same codebase, same Vulkan calls on
Linux and macOS), so its per-dispatch overhead measured on the test host bounds
the macOS chain's top half; the Mac's KosmicKrisp numbers bound the
bottom half. The bound:

  dx12->metal per-dispatch >= vkd3d overhead (test host) + KosmicKrisp cost (Mac)

## Files
- d3d12_bench.c — D3D12 compute bench, same 4 modes/shape as
  vk_dispatch_bench.c (o[i]=a[i]+b[i], 64 threads, 2000 dispatches).
  Cross-compile in the ndx12-ubuntu distrobox:
    dxc -T cs_6_0 -E main -Fo add.cso add.hlsl   (dxc 1.10 linux binary)
    (generate add_dxc.h from add.cso: static unsigned char add_dxil[])
    x86_64-w64-mingw32-g++ -O2 d3d12_bench.cpp -o d3d12_bench.exe -ld3d12
  (source is C; the test-host sed converts &__uuidof(X) -> IID_X for C++.)
- Run on the test HOST (not the container — no NVIDIA driver inside):
    WINEPREFIX=$HOME/d3d12pfx WINEDEBUG=-all \
    WINEDLLOVERRIDES="d3d12,d3d12core=n" wine d3d12_bench.exe
  Prefix: wineboot -u; copy Proton's vkd3d-proton DLLs
  (…/Proton - Experimental/files/lib/wine/vkd3d-proton/x86_64-windows/
  d3d12.dll + d3d12core.dll) into drive_c/windows/system32/.
- vk_dispatch_bench.c — the native Vulkan baseline (same shapes) for
  isolating vkd3d's overhead: (D3D12-via-wine cost) - (native Vulkan
  cost) = vkd3d per-dispatch overhead. Vulkan headers: /tmp/vkinc on
  test host (from the Mac's Vulkan-Headers clone); host gcc + libvulkan.

## Status (2026-12-28)
- test-host stack: wine-11.23 ✓, vkd3d-proton built from source (3.2.0,
  build f5210c14b390d2d) and deployed to the prefix ✓, dxc 1.10 ✓
  (linux), mingw-w64 13 ✓ (container), RTX 5060 + Vulkan 1.4 ✓.
- The earlier "dispatch writes are lost" symptom was a bench bug, not
  vkd3d: `ID3D12GraphicsCommandList::SetDescriptorHeaps` was never
  called, so the shader-visible UAV heap was not bound (and the typed
  buffer UAV used `R32_TYPELESS` instead of `R32_FLOAT`). Both fixed
  in `d3d12_bench.c` (also: mode 3 must not leave `list` recording when
  creating sibling lists on the same allocator, and must hold list
  references until GPU completion).
- Correctness gate passes; D3D12->vkd3d->Vulkan on RTX 5060 (2000 x
  64-thread dispatches): mode 1 54.114 us, mode 2 0.616 us/dispatch,
  mode 3 33.593 us/dispatch, mode 4 1.724 us/dispatch.
- Build on the test host: regenerate `add_dxc.h` from `add.cso`, convert
  `&__uuidof(ID3D12*)` to `IID_ID3D12*` for C++ (no `&` in C++),
  compile with `x86_64-w64-mingw32-g++ -O2 d3d12_bench.cpp -ld3d12`.
