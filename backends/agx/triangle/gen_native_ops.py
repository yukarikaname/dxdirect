#!/usr/bin/env python3
"""Generate the dxdirect-native replay data tables from the applegpu
capture tooling.

Imports the generated standalone (m6_add_standalone.py, produced by
cap2standalone.py from m6_add.cap — a live Metal add-compute capture on
this M6/macOS 27.3 machine) and its cap file, then emits:

  native_ops_data.h / native_ops_data.c — the op sequence (selector +
  scalars + struct_in bytes + expected rc + learning offsets), the memory
  ops (resource contents + expected output), and the trap parameters.

The C replayer (native_replay.c) executes these with the same VA learning
and patching the Python replay does: after each sel-0x09 call it maps
captured OUT gpu_va/gpu_va2 ranges to live ones; struct inputs and memory
contents get every u64 remapped. Rids are deterministic per fresh
connection (verified), so handle references need no patching.

TRAP_AUX descriptor ops are dropped: the replay experiments proved the
descriptor blocks are decorative (all five fields zero individually still
PASS), so the C replayer supplies zeroed 48-byte blocks.

Usage:
  # default: the m6_add pipeline (standalone decode cross-check)
  python3 gen_native_ops.py
  # raw mode: build the tables straight from the .cap events (no standalone
  # dependency — for captures without a cap2standalone workload profile,
  # e.g. m6_batch). Validated byte-identical against the committed m6_add
  # tables. --drop-sel omits teardown selectors (e.g. 0x11,0x08).
  python3 gen_native_ops.py --cap /path/m6_batch.cap --raw \
      --drop-sel 0x11,0x08 --prefix native_ops_batch_data
"""
import argparse
import importlib.util
import os
import struct
import sys
from pathlib import Path

# applegpu's experimental/ tools live OUTSIDE this repo (upstream has no
# license declaration — used as a tool only, see THIRD_PARTY.md). Point
# APPLEGPU_EXP at your checkout, e.g. ~/ref-repos/applegpu-main/experimental
EXP = Path(os.environ.get('APPLEGPU_EXP', ''))
if not EXP or not EXP.is_dir():
    sys.exit('set APPLEGPU_EXP to applegpu\'s experimental/ directory (see THIRD_PARTY.md)')
OUT = Path(__file__).resolve().parent

sys.path.insert(0, str(EXP))
from cap_format import load_events, CapOpen  # noqa: E402

ap = argparse.ArgumentParser(description=__doc__,
                             formatter_class=argparse.RawDescriptionHelpFormatter)
ap.add_argument('--cap', default=str(EXP / 'm6_add.cap'),
                help='capture file (default: the m6_add capture)')
ap.add_argument('--standalone', default='/tmp/m6_add_standalone.py',
                help='cap2standalone output for cross-check (standalone mode)')
ap.add_argument('--raw', action='store_true',
                help='build tables directly from cap events (no standalone)')
ap.add_argument('--drop-sel', default='',
                help='comma-separated hex selectors to omit (teardown calls)')
ap.add_argument('--prefix', default='native_ops_data',
                help='output file prefix (native_ops_data -> .h/.c)')
args = ap.parse_args()

drop_sels = {int(s, 16) for s in args.drop_sel.split(',') if s.strip()}
cap_path = Path(args.cap)

events = [e for e in load_events(cap_path) if not isinstance(e, CapOpen)]

calls, mems, steps = [], [], []
blob_defs = []  # (cname, bytes)
trap = None


def emit_blob(name, data):
    cname = f'{name}_{len(blob_defs)}'
    blob_defs.append((cname, data))
    return cname


if args.raw:
    # Raw mode: cap_format events are the source of truth. Field mapping is
    # the same decode the standalone does (validated: raw mode reproduces
    # the committed m6_add tables byte-for-byte).
    for ev in events:
        tname = type(ev).__name__
        if tname == 'CapCall':
            if ev.selector in drop_sels:
                continue
            sin = ev.struct_in or b''
            steps.append(('C', len(calls)))
            cap8 = cap16 = cap0x28 = cap0 = 0
            capsz = 0
            cs = ev.cap_struct or b''
            if len(cs) >= 0x30:
                cap8 = struct.unpack_from('<Q', cs, 8)[0]
                cap16 = struct.unpack_from('<Q', cs, 16)[0]
                cap0x28 = struct.unpack_from('<Q', cs, 0x28)[0]
            if len(cs) >= 12:
                cap0 = struct.unpack_from('<Q', cs, 0)[0]
                capsz = struct.unpack_from('<I', cs, 8)[0]
            assert len(ev.scal_in) <= 4
            sc = list(ev.scal_in) + [0] * (4 - len(ev.scal_in))
            calls.append(dict(
                selector=ev.selector, n_scalars=len(ev.scal_in), scalars=sc,
                sin_blob=emit_blob('SIN', sin) if sin else None, sin_len=len(sin),
                sout_sz=ev.struct_out_sz, rc=ev.expected_rc,
                cap8=cap8, cap16=cap16, cap0x28=cap0x28, cap0=cap0, capsz=capsz,
            ))
        elif tname == 'CapMemory':
            if ev.kind == 2:  # TRAP_AUX — decorative, skipped by design
                continue
            data = ev.data or b''
            steps.append(('M', len(mems)))
            mems.append(dict(kind=ev.kind, address=ev.address,
                             data_blob=emit_blob('MEM', data), size=len(data)))
        elif tname == 'CapTrap':
            steps.append(('T', 0))
            snap = ev.snap or b''
            assert len(snap) >= 8
            # p4_offset is p4 RELATIVE to the snap buffer (p3), matching the
            # standalone's TrapOp.p4_offset (m6_add: 6158590484-6158590352=132).
            trap = dict(p2=ev.p2, p4=ev.p4 - ev.p3,
                        rtype=struct.unpack_from('<I', snap, 0)[0],
                        flags=struct.unpack_from('<I', snap, 4)[0])
        else:
            raise AssertionError(f'unexpected event {tname}')
else:
    spec = importlib.util.spec_from_file_location('standalone', args.standalone)
    sa = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(sa)
    ops = sa.OPS
    assert len(events) == len(ops), f'event/op mismatch: {len(events)} vs {len(ops)}'

    for ev, op in zip(events, ops):
        tname = type(op).__name__
        if tname == 'CallOp':
            assert ev.selector == op.selector, f'selector mismatch {ev.selector:#x} vs {op.selector:#x}'
            sin = op.pack_struct_in() or b''
            steps.append(('C', len(calls)))
            cap8 = cap16 = cap0x28 = cap0 = 0
            capsz = 0
            cs = ev.cap_struct or b''
            if len(cs) >= 0x30:
                cap8 = struct.unpack_from('<Q', cs, 8)[0]
                cap16 = struct.unpack_from('<Q', cs, 16)[0]
                cap0x28 = struct.unpack_from('<Q', cs, 0x28)[0]
            if len(cs) >= 12:
                cap0 = struct.unpack_from('<Q', cs, 0)[0]
                capsz = struct.unpack_from('<I', cs, 8)[0]
            sc = list(op.scalars) + [0] * (4 - len(op.scalars))
            assert len(op.scalars) <= 4
            calls.append(dict(
                selector=op.selector, n_scalars=len(op.scalars), scalars=sc,
                sin_blob=emit_blob('SIN', sin) if sin else None, sin_len=len(sin),
                sout_sz=op.struct_out_sz, rc=op.expected_rc,
                cap8=cap8, cap16=cap16, cap0x28=cap0x28, cap0=cap0, capsz=capsz,
            ))
        elif tname == 'MemoryOp':
            if op.kind == 2:  # TRAP_AUX — decorative, skipped by design
                continue
            data = op.bytes()
            assert len(data) == op.size
            steps.append(('M', len(mems)))
            mems.append(dict(kind=op.kind, address=op.address,
                             data_blob=emit_blob('MEM', data), size=op.size))
        elif tname == 'TrapOp':
            steps.append(('T', 0))
            trap = dict(p2=op.p2, p4=op.p4_offset,
                        rtype=op.snap.record_type, flags=op.snap.submit_flags)
        else:
            raise AssertionError(f'unexpected op {tname}')

assert trap is not None, 'capture contains no trap'

# ---- emit ----
guard = args.prefix.upper() + '_H'
h = [f'#ifndef {guard}', f'#define {guard}', '',
     '#include <stdint.h>', '#include <stddef.h>', '',
     f'/* Generated by gen_native_ops.py from the {cap_path.name} capture',
     ' * (live Metal compute, macOS 27.3/M6). Do not edit by hand. */', '',
     'typedef struct NativeCall {',
     '  uint32_t selector;',
     '  uint32_t n_scalars;',
     '  uint64_t scalars[4];',
     '  const uint8_t *struct_in;',
     '  uint32_t struct_in_len;',
     '  uint32_t struct_out_sz;',
     '  uint32_t expected_rc;',
     '  uint64_t cap8;    /* captured OUT +0x08 (gpu_va) — learn range base */',
     '  uint64_t cap16;   /* captured OUT +0x10 (gpu_va2) — learn exact map */',
     '  uint64_t cap0x28; /* captured OUT +0x28 — range size */',
     '  uint64_t cap0;    /* captured OUT +0x00 — shmem map (sel 0x0e) */',
     '  uint32_t capsz;   /* captured OUT +0x08 u32 — shmem size */',
     '} NativeCall;', '',
     'typedef struct NativeMem {',
     '  uint32_t kind;   /* 1 = resource content, 3 = expected output */',
     '  uint32_t _pad;',
     '  uint64_t address; /* captured VA to remap+write (resource) or poll (expected) */',
     '  const uint8_t *data;',
     '  uint32_t size;',
     '} NativeMem;', '',
     'typedef struct NativeTrap {',
     '  uint32_t p2;          /* snap size (0x40) */',
     '  uint32_t p4_offset;   /* p4 = snap_buf + this */',
     '  uint32_t record_type;',
     '  uint32_t submit_flags;',
     '} NativeTrap;', '',
     'typedef struct NativeStep { uint8_t kind; uint8_t _pad[3]; uint32_t index; } NativeStep;', '',
     'extern const NativeCall NATIVE_CALLS[];',
     'extern const size_t NATIVE_CALLS_N;',
     'extern const NativeMem NATIVE_MEMS[];',
     'extern const size_t NATIVE_MEMS_N;',
     'extern const NativeTrap NATIVE_TRAP;',
     'extern const NativeStep NATIVE_STEPS[];',
     'extern const size_t NATIVE_STEPS_N;', '',
     '#endif']

c = ['/* Generated by gen_native_ops.py — see native_ops_data.h. */',
     '#include "native_ops_data.h"', '']

for cname, data in blob_defs:
    c.append(f'static const uint8_t {cname}[{len(data)}] = {{')
    for i in range(0, len(data), 16):
        chunk = data[i:i + 16]
        c.append('  ' + ','.join(str(b) for b in chunk) + ',')
    c.append('};')
    c.append('')

c.append('const size_t NATIVE_CALLS_N = ' + str(len(calls)) + ';')
c.append('const NativeCall NATIVE_CALLS[] = {')
for i, cl in enumerate(calls):
    c.append(f'  /* {i}: sel={cl["selector"]:#04x} */')
    c.append('  {' + f'{cl["selector"]}, {cl["n_scalars"]}, {{' +
             ','.join(str(s) for s in cl['scalars']) + '},' +
             (f'{cl["sin_blob"]}, ' if cl['sin_blob'] else 'NULL, 0,') +
             (f'{cl["sin_len"]}, ' if cl['sin_blob'] else '') +
             f'{cl["sout_sz"]}, {cl["rc"]}, {cl["cap8"]}, {cl["cap16"]}, '
             f'{cl["cap0x28"]}, {cl["cap0"]}, {cl["capsz"]}' + '},')
c.append('};')
c.append('')
c.append('const size_t NATIVE_MEMS_N = ' + str(len(mems)) + ';')
c.append('const NativeMem NATIVE_MEMS[] = {')
for m in mems:
    c.append(f'  {{{m["kind"]}, 0, {m["address"]}, {m["data_blob"]}, {m["size"]}}},')
c.append('};')
c.append('')
c.append(f'const NativeTrap NATIVE_TRAP = {{{trap["p2"]}, {trap["p4"]}, '
         f'{trap["rtype"]}, {trap["flags"]}}};')
c.append('')
c.append('const size_t NATIVE_STEPS_N = ' + str(len(steps)) + ';')
c.append('const NativeStep NATIVE_STEPS[] = {')
for kind, idx in steps:
    c.append(f"  {{'{kind}', {{0}}, {idx}}},")
c.append('};')
c.append('')

(OUT / f'{args.prefix}.h').write_text('\n'.join(h) + '\n')
(OUT / f'{args.prefix}.c').write_text('\n'.join(c) + '\n')
print(f'wrote {args.prefix}.h/.c: {len(calls)} calls, {len(mems)} mems, '
      f'{len(steps)} steps, {sum(len(d) for _, d in blob_defs)} data bytes')
