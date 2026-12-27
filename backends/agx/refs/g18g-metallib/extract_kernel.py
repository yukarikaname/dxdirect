#!/usr/bin/env python3
"""Extract a compiled G18G kernel's __text machine code from Apple's
runtime metallib (ds.binary.metallib.g18g-a0).

The bundle at /System/Library/Extensions/AGXMetalG18G.bundle/Contents/Resources
holds AGX shader archives:
  - ds.binary.metallib.g18g-a0 : FINAL AGX machine code (Mach-O container,
    553 kernel blobs, same ISA/unit layout as the MEM_30 shader library the
    kext executes — see NOTES-macos27-G18.md);
  - runtime.gen*.metallib, tensor.metallib, ei_rt_*, raytracing_* : AIR
    (intermediate-representation) containers with length-prefixed symbol
    tables — NOT final code;
  - Archive_release*.metallib : cafebabe fat archives.

Usage:
  python3 extract_kernel.py <kernel_name> [out.bin]
  python3 extract_kernel.py --list [filter]

kernel_inventory.json (committed next to this script) maps names to blob
offsets; this script re-parses the live bundle for the __text section.
"""
import json
import struct
import sys
from pathlib import Path

BUNDLE = Path(
    "/System/Library/Extensions/AGXMetalG18G.bundle/Contents/Resources/"
    "ds.binary.metallib.g18g-a0"
)
HERE = Path(__file__).resolve().parent


def parse_blob_sections(data: bytes, off: int):
    """Yield (sectname, segname, size, offset) for one inner Mach-O blob."""
    (_magic, _cputype, _cpusub, _filetype, ncmds, _sizeofcmds, _flags) = (
        struct.unpack_from("<IiiIIII", data, off)
    )
    p = off + 32
    for _ in range(ncmds):
        cmd, cmdsize = struct.unpack_from("<II", data, p)
        if cmd == 0x19:  # LC_SEGMENT_64
            nsects = struct.unpack_from("<I", data, p + 64)[0]
            sp = p + 72
            for _s in range(nsects):
                sectname = data[sp : sp + 16].rstrip(b"\0").decode()
                segname = data[sp + 16 : sp + 32].rstrip(b"\0").decode()
                size = struct.unpack_from("<Q", data, sp + 40)[0]
                soffset = struct.unpack_from("<I", data, sp + 48)[0]
                yield sectname, segname, size, soffset
                sp += 80
        p += cmdsize


def main() -> int:
    if len(sys.argv) < 2:
        print(__doc__)
        return 2
    data = BUNDLE.read_bytes()
    inv = json.loads((HERE / "kernel_inventory.json").read_text())

    if sys.argv[1] == "--list":
        filt = sys.argv[2].lower() if len(sys.argv) > 2 else ""
        for e in inv:
            if e["name"] and filt in e["name"].lower():
                print(f"{e['name']:48s} text={e['text_size']:#07x} off={e['off']:#x}")
        return 0

    name = sys.argv[1]
    entry = next((e for e in inv if e["name"] == name), None)
    if entry is None:
        print(f"kernel not found: {name} (try --list {name})", file=sys.stderr)
        return 1
    for sectname, segname, size, soffset in parse_blob_sections(data, entry["off"]):
        if sectname == "__text" and size:
            code = data[entry["off"] + soffset : entry["off"] + soffset + size]
            out = Path(sys.argv[2]) if len(sys.argv) > 2 else Path(f"{name}.bin")
            out.write_bytes(code)
            print(f"{name}: {len(code)} bytes -> {out}")
            return 0
    print(f"no __text section for {name}", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())