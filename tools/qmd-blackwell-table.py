#!/usr/bin/env python3
"""Extract the Blackwell (Qmd5_0 / NVCDC0 QMDV05_00, 384 B) QMD field table
from the pinned Mesa clcdc0qmd.h, mapping onto the logical field names used by
the reference runtime's Ada table (qmd_fields.json, 71 names).

Field semantics verified against nak/qmd.rs (pinned mesa d1e369d8):
  Qmd5_0::new()      -> QMD_MAJOR_VERSION=5, QMD_MINOR_VERSION=0,
                        API_VISIBLE_CALL_LIMIT=NO_CHECK(1), SAMPLER_INDEX=INDEPENDENTLY(0),
                        QMD_TYPE=GRID_CTA(2), QMD_GROUP_ID=0x1f
  set_prog_addr      -> PROGRAM_ADDRESS_{LOWER,UPPER}_SHIFTED4  (stored = addr >> 4)
  set_cbuf           -> CONSTANT_BUFFER_ADDR_{LOWER,UPPER}_SHIFTED6 (addr >> 6),
                        SIZE_SHIFTED4 (size >> 4)
  set_smem_size      -> SHARED_MEMORY_SIZE_SHIFTED7 (bytes >> 7)
  set_slm_size       -> SHADER_LOCAL_MEMORY_{LOW,HIGH}_SIZE_SHIFTED4 (bytes >> 4)
  renames            -> GRID_{WIDTH,HEIGHT,DEPTH} == CTA_RASTER_*,
                        QMD_MINOR_VERSION == QMD_VERSION, REGISTER_COUNT == REGISTER_COUNT_V

Output schema matches qmd_fields.json plus:
  "qmd_size": 384, "shifts": {name: k} (stored = logical >> k), "init": {name: value}.
"""
import hashlib
import json
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
HEADER = HERE / 'clcdc0qmd.h'
PREFIX = 'NVCDC0_QMDV05_00_'

raw = HEADER.read_bytes()
text = raw.decode()

# name -> (lo, hi) for fixed fields; name -> (base_lo, base_hi, stride) for (i) fields
fixed, indexed = {}, {}
for m in re.finditer(rf'#define {PREFIX}([A-Z_0-9]+?)\s+MW\((\d+):(\d+)\)', text):
    name, hi, lo = m.group(1), int(m.group(2)), int(m.group(3))
    fixed[name] = (lo, hi)
for m in re.finditer(rf'#define {PREFIX}([A-Z_0-9]+?)\(i\)\s+MW\(\((\d+)\+\(i\)\*(\d+)\):\((\d+)\+\(i\)\*(\d+)\)\)', text):
    name = m.group(1)
    hi0, shi, lo0, slo = int(m.group(2)), int(m.group(3)), int(m.group(4)), int(m.group(5))
    assert shi == slo, name
    indexed[name] = (lo0, hi0, shi)

# enum values we need
enums = {}
for m in re.finditer(rf'#define {PREFIX}([A-Z_0-9]+)\s+(0x[0-9a-fA-F]+)\s*$', text, re.M):
    enums[m.group(1)] = int(m.group(2), 16)

# Ada logical name -> (cdc0 header name, shift, indexed?)
MAP = {
    'QMD_MAJOR_VERSION': ('QMD_MAJOR_VERSION', 0, False),
    'QMD_VERSION': ('QMD_MINOR_VERSION', 0, False),
    'REGISTER_COUNT_V': ('REGISTER_COUNT', 0, False),
    'BARRIER_COUNT': ('BARRIER_COUNT', 0, False),
    'SHARED_MEMORY_SIZE': ('SHARED_MEMORY_SIZE_SHIFTED7', 7, False),
    'MIN_SM_CONFIG_SHARED_MEM_SIZE': ('MIN_SM_CONFIG_SHARED_MEM_SIZE', 0, False),
    'MAX_SM_CONFIG_SHARED_MEM_SIZE': ('MAX_SM_CONFIG_SHARED_MEM_SIZE', 0, False),
    'TARGET_SM_CONFIG_SHARED_MEM_SIZE': ('TARGET_SM_CONFIG_SHARED_MEM_SIZE', 0, False),
    'PROGRAM_ADDRESS_LOWER': ('PROGRAM_ADDRESS_LOWER_SHIFTED4', 4, False),
    'PROGRAM_ADDRESS_UPPER': ('PROGRAM_ADDRESS_UPPER_SHIFTED4', 4, False),
    'PROGRAM_PREFETCH_ADDR_LOWER_SHIFTED': ('PROGRAM_PREFETCH_ADDR_LOWER_SHIFTED', 0, False),
    'PROGRAM_PREFETCH_ADDR_UPPER_SHIFTED': ('PROGRAM_PREFETCH_ADDR_UPPER_SHIFTED', 0, False),
    'PROGRAM_PREFETCH_SIZE': ('PROGRAM_PREFETCH_SIZE', 0, False),
    'PROGRAM_PREFETCH_TYPE': ('PROGRAM_PREFETCH_TYPE', 0, False),
    'SASS_VERSION': ('SASS_VERSION', 0, False),
    'SHADER_LOCAL_MEMORY_LOW_SIZE': ('SHADER_LOCAL_MEMORY_LOW_SIZE_SHIFTED4', 4, False),
    'SHADER_LOCAL_MEMORY_HIGH_SIZE': ('SHADER_LOCAL_MEMORY_HIGH_SIZE_SHIFTED4', 4, False),
    'CTA_RASTER_WIDTH': ('GRID_WIDTH', 0, False),
    'CTA_RASTER_HEIGHT': ('GRID_HEIGHT', 0, False),
    'CTA_RASTER_DEPTH': ('GRID_DEPTH', 0, False),
    'CTA_THREAD_DIMENSION0': ('CTA_THREAD_DIMENSION0', 0, False),
    'CTA_THREAD_DIMENSION1': ('CTA_THREAD_DIMENSION1', 0, False),
    'CTA_THREAD_DIMENSION2': ('CTA_THREAD_DIMENSION2', 0, False),
}
for slot in range(8):
    MAP[f'CONSTANT_BUFFER_VALID[{slot}]'] = ('CONSTANT_BUFFER_VALID', 0, True)
    MAP[f'CONSTANT_BUFFER_ADDR_LOWER[{slot}]'] = ('CONSTANT_BUFFER_ADDR_LOWER_SHIFTED6', 6, True)
    MAP[f'CONSTANT_BUFFER_ADDR_UPPER[{slot}]'] = ('CONSTANT_BUFFER_ADDR_UPPER_SHIFTED6', 6, True)
    MAP[f'CONSTANT_BUFFER_SIZE_SHIFTED4[{slot}]'] = ('CONSTANT_BUFFER_SIZE_SHIFTED4', 4, True)
    MAP[f'CONSTANT_BUFFER_PREFETCH_POST[{slot}]'] = ('CONSTANT_BUFFER_PREFETCH', 0, True)
    MAP[f'CONSTANT_BUFFER_INVALIDATE[{slot}]'] = ('CONSTANT_BUFFER_INVALIDATE', 0, True)

# extra Blackwell init fields the runtime should seed (from Qmd5_0::new)
EXTRA = {
    'QMD_TYPE': ('QMD_TYPE', 0, False),
    'QMD_GROUP_ID': ('QMD_GROUP_ID', 0, False),
    'API_VISIBLE_CALL_LIMIT': ('API_VISIBLE_CALL_LIMIT', 0, False),
    'SAMPLER_INDEX': ('SAMPLER_INDEX', 0, False),
}

fields, shifts, missing = {}, {}, []
for logical, (hdr, shift, is_indexed) in {**MAP, **EXTRA}.items():
    if is_indexed:
        slot = int(logical[logical.index('[') + 1:-1])
        if hdr not in indexed:
            missing.append(logical)
            continue
        lo0, hi0, stride = indexed[hdr]
        lo, hi = lo0 + slot * stride, hi0 + slot * stride
    else:
        if hdr not in fixed:
            missing.append(logical)
            continue
        lo, hi = fixed[hdr]
    fields[logical] = {'lo': lo, 'hi': hi, 'width': hi - lo + 1}
    if shift:
        shifts[logical] = shift

init = {
    'QMD_MAJOR_VERSION': 5,
    'QMD_VERSION': enums.get('QMD_MINOR_VERSION', None) or 0,
    'QMD_TYPE': enums['QMD_TYPE_GRID_CTA'],
    'QMD_GROUP_ID': 0x1f,
    'API_VISIBLE_CALL_LIMIT': enums['API_VISIBLE_CALL_LIMIT_NO_CHECK'],
    'SAMPLER_INDEX': enums['SAMPLER_INDEX_INDEPENDENTLY'],
}

out = {
    'fields': fields,
    'qmd_size': 384,
    'schema': 'ndx12.nvidia.qmd-fields.v2',
    'source': {
        'commit': 'd1e369d8a63eb82ba277e4e25d35982ce2760204',
        'path': '@HEADERS@/clcdc0qmd.h',
        'sha256': hashlib.sha256(raw).hexdigest(),
    },
    'shifts': shifts,
    'init': init,
    'units_inferred': False,
    'qmd_constructed': False,
}
dest = HERE / 'qmd_fields_blackwell.json'
dest.write_text(json.dumps(out, indent=2, sort_keys=True) + '\n')
print(f'fields: {len(fields)} (Ada logical names + 4 Blackwell init fields)')
print(f'shifted: {len(shifts)} -> {sorted(shifts)}')
print(f'missing: {missing}')
print(f'init: {init}')
print(f'wrote {dest} ({dest.stat().st_size} bytes)')
# sanity: every Ada name present
ada = json.loads((HERE.parent / 'native-dx12-linux/backends/nvidia/data/qmd_fields.json').read_bytes())
gaps = sorted(set(ada['fields']) - set(fields))
print(f'Ada coverage gaps: {gaps}')
sys.exit(1 if (missing or gaps) else 0)