# g18g-metallib: extraction tooling and inventory (no Apple binaries)

This directory documents the analysis of Apple's compiled AGX shader
archive (`AGXMetalG18G.bundle` on macOS system volumes):

- `extract_kernel.py` — our tool that pulls a compiled kernel's `__text`
  machine code out of Apple's runtime metallib (`ds.binary.metallib.g18g-a0`).
- `kernel_inventory.json` — our metadata index of extracted kernels
  (names, sizes, offsets), used by the NOTES analysis.

The extracted `.bin` files themselves are **compiled Apple GPU machine
code** (proprietary Apple output). They are **not** part of this
repository: they are gitignored and kept only as local research evidence
on the machine that produced them. See `THIRD_PARTY.md` at the repository
root for the full provenance statement.