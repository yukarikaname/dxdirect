#!/usr/bin/env python3
"""Analyze the captured memory ops in native_ops_data.c: which resources
carry what (region data, CDM record, argument buffers, shader programs)."""
import re
from pathlib import Path

HERE = Path(__file__).resolve().parent
src = (HERE / 'native_ops_data.c').read_text()

blobs = {}
for m in re.finditer(r'static const uint8_t (\w+)\[(\d+)\] = \{(.*?)\};', src, re.S):
    blobs[m.group(1)] = bytes(int(x) for x in re.findall(r'\d+', m.group(3)))

# mems: {kind, 0, address, BLOB, size},
mem_re = re.compile(r"\{(\d+), 0, (\d+), (\w+), (\d+)\}")
mbody = re.search(r'const NativeMem NATIVE_MEMS\[\] = \{(.*?)\n\};', src, re.S).group(1)
print(f'{"kind":>4} {"address":>14} {"size":>8}  blob  content preview')
for m in mem_re.finditer(mbody):
    kind, addr, blob, size = int(m.group(1)), int(m.group(2)), m.group(3), int(m.group(4))
    data = blobs[blob]
    assert len(data) == size, (blob, len(data), size)
    nonzero = sum(1 for b in data if b)
    # first nonzero offset
    first = next((i for i, b in enumerate(data) if b), None)
    prev = ''
    if first is not None:
        chunk = data[first:first + 24]
        prev = ' '.join(f'{b:02x}' for b in chunk)
    print(f'{kind:>4} {addr:#14x} {size:>8}  {blob:>8}  nz={nonzero}/{size} first@{first if first is None else hex(first)}: {prev}')

# calls: map sel-0x09 creation structs (type/alloc size) in order
cbody = re.search(r'const NativeCall NATIVE_CALLS\[\] = \{(.*?)\n\};', src, re.S).group(1)
cbody = re.sub(r'/\*.*?\*/', '', cbody, flags=re.S)
entries, depth, cur = [], 0, ''
for ch in cbody:
    if ch == '{':
        depth += 1
    elif ch == '}':
        depth -= 1
        if depth == 0:
            entries.append(cur + '}')
            cur = ''
            continue
    cur += ch

def split_top(s):
    fields, depth, cur = [], 0, ''
    for ch in s:
        if ch == '{': depth += 1; cur += ch
        elif ch == '}': depth -= 1; cur += ch
        elif ch == ',' and depth == 0: fields.append(cur.strip()); cur = ''
        else: cur += ch
    if cur.strip(): fields.append(cur.strip())
    return fields

print('\nsel-0x09 creations (idx, type@+0x08, flags@+0x10, alloc@+0x14, type2@+0x58):')
n09 = 0
for e in entries:
    e = e.strip().lstrip(',{ \n\t').rstrip(',} \n\t').strip()
    f = split_top(e)
    sel = int(f[0])
    if sel != 9:
        continue
    blob = f[3]
    if blob == 'NULL':
        print(f'  #{n09}: NULL sin?!')
        n09 += 1
        continue
    data = blobs[blob]
    t8 = int.from_bytes(data[8:12], 'little')
    fl = int.from_bytes(data[16:20], 'little')
    al = int.from_bytes(data[20:24], 'little')
    t58 = int.from_bytes(data[0x58:0x5e], 'little') if len(data) >= 0x5e else 0
    print(f'  #{n09}: type={t8:#x} flags={fl:#x} alloc={al:#x} type2={t58:#x}')
    n09 += 1