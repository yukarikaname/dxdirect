#!/usr/bin/env python3
"""Extract a kext from the macOS kernelcache (bvx2/LZFSE + IM4P + MH_FILESET).

The Preboot kernelcache is an IMG4/IM4P container whose payload OCTET STRING
is a raw LZFSE stream (block magic `bvx2`, end marker `bvx$`). The stream
decodes to an MH_FILESET Mach-O (0xC) holding every kext as an embedded
slice — segments scattered across the fileset image at their own file
offsets. This script:

  1. locates the payload (IM4P: OCTET STRING tag 0x04, long form, 4-byte
     length; the `bvx2` magic sits right after the header),
  2. decodes it with the reference LZFSE implementation (Homebrew `lzfse`:
     liblzfse.dylib or the CLI; NOTE the system libcompression on this
     machine is a stub — compression_encode/decode_buffer return 0 for
     every algorithm, so do NOT use it),
  3. walks the fileset's LC_FILESET_ENTRY table (cmd 0x80000035; entries
     are {cmd u32, cmdsize u32, vmaddr u64, fileoff u64, ident_off u64=0x20,
     inline ident char[]} walked by cmdsize),
  4. rebuilds a named kext as a standalone Mach-O: header + load commands
     at the kext's file offset, then each LC_SEGMENT_64's data copied to
     its ABSOLUTE fileset offset (sparse file — the section `offset`
     fields are absolute too, so otool/objdump/nm parse it directly).

Disassembling a kext's code needs the kernel section layout: code lives in
`__TEXT_EXEC,__text`, so use `objdump -d -j __text <file>` (otool -tV only
looks at `__TEXT,__text` and prints nothing).

Usage:
    python3 kcache_extract.py list                      # entry table
    python3 kcache_extract.py extract com.apple.AGXG18G
    python3 kcache_extract.py extract com.apple.iokit.IOGPUFamily

Outputs land in /tmp/kcache/ (kernelcache.dec + <Ident>.full.bin).
Requires: `brew install lzfse`.
"""
import ctypes
import glob
import os
import struct
import subprocess
import sys

KC_GLOB = "/System/Volumes/Preboot/*/boot/*/System/Library/Caches/com.apple.kernelcaches/kernelcache"
OUT_DIR = "/tmp/kcache"


def load_kernelcache():
    paths = glob.glob(KC_GLOB)
    if not paths:
        sys.exit("kernelcache not found")
    data = open(paths[0], "rb").read()
    # IM4P payload: OCTET STRING (0x04 0x84 <len:u32>) — the bvx2 magic
    # follows immediately; verify before trusting the offset.
    for probe in range(0, 0x200):
        if data[probe : probe + 2] == b"\x04\x84" and data[probe + 6 : probe + 10] == b"bvx2":
            plen = struct.unpack_from("<I", data, probe + 2)[0]
            return data[probe + 6 : probe + 6 + plen]
    sys.exit("bvx2 payload not found in the IM4P header")


def decode_lzfse(stream):
    lib_path = "/opt/homebrew/lib/liblzfse.dylib"
    if not os.path.exists(lib_path):
        sys.exit("liblzfse missing — run: brew install lzfse")
    lib = ctypes.CDLL(lib_path)
    fn = lib.lzfse_decode_buffer
    fn.restype = ctypes.c_size_t
    fn.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_void_p,
                   ctypes.c_size_t, ctypes.c_void_p]
    dst_len = len(stream) * 8
    while True:
        dst = ctypes.create_string_buffer(dst_len)
        r = fn(dst, dst_len, stream, len(stream), None)
        if r != dst_len:
            break
        dst_len *= 2
    if not 0 < r < dst_len:
        sys.exit("LZFSE decode failed (%d)" % r)
    return dst.raw[:r]


def fileset_entries(image):
    """Walk the LC_FILESET_ENTRY table; yield (ident, fileoff, vmaddr)."""
    _, _, _, filetype, ncmds, _ = struct.unpack_from("<IIIIII", image, 0)
    if filetype != 0xC:
        sys.exit("not an MH_FILESET (type %#x)" % filetype)
    i = 32
    table = None
    for _ in range(ncmds):
        cmd, cmdsize = struct.unpack_from("<II", image, i)
        if cmd == 0x80000035 and table is None:
            table = i
        i += cmdsize
    if table is None:
        sys.exit("no fileset entries")
    i = table
    while True:
        cmd, cmdsize = struct.unpack_from("<II", image, i)
        if cmd != 0x80000035 or cmdsize < 0x28:
            break
        vmaddr, fileoff = struct.unpack_from("<QQ", image, i + 8)
        ident = image[i + 0x20 : i + cmdsize].split(b"\0")[0].decode(errors="replace")
        yield ident, fileoff, vmaddr
        i += cmdsize


def kext_segments(image, kext_off):
    """LC_SEGMENT_64 list of the kext at kext_off: (name, fileoff, filesize)."""
    _, _, _, _, ncmds, sizeofcmds = struct.unpack_from("<IIIIII", image, kext_off)
    segs = []
    i = kext_off + 32
    for _ in range(ncmds):
        cmd, cmdsize = struct.unpack_from("<II", image, i)
        if cmd == 0x19:
            name = image[i + 8 : i + 24].rstrip(b"\0").decode()
            _, _, fileoff, filesize = struct.unpack_from("<QQQQ", image, i + 24)
            segs.append((name, fileoff, filesize))
        i += cmdsize
    return kext_off, 32 + sizeofcmds, segs


def extract(image, ident):
    for name, off, _ in fileset_entries(image):
        if name != ident:
            continue
        hdr_off, hdr_len, segs = kext_segments(image, off)
        out_path = os.path.join(OUT_DIR, ident.replace(".", "_") + ".full.bin")
        with open(out_path, "wb") as out:
            out.write(image[hdr_off : hdr_off + hdr_len])
            for seg, fileoff, filesize in segs:
                out.seek(fileoff)
                out.write(image[fileoff : fileoff + filesize])
        syms = subprocess.run(["nm", out_path], capture_output=True, text=True).stdout
        n = sum(1 for line in syms.splitlines() if " T " in line or " t " in line)
        print("extracted %s -> %s (%d text symbols)" % (ident, out_path, n))
        for seg, fileoff, filesize in segs:
            print("  %-14s file %#010x +%#8x" % (seg, fileoff, filesize))
        return
    sys.exit("ident %s not in the fileset" % ident)


def main():
    os.makedirs(OUT_DIR, exist_ok=True)
    cmd = sys.argv[1] if len(sys.argv) > 1 else "list"
    stream = load_kernelcache()
    image_path = os.path.join(OUT_DIR, "kernelcache.dec")
    if os.path.exists(image_path) and cmd != "force":
        image = open(image_path, "rb").read()
        print("using cached %s" % image_path)
    else:
        image = decode_lzfse(stream)
        open(image_path, "wb").write(image)
        print("decoded %d -> %d bytes" % (len(stream), len(image)))
    if cmd == "list":
        for ident, off, _ in fileset_entries(image):
            print("%-50s off=%#x" % (ident, off))
    elif cmd == "extract":
        extract(image, sys.argv[2])
    else:
        sys.exit("usage: kcache_extract.py list|extract <ident>")


if __name__ == "__main__":
    main()
