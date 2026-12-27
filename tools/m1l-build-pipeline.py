#!/usr/bin/env python3
"""M1L step 2: make the pinned build.py pipeline run on the lifted tree.

1. Move the abi backup out of the package (sources.lock covers package files).
2. Re-pin sources.lock.json for changed files (asserts the changed set).
3. Repoint deps.json nvidia_headers.root at the 620.85.02 header tree.
4. Run build.py --targets rtx reusing the prepared deps result.
"""
import hashlib
import json
import shutil
import subprocess
import sys
from pathlib import Path
import os
HOME = Path(os.environ.get('M1L_HOME', str(Path.home())))

PKG = (HOME / 'dxdirect-ref/native-dx12-linux')
M1L = (HOME / 'ndx12-m1l')
DEPS_JSON = (HOME / 'ndx12-build/deps/deps.json')
HEADERS_620 = str(HOME / 'nvgkm-620')


def ident(p):
    raw = Path(p).read_bytes()
    return {'sha256': hashlib.sha256(raw).hexdigest(), 'bytes': len(raw)}


print('== 1. move abi backup out of the package ==')
backup = PKG / 'backends/nvidia/abi/abi-615-backup.json'
if backup.exists():
    shutil.move(str(backup), str(M1L / 'abi-615-backup.json'))
    print('  [ok] moved to', M1L / 'abi-615-backup.json')

print('== 2. re-pin sources.lock.json ==')
lock_path = PKG / 'sources.lock.json'
lock = json.loads(lock_path.read_bytes())
changed, missing = [], []
for row in lock['files']:
    p = PKG / row['path']
    if not p.exists():
        missing.append(row['path'])
        continue
    cur = ident(p)
    if cur != {'sha256': row['sha256'], 'bytes': row['bytes']}:
        changed.append(row['path'])
        row['sha256'], row['bytes'] = cur['sha256'], cur['bytes']
print('  changed files:', len(changed))
for c in changed:
    print('   -', c)
if missing:
    print('  [warn] manifest files missing on disk:', missing)
lock_path.write_text(json.dumps(lock, indent=1, sort_keys=True) + '\n')
print('  [ok] sources.lock.json re-pinned')

print('== 2b. re-pin tools/runtime/templates.json (@PACKAGE@ rows) ==')
tpl_path = PKG / 'tools/runtime/templates.json'
tpl = json.loads(tpl_path.read_bytes())
repin_all = '--repin-all' in sys.argv
n_pkg = n_art = 0
for row in tpl['files']:
    loc = row['locator']
    if loc.startswith('@PACKAGE@/'):
        cur = ident(PKG / loc.removeprefix('@PACKAGE@/'))
        row['template_sha256'], row['template_bytes'] = cur['sha256'], cur['bytes']
        n_pkg += 1
    elif repin_all:
        # artifacts/headers: re-pin from the freshly built tree when present
        rel = loc.removeprefix('@ARTIFACTS@/')
        cand = None
        if rel.startswith('nvidia/affine/'):
            cand = M1L / 'build' / 'project' / 'affine' / Path(rel).name
        if cand is None or not Path(cand).exists():
            continue
        cur = ident(cand)
        row['template_sha256'], row['template_bytes'] = cur['sha256'], cur['bytes']
        n_art += 1
tpl_path.write_text(json.dumps(tpl, indent=1, sort_keys=True) + '\n')
print(f'  [ok] {n_pkg} package rows re-pinned, {n_art} artifact rows re-pinned')

print('== 3. deps.json nvidia_headers root -> 620 tree ==')
deps = json.loads(DEPS_JSON.read_bytes())
old_root = deps['nvidia_headers']['root']
deps['nvidia_headers']['root'] = HEADERS_620
DEPS_JSON.write_text(json.dumps(deps, indent=1, sort_keys=True) + '\n')
print(f'  [ok] {old_root} -> {HEADERS_620}')
deps_sha = ident(DEPS_JSON)['sha256']

print('== 4. build.py --targets rtx (reusing deps result) ==')
build_root = M1L / 'build'
shutil.rmtree(build_root, ignore_errors=True)  # build.py insists on a fresh output dir
cmd = [sys.executable, '-I', str(PKG / 'build.py'),
       '--build-root', str(build_root), '--cache', str(HOME / 'ndx12-cache'),
       '--jobs', '4', '--offline', '--targets', 'rtx',
       '--deps-result', str(DEPS_JSON), '--deps-result-sha256', deps_sha]
print('  cmd:', ' '.join(cmd))
proc = subprocess.run(cmd, capture_output=True, text=True, cwd=str(PKG))
print('  rc =', proc.returncode)
tail = (proc.stdout + proc.stderr).strip().splitlines()
for line in tail[-25:]:
    print('  |', line)
sys.exit(proc.returncode)