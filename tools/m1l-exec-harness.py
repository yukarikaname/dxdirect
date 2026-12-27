#!/usr/bin/env python3
"""Direct factory harness: run the bootstrap factory without the retention
wrapper so the real exception surfaces (the retention registry holds the
process forever on failure and prints only {"phase": "HELD"}).

Run under setsid like the real executor (factory may check detachment).
"""
import importlib.util
import json
import os
import sys
import types
from pathlib import Path
import os
HOME = Path(os.environ.get('M1L_HOME', str(Path.home())))

RTD = (HOME / 'ndx12-m1l/build/project/runtime/package/backends/nvidia/runtime')
PLAN = (HOME / 'ndx12-m1l/plan/plan.json')

import hashlib
sha = hashlib.sha256(PLAN.read_bytes()).hexdigest()

spec = importlib.util.spec_from_file_location('nb', RTD / 'native_bootstrap.py')
nb = importlib.util.module_from_spec(spec)
spec.loader.exec_module(nb)

prepared = nb.admit(str(PLAN), sha)
print('admit OK', flush=True)

r = prepared.modules['process_retention'].REGISTRY
root = types.SimpleNamespace(**{name: None for name in r.NAMES})
root.nonce, root.owners, root.events = prepared.document['nonce'], [], []
root.prepared, root.registry = prepared, r
root.diagnostic_fds = []
root.journal = nb.Journal(root, prepared.document['record_budget'])
root.recorder, root.observer = root.journal.backend, root.journal.publication
r.reserve(root)  # serve() does this before attempt()
r.phase = 'ACTIVE'  # attempt() sets this; checkpoint() requires it

# forensic: log M1 mapping-profile validation inputs
MF = prepared.modules['mapping_flags']
_orig_check = MF.Flags.check_reply


def _logged_check(self, profile, word):
    print(f'M1 check_reply profile={profile} word={word:#010x}', flush=True)
    return _orig_check(self, profile, word)


MF.Flags.check_reply = _logged_check
try:
    result = nb.factory(root)
    print('FACTORY_OK', flush=True)
    print(json.dumps({'phase': getattr(r, 'phase', None),
                      'events': len(root.events)})[:400], flush=True)
except BaseException:
    import traceback
    traceback.print_exc()
    # completion-path forensics: did the GPU consume the push? did it signal?
    try:
        import ctypes
        import struct
        doc = prepared.document
        um = doc['memory']['channel']['usermode_base']
        arena_base = doc['memory']['arena']['base']
        userd = arena_base + doc['memory']['channel']['userd_offset']
        gpget, gpput = struct.unpack_from('<II', ctypes.string_at(userd + 0x88, 8), 0)
        print(f'userd GPGet={gpget} GPPut={gpput} (userd={userd:#x})', flush=True)
        doorbell_off = prepared.abi.const('NVC361_NOTIFY_CHANNEL_PENDING')
        db = struct.unpack_from('<I', ctypes.string_at(um + doorbell_off, 4), 0)[0]
        print(f'usermode doorbell@{um + doorbell_off:#x} = {db:#x}', flush=True)
        ctypes.memmove(um + doorbell_off, struct.pack('<I', 0xdeadbeef), 4)
        rb = struct.unpack_from('<I', ctypes.string_at(um + doorbell_off, 4), 0)[0]
        print(f'doorbell write-test: wrote 0xdeadbeef, read {rb:#x}', flush=True)
        base = doc['memory']['arena']['base']
        size = doc['memory']['arena']['size']
        raw = ctypes.string_at(base, size)
        signal = doc['workload']['signal']
        needle = struct.pack('<I', signal)
        hits = []
        pos = raw.find(needle)
        while pos != -1 and len(hits) < 8:
            hits.append(pos // 4)
            pos = raw.find(needle, pos + 4)
        print(f'arena signal({signal:#x}) hits at dwords: {hits}', flush=True)
        nz = [(i, raw[i * 4:i * 4 + 4].hex()) for i in range(size // 4)
              if raw[i * 4:i * 4 + 4] not in (b'\x00\x00\x00\x00', b'\xa7\xa7\xa7\xa7')]
        print(f'arena non-zero/non-fill dwords: {len(nz)}; first: {nz[:10]}', flush=True)
    except BaseException as e2:
        print('completion forensic failed:', e2, flush=True)
    sys.exit(1)