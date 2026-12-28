#!/usr/bin/env python3
"""M1L step 4: build the bootstrap plan/admission from live test-host probes
and run native_bootstrap.py --verify-only against the installed Blackwell tree.

Runs on the test HOST under the runtime operator's account (needs
/proc/driver/nvidia, /dev/nvidia*, /sys PCI). The plan pins the installed
runtime tree produced by m1l-runtime-blackwell.py:
  $HOME/ndx12-m1l/build/project/runtime/{package,artifacts,headers}
"""
import hashlib
import json
import os
import shutil
import stat
import subprocess
import sys
from pathlib import Path

HOME = Path(os.environ.get('M1L_HOME', str(Path.home())))
RT = HOME / 'ndx12-m1l/build/project/runtime'
PKG = RT / 'package'
RTD = PKG / 'backends/nvidia/runtime'
OUT = HOME / 'ndx12-m1l/plan'
OUT.mkdir(exist_ok=True)
NONCE = 'M1L-GB206-LOCAL-001'


def sha(p):
    return hashlib.sha256(Path(p).read_bytes()).hexdigest()


def pin(p, mode=None):
    p = Path(p)
    info = p.lstat()
    return {'path': str(p), 'sha256': sha(p), 'size': info.st_size,
            'mode': mode if mode is not None else stat.S_IMODE(info.st_mode)}


def probe_host():
    uname = os.uname()
    version = Path('/proc/driver/nvidia/version').read_text()
    driver = next((t for t in version.split() if t.count('.') == 2 and t[0].isdigit()), None)
    assert driver, 'no driver version token'
    gpus = sorted(Path('/proc/driver/nvidia/gpus').iterdir())
    assert len(gpus) == 1, f'expected one GPU, got {gpus}'
    bdf = gpus[0].name
    info = {}
    for line in (gpus[0] / 'information').read_text().splitlines():
        if ':' in line:
            k, v = line.split(':', 1)
            info[k.strip()] = v.strip()
    pci = Path('/sys/bus/pci/devices') / bdf
    uuid = info['GPU UUID'].removeprefix('GPU-').replace('-', '').lower()
    nodes = {}
    for key, path in (('ctl', '/dev/nvidiactl'), ('dev', f"/dev/nvidia{info['Device Minor']}"),
                      ('uvm', '/dev/nvidia-uvm')):
        st = os.lstat(path)
        assert stat.S_ISCHR(st.st_mode), path
        nodes[key] = {'path': path, 'major': os.major(st.st_rdev), 'minor': os.minor(st.st_rdev)}
    host = {
        'kernel': uname.release, 'machine': uname.machine, 'driver': driver,
        'model': info['Model'], 'uuid': uuid,
        'card': {'domain': 0, 'bus': int(bdf.split(':')[1], 16), 'slot': int(bdf.split(':')[2].split('.')[0], 16),
                 'function': int(bdf.split('.')[1], 16),
                 'vendor': int((pci / 'vendor').read_text(), 16),
                 'device': int((pci / 'device').read_text(), 16),
                 # gpu_id is RM-internal: observed 256 from NV_IOCTL_CARD_INFO
                 # on this machine (verify_card re-checks it at runtime).
                 'gpu_id': 256, 'minor': int(info['Device Minor'])},
        'nodes': nodes,
    }
    return host, info


print('== probe host ==')
host, gpu_info = probe_host()
print(' ', json.dumps(host, indent=1)[:500])
assert host['model'].endswith('GeForce RTX 5060') and host['card']['device'] == 0x2d05

print('== library ==')
lib_src = HOME / 'ndx12-m1l/libndxwords.so'
lib = OUT / 'libndxwords.so'
shutil.copy2(lib_src, lib)
os.chmod(lib, 0o775)
binding = (RTD / 'native_words_binding.py').read_text()
assert sha(lib) in binding, 'library sha not in native_words_binding pins'
print('  library sha256 =', sha(lib)[:16], 'size =', lib.stat().st_size)

print('== constants from installed abi.json ==')
abi = json.loads((PKG / 'backends/nvidia/abi/abi.json').read_bytes())
C = abi['constants']
usermode_size = C['NVC361_NV_USERMODE__SIZE']
# Resolved empirically on driver 620.85.02/GB206: NV01_MEMORY_LOCAL_USER (0x40)
# is rejected with NV_ERR_INVALID_ARGUMENT; NV01_MEMORY_SYSTEM (0x3e) allocates
# fine (probe: m1l-alloc-probe.py). Upstream left this "unresolved".
mem_class = C['NV01_MEMORY_SYSTEM']
print(f'  NVC361_NV_USERMODE__SIZE={usermode_size:#x} NV01_MEMORY_SYSTEM={mem_class:#x}')

print('== workload (affine-u32, 128 values) ==')
values = [((i + 1) * 2654435761) & 0xffffffff for i in range(128)]
workload = {'profile': 'affine-u32', 'values': values, 'seed': 0x5eed0001,
            'multiplier': 2654435761, 'addend': 0x9e3779b9, 'reserved': [0, 0, 0, 0],
            'prefix': 1, 'signal': 0xc0ffee01}

print('== memory ==')
# VA layout: everything < 2^40, far from the 0xfe000000/0xff000000 push windows.
# Arena (control+code+qmd+push+ring+userd) 8 MiB; region 8 MiB; 4 data slots 8 KiB.
memory = {
    # client=0 asks RM to assign; the rest must be nonzero and unique
    # (CHANNEL_HANDLE_ALIAS) and disjoint from the slot memory handles 1..4.
    'handles': {'client': 0, 'device': 0x10, 'subdevice': 0x11, 'vas': 0x12,
                'memory': 0x13, 'usermode': 0x14, 'tsg': 0x15, 'context': 0x16,
                'channel': 0x17, 'compute': 0x18},
    'arena': {'base': 0x40000000, 'size': 0x800000, 'budget': 0x1000000,
              'memory_class': mem_class, 'layout_bytes': 0x800000},
    'channel': {'usermode_base': 0x60000000, 'region_base': 0x50000000,
                'ring_offset': 0x0, 'userd_offset': 0x200},
    # GSP-RM 620 denies GET_CTX_BUFFER_INFO (NV_ERR_INSUFFICIENT_PERMISSIONS);
    # use the REPORTED_TOTAL_SIZE profile (GET_CTX_BUFFER_SIZE + fixed 128 MiB
    # region, 2 MiB alignment) per the admitted profile matrix.
    'region_maximum_size': 128 * 1024 * 1024,
    'channel_region_profile': 'REPORTED_TOTAL_SIZE',
    'channel_region_alignment': 2 * 1024 * 1024,
    'channel_region_factor': 1,
    'slots': [{'role': role, 'memory': handle, 'base': 0x70000000 + i * 0x2000,
               'maximum_size': 0x2000}
              for i, (role, handle) in enumerate(zip(('input', 'output', 'guard0', 'guard1'), (1, 2, 3, 4)))],
}

print('== evidence + admission ==')
ev = OUT / 'evidence'
if ev.exists():
    shutil.rmtree(ev)
ev.mkdir()
attestations = {
    'supervisor': 'Local experiment supervised interactively by the machine owner over ssh.',
    'exclusive_gpu': 'Linux test-host GPU 01:00.0 has no display/X/Wayland client; nvidia driver idle.',
    'kernel_access': 'Direct RM/UVM ioctls on /dev/nvidia* as the file owner; no kernel module changes.',
    'filesystem': 'All pinned inputs live under $HOME (owner uid 1000), no world-writable paths.',
    'owner_go': 'Owner directed this local RTX 5060 compute readback experiment (standing goal).',
}
ev_pins = {}
for name, text in attestations.items():
    f = ev / f'{name}.txt'
    f.write_text(text + '\n')
    ev_pins[name] = pin(f)
admission = {'schema': 'native-host-admission.v1', 'nonce': NONCE, 'host': host,
             'runtime_sha256': sha(PKG / 'backends/nvidia/data/runtime_inputs.json'),
             'library_sha256': sha(lib),
             'interpreter_sha256': sha(Path(sys.executable).resolve()),
             'entry_sha256': sha(RTD / 'native_bootstrap.py'),
             'evidence': ev_pins}
adm_path = OUT / 'admission.json'
adm_path.write_text(json.dumps(admission, indent=2, sort_keys=True) + '\n')

print('== plan ==')
# a previous run's evidence directory must not exist for admit()
shutil.rmtree(OUT / 'not-executed', ignore_errors=True)
interp = Path(sys.executable).resolve()
plan = {'schema': 'native-affine-bootstrap.v1', 'nonce': NONCE,
        'entry_sha256': sha(RTD / 'native_bootstrap.py'),
        'loader': pin(RTD / 'preparation_loader.py'),
        'runtime': pin(PKG / 'backends/nvidia/data/runtime_inputs.json'),
        'abi': pin(PKG / 'backends/nvidia/abi/abi.json'),
        'library': pin(lib, 0o775),
        'interpreter': {'file': pin(interp), 'version': sys.version,
                        'cache_tag': sys.implementation.cache_tag},
        'host': host, 'admission': pin(adm_path), 'workload': workload,
        'memory': memory, 'evidence': str(OUT / 'not-executed'),
        'record_budget': {'events': 4096, 'bytes': 1048576}}
plan_path = OUT / 'plan.json'
plan_path.write_text(json.dumps(plan, indent=2, sort_keys=True) + '\n')
plan_sha = sha(plan_path)
print('  plan sha256 =', plan_sha)

print('== bootstrap --verify-only ==')
proc = subprocess.run([str(interp), '-I', '-B', str(RTD / 'native_bootstrap.py'),
                       '--plan', str(plan_path), '--sha256', plan_sha, '--verify-only'],
                      capture_output=True, text=True)
print('  rc =', proc.returncode)
print('  stdout:', proc.stdout.strip()[:300])
if proc.stderr.strip():
    print('  stderr:', proc.stderr.strip()[-600:])
sys.exit(proc.returncode)