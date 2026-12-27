#!/usr/bin/env python3
"""Slice a MTLBinaryArchive (.mtlbin) to extract the FINAL g18g machine code.

Provenance (2026-12-27): MTLBinaryArchive "persists compiled pipeline state
objects ... contains all compiled code". Serializing an archive for a device
yields a fat container (magic 0xcbfebabe — Apple's variant, NOT the standard
0xcafebabe, so `lipo` rejects it; parse manually) with two slices:
  - air64    (cputype 0x01000017): MetalLib AIR (intermediate, not final)
  - applegpu (cputype 0x01000013): Mach-O 64-bit GPU executable — THE FINAL
    g18g machine code, same Mach-O header family as
    ds.binary.metallib.g18g-a0 (cffaedfe / applegpu / filetype 13).

The applegpu slice's sections:
  __compute    -> a NESTED Mach-O (MH_MAGIC_64, applegpu) whose __text section
                  holds the compiled kernel machine code (+ __GPU_* metadata)
  __metallib   -> an MTLB container
  __descriptor / __reflection / __AIR_DATA

So: final machine code = applegpu slice -> __compute section -> nested Mach-O
-> __text section.

Usage:
  python3 g18g_extract.py <archive.mtlbin> [out_prefix]
Writes <out_prefix>_applegpu.bin, <out_prefix>_compute.bin (nested Mach-O),
and prints the __text offset/size + a hexdump.

Pair with g18g_compile.m (ObjC): it compiles MSL -> MTLBinaryArchive ->
serializeToURL, producing the .mtlbin this script slices.
"""
import struct
import sys

APPLEGPU_CPUTYPE = 0x01000013


def _sections(d, base=0):
    """Yield (segname, sectname, addr, size, offset, align) for a Mach-O at base."""
    magic = struct.unpack_from('<I', d, base)[0]
    if magic != 0xfeedfacf:
        return
    ncmds, sizeofcmds = struct.unpack_from('<II', d, base + 16)
    i = base + 32
    for _ in range(ncmds):
        cmd, cmdsize = struct.unpack_from('<II', d, i)
        if cmd == 0x19:  # LC_SEGMENT_64
            segname = d[i + 8:i + 24].rstrip(b'\0').decode()
            nsects = struct.unpack_from('<I', d, i + 64)[0]
            for s in range(nsects):
                so = i + 72 + s * 80
                sectname = d[so:so + 16].rstrip(b'\0').decode()
                seg = d[so + 16:so + 32].rstrip(b'\0').decode()
                addr, size = struct.unpack_from('<QQ', d, so + 32)
                off = struct.unpack_from('<I', d, so + 48)[0]
                yield (seg, sectname, addr, size, off, base)
        i += cmdsize


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    path = sys.argv[1]
    prefix = sys.argv[2] if len(sys.argv) > 2 else path.rsplit('.', 1)[0]
    d = open(path, 'rb').read()
    magic, count = struct.unpack('>II', d[:8])
    if magic != 0xcbfebabe:
        sys.exit('not a MTLBinaryArchive fat container (magic %#x)' % magic)
    applegpu = None
    off = 8
    for _ in range(count):
        ct, cs, o, sz, al = struct.unpack('>IIIII', d[off:off + 20])
        if ct == APPLEGPU_CPUTYPE:
            applegpu = d[o:o + sz]
        off += 20
    if applegpu is None:
        sys.exit('no applegpu slice found')
    open(prefix + '_applegpu.bin', 'wb').write(applegpu)
    print('applegpu slice: %d bytes -> %s_applegpu.bin' % (len(applegpu), prefix))

    # find __compute section in the applegpu slice
    compute = None
    for seg, sect, addr, size, soff, _ in _sections(applegpu):
        if sect == '__compute' and seg == '__TEXT':
            compute = applegpu[soff:soff + size]
            print('__compute: offset %#x size %#x' % (soff, size))
            break
    if compute is None:
        sys.exit('no __compute section')
    open(prefix + '_compute.bin', 'wb').write(compute)

    # __compute is a nested Mach-O; find its __text
    for seg, sect, addr, size, soff, _ in _sections(compute):
        if sect == '__text':
            text = compute[soff:soff + size]
            print('__text (FINAL g18g machine code): offset %#x size %#x' % (soff, size))
            print('  first 32 bytes: %s' % text[:32].hex(' '))
            open(prefix + '_text.bin', 'wb').write(text)
            print('  -> %s_text.bin' % prefix)
            break


if __name__ == '__main__':
    main()
