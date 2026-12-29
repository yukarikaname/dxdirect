# dxdirect

[![CI](https://github.com/yukarikaname/dxdirect/actions/workflows/ci.yml/badge.svg)](https://github.com/yukarikaname/dxdirect/actions/workflows/ci.yml)

**Direct3D 12 on macOS and Linux, Vulkan on macOS — commands go straight to
the GPU. No Metal, no Vulkan runtime, no translation API in the execution
path.**

Status: **inception** — architecture, source selection, native core skeleton,
and measured first-generation benchmarks are in place; the full graphics
surface is being built out (see [ROADMAP](docs/ROADMAP.md)).

## Why

D3D12 on macOS and Linux, and Vulkan on macOS, are all served today by
*translation*: a D3D12 call becomes a Metal or Vulkan call at runtime, and
that runtime becomes GPU commands. Every layer adds per-dispatch CPU cost and
limits what can be expressed. dxdirect removes the middle layers: one Rust
core records D3D12/Vulkan-shaped command streams and submits them **directly**
to the vendor kernel interface.

| Platform | API support | GPU path | Presentation |
|---|---|---|---|
| macOS | **D3D12, Vulkan** | Apple AGX through IOKit (`IOGPU` / `IOAccelerator`) | IOSurface, native window |
| Linux | **D3D12** | NVIDIA RM/UVM ioctls; AMD KFD/HSA; Intel DRM/GEM; Qualcomm MSM DRM (code-only, KGSL is the live Adreno path) | Wayland dmabuf |
| Android *(kernel path in place)* | **D3D12** | Vendor kernel interfaces, Vulkan-free: KGSL `/dev/kgsl-3d0` (probed live on Pixel 7 Pro), mali-kbase `/dev/mali0`, mainline PowerVR `drm/imagination` (Rogue/D-Series; proprietary `pvrsrvkm` is a separate later seam) | dma-buf |

AGX family coverage (M1–M6 / G13–G18): dynamic IORegistry discovery +
`AgxChip` parsing covers all board variants and steppings (G13G_B0, G14P,
G17X, G17P, G18G, ...). Device open/probe and BO allocation use the shared
user-client ABI across the family; the HAL300 render encoder covers
G17G/G17X/G18 (not G17P/A18 Pro, which reports HAL200); G18G capture replay
is G18-only and fails closed on other chips. Per-chip capability table in
`crates/dxd-agx/src/chip.rs` and [NOTES](backends/agx/NOTES-macos27-G18.md).

It is explicitly **not**:

- a D3D → Metal layer (DXMT, Mullion, D3DMetal),
- a D3D → Vulkan layer (DXVK, vkd3d-proton, MoltenVK),
- a Metal-execution Vulkan ICD (MoltenVK, KosmicKrisp).

Linux Vulkan is already served natively by Mesa (RADV/NVK/ANV) and is out of
scope; D3D11 is out of scope.

## Measured

Same-machine dispatch benchmarks (tiny compute kernel, doorbell → completion,
macOS 27 / M6-class hardware; full methodology in
[NOTES](backends/agx/NOTES-macos27-G18.md)):

| Workload | dxdirect | KosmicKrisp (Vulkan→Metal 4) | native Metal 4 |
|---|---|---|---|
| naive dispatch | **0.236 µs** | 124.3 µs | 95.5 µs |
| sustained (64-cb batches) | **0.611 µs** | 30.4 µs | 0.579 µs |
| deep batch (N=170) | **0.108 µs** | 0.252 µs | — |

- Sustained dispatch is at parity with native Metal 4 (0.611 vs 0.579 µs)
  with a 36–400× lower per-command-bundle CPU floor; naive and deep-batch
  dispatch run 57–99.8 % below the KosmicKrisp translation target.
- A single trap0 submission carrying 64 dispatches executes **bit-exact**
  (self-authored command streams, no Metal involvement).
- Linux/NVIDIA: bit-exact GPU execution proven through the M1L runtime
  (RTX 5060, driver 620.85.02), kernel completion within a ≤125 µs bound.

## How it works

```
Windows game (Wine, Linux+macOS)     native test harness     Vulkan apps (macOS)
                  \                          /                     /
      d3d12.dll / dxgi.dll                        libdxdirect_vk (ICD, macOS)
          (Direct3D API, command recording)       (Vulkan loader entry points)
                    \                              /
                     dxdirect core (Rust, C ABI to frontends)
             resources | command streams | synchronization | fences
                    /                     \
     shaders: DXIL/SPIR-V                   vendor backends (direct kernel submission)
     -> SPIR-V/NIR -> vendor binary         macOS:       IOKit AGX + AGX compiler
     -> pipeline state                      Linux NVIDIA: RM/UVM + NAK
                                            Linux AMD:   KFD/HSA + ACO
                                            Linux Intel: DRM/GEM + BRW
                                |
                     swapchain / present (Wayland dmabuf, IOSurface)
```

The native core is **Rust** for memory safety; only the Windows-side
D3D12/DXGI frontend is C++. **Mesa is a primary source reference**:
`spirv_to_nir`, NIR, and the vendor compiler back ends (NAK, ACO, BRW, asahi
AGX) are used/referenced as NIR → machine-code libraries — no Vulkan runtime
or Gallium driver is created by them in the execution path.

## Repository layout

```
Cargo.toml             Rust workspace (native core and backends)
crates/                dxd-core + dxd-ffi (done); dxd-agx (macOS), dxd-linux (NVIDIA/AMD/Intel/Qualcomm MSM), dxd-android (KGSL/kbase/PVR)
include/               C ABI headers (include/dxd.h)
backends/agx/          C reference/bootstrap for the AGX backend lineage: direct IOKit
                       submission path, macOS 26/27 diagnostic findings, benchmarks
research/agx-vulkan/   Frontend-lineage research: Vulkan ICD skeleton, IOGPU/Metal-stack
                       inventory, findings (bootstrap for libdxdirect_vk)
third_party/           Vendored third-party code (each with its own license/provenance)
docs/                  architecture, roadmap, frontend design
tools/                 bootstrap and test scripts
reference/             Pinned external knowledge bases — gitignored, not part of this repo
```

`backends/agx` and `research/agx-vulkan` are the same hardware seen from
opposite ends: the first answers "how do commands reach the GPU", the second
"how does a Vulkan app talk to AGX". dxdirect converges both onto one Rust
backend (`crates/dxd-agx`).

## Building

Requires a stable Rust toolchain.

```sh
cargo test --workspace      # unit tests (core semantics, vendor packet builders)
cargo check --workspace     # type-check everything

# macOS AGX hardware probes / benchmarks (examples; need real AGX hardware):
cargo test --workspace --features dxd-agx/agx-examples --no-run

# macOS AGX: author a triangle and render it on the GPU (M6/G18G):
cargo run -p dxd-agx --release --example render_template_rewrite -- --preset centered
```

CI runs tests on macOS and Linux, plus a Linux-target cross-check
([`.github/workflows/ci.yml`](.github/workflows/ci.yml)).

## Read next

1. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — layers, contracts, shader pipeline, language choice.
2. [docs/ROADMAP.md](docs/ROADMAP.md) — milestones from compute smoke test to games.
3. [docs/FRONTEND-D3D12.md](docs/FRONTEND-D3D12.md) — the D3D12/DXGI frontend build plan.

## License and third-party components

MIT — see [LICENSE](LICENSE). Copyright (c) 2026 Yukari Kaname.

This repository is **not** uniformly first-party code: it contains vendored
MIT-licensed Microsoft headers, dual-licensed reference headers, merged
in-repo research code, and documented use of third-party tooling. The full
provenance and licensing rules for every component are in
[THIRD_PARTY.md](THIRD_PARTY.md). Apple proprietary artifacts are **not**
distributed (see THIRD_PARTY.md, "Excluded proprietary artifacts").
