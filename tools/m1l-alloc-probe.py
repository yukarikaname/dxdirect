#!/usr/bin/env python3
"""Standalone RM allocation probe: walk IdentityTree to the arena memory
allocation and try NV_MEMORY_ALLOCATION_PARAMS format variants.

Usage: python3 m1l-alloc-probe.py <format>   (0 = unspecified, 6 = GENERIC_MEMORY)
Each variant runs in its own process (failed allocs poison owner state).
"""
import dataclasses
import hashlib
import importlib.util
import json
import sys
from pathlib import Path
import os
HOME = Path(os.environ.get('M1L_HOME', str(Path.home())))

RT = (HOME / 'ndx12-m1l/build/project/runtime')
PKG = RT / 'package'
RTD = PKG / 'backends/nvidia/runtime'
PLAN = json.loads((HOME / 'ndx12-m1l/plan/plan.json').read_bytes())
FMT = int(sys.argv[1]) if len(sys.argv) > 1 else 0

spec = importlib.util.spec_from_file_location('runtime_loader', RTD / 'preparation_loader.py')
loader = importlib.util.module_from_spec(spec)
spec.loader.exec_module(loader)
receipt = json.loads((HOME / 'ndx12-m1l/build/project/runtime-install.json').read_bytes())
modules = loader.Loader().load(PKG / 'backends/nvidia/data/runtime_inputs.json',
                               receipt['manifest_sha256'])
A = modules['_ndx_replacement_arena_fdd758cacaf1464c']  # rm_arena.py
b = modules['linux_backend']
ci = modules['channel_images']
rm_channel = modules['rm_channel']

abi_sha = hashlib.sha256((PKG / 'backends/nvidia/abi/abi.json').read_bytes()).hexdigest()
abi = A.Abi(str(PKG / 'backends/nvidia/abi/abi.json'), abi_sha)

nodes = {k: b.Node(**v) for k, v in PLAN['host']['nodes'].items()}
handles = ci.Handles(**PLAN['memory']['handles'])
card = b.Card(**PLAN['host']['card'])
ops = b.LinuxOps()
backend = b.LinuxBackend(abi, nodes, ops, [], lambda event: None)
tree = rm_channel.IdentityTree(backend, handles, card, bytes.fromhex(PLAN['host']['uuid']))
h, inst = tree.acquire()
print('tree acquired: client=%s device=%s subdevice=%s instances=%s' % (h.client, h.device, h.subdevice, inst), flush=True)

cfg = modules['channel_resources'].ArenaConfig(**PLAN['memory']['arena'])
request = A.ArenaRequest(
    h_client=h.client, h_device=h.device, h_subdevice=h.subdevice,
    gpu_uuid=tree.uuid, rm_ctrl_fd=backend.fds['ctl'],
    memory_class=cfg.memory_class, size=cfg.size, base=cfg.base,
    h_vas=h.vas, h_memory=h.memory, budget=cfg.budget, layout_bytes=cfg.layout_bytes)
request = dataclasses.replace(request, format=FMT)
for arg in sys.argv[2:]:
    if arg.startswith('--base='):
        request = dataclasses.replace(request, base=int(arg.split('=')[1], 0))
    elif arg.startswith('--class='):
        request = dataclasses.replace(request, memory_class=int(arg.split('=')[1], 0))
    elif arg == '--no-attr2':
        _orig = A.Arena.memory_params

        def patched(self):
            p = _orig(self)
            p['attr2'] = 0
            return p
        A.Arena.memory_params = patched
    elif arg == '--no-mapnotreq':
        _orig = A.Arena.memory_params

        def patched(self):
            p = _orig(self)
            p['flags'] &= ~0x8000
            return p
        A.Arena.memory_params = patched
    elif arg == '--mem-space-user':
        # add MEM_SPACE_USER (shift 0xe) to the MAP request flags
        _orig_map = A.Arena._map_cpu

        def patched_map(self):
            import types as _t
            r, c = self.req, self.c
            size = self.observed['arena_size']
            fd = self.backend.device_fd()
            flags = (0x40000 | 3 | (1 << 0xe))  # MAP_FIXED|RW|MEM_SPACE_USER (615 layout)
            inner = {'hClient': r.h_client, 'hDevice': r.h_device, 'hMemory': r.h_memory,
                     'offset': 0, 'length': size, 'pLinearAddress': r.base, 'flags': flags}
            owner = self._acquire('rm_cpu_map', (r.base, size))
            rc, out = self._ioctl('IOCTL_RM_MAP_MEMORY_FD', 'nv_ioctl_nvos33_parameters_with_fd',
                                  {'params': inner, 'fd': fd})
            params = self.abi.struct('NVOS33_PARAMETERS').unpack(out['params'])
            print('map raw rc=%s NVOS33-status=%#x pLinear=%#x flags=%#x' %
                  (rc, params['status'], params['pLinearAddress'], params['flags']), flush=True)
            self._certain(owner, (r.base, size), lambda: None)
        A.Arena._map_cpu = patched_map
arena = A.Arena(request, tree.backend, tree.abi)
arena.owners = tree.owners
# forensic: dump every NVOS33_PARAMETERS unpack (the identity check unpacks
# response first, then request — the pair shows exactly which field drifted)
_orig_unpack = A.StructCodec.unpack
_nvos33 = [0]


def logged_unpack(self, data):
    out = _orig_unpack(self, data)
    if self.name == 'NVOS33_PARAMETERS':
        _nvos33[0] += 1
        import traceback
        st = traceback.extract_stack()
        caller = st[-2]  # st[-1] is logged_unpack itself
        frames = [f'{caller.filename.split("/")[-1]}:{caller.lineno}:{caller.name}']
        keep = {k: out[k] for k in ('hClient', 'hDevice', 'hMemory', 'offset', 'length',
                                    'pLinearAddress', 'flags') if k in out}
        print(f'NVOS33 unpack #{_nvos33[0]} @ {" <- ".join(frames)}:',
              json.dumps({k: hex(v) if isinstance(v, int) else v for k, v in keep.items()}), flush=True)
    return out


A.StructCodec.unpack = logged_unpack

# log the actual RM-returned mapping flags words before validation
MF = modules['mapping_flags']
_orig_check = MF.Flags.check_reply


def logged(self, profile, word):
    print(f'check_reply profile={profile} word={word:#010x} '
          f'(MAPPING shift={self.shift("MAPPING")} mask={self.mask("MAPPING"):x}, '
          f'CACHING shift={self.shift("CACHING_TYPE")} mask={self.mask("CACHING_TYPE"):x})', flush=True)
    return _orig_check(self, profile, word)


MF.Flags.check_reply = logged

for step in (arena.uvm_register_gpu, arena.create_vaspace, arena.uvm_register_vaspace,
             arena.allocate, arena.place, arena.map_cpu, arena.external_range, arena.map_gpu):
    print(f'-- before {step.__name__}: backend.phase={tree.backend.phase}', flush=True)
    step()
    print('step ok:', step.__name__, flush=True)
    if tree.backend.phase != 'ACTIVE':
        print('   backend.failure =', json.dumps(tree.backend.failure, default=str), flush=True)
print('BUILD OK format=%d observed=%s' % (FMT, json.dumps({k: str(v) for k, v in arena.observed.items()})), flush=True)