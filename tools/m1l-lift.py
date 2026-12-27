#!/usr/bin/env python3
"""M1L local lift: retarget the pinned Native-DX12-Linux reference stack from
RTX 4090 (10de:2684, SM89, driver 615.78.08) to the local RTX 5060
(10de:2d05, GB206/SM120, driver 620.85.02).

Runs inside the ndx12-ubuntu distrobox as uid 1000. Steps:
 1. Patch source gates (bootstrap, linux_backend, affine batch compiler).
 2. Rebuild libndxwords.so and re-pin LIBRARY_* in native_words_binding.py.
 3. Update ABI_SHA constants (replacement_inputs.py, mapping_flags.py).
 4. Re-pin every entry of data/runtime_inputs.json (size+sha256).
 5. Rebuild the affine direct-compile tool and compile affine_u32.hlsl
    DXIL -> SPIR-V -> NIR -> NAK for SM120 (+ SM89 regression).

Everything is local-experiment scope: the plan/admission re-pin for the actual
GPU execution is the following increment.
"""
import hashlib
import json
import os
import shlex
import shutil
import stat
import subprocess
import sys
from pathlib import Path
import os
HOME = Path(os.environ.get('M1L_HOME', str(Path.home())))

PKG = (HOME / 'dxdirect-ref/native-dx12-linux')
DEPS = json.loads((HOME / 'ndx12-build/deps/deps.json').read_bytes())
OUT = (HOME / 'ndx12-m1l')
OUT.mkdir(exist_ok=True)


def sha(p):
    return hashlib.sha256(Path(p).read_bytes()).hexdigest()


def patch(path, old, new, count=1):
    p = PKG / path
    text = p.read_text()
    if new in text and old not in text:
        print(f'  [skip] {path}: already patched')
        return
    n = text.count(old)
    assert n == count, f'{path}: expected {count} occurrence(s), found {n}'
    p.write_text(text.replace(old, new))
    print(f'  [ok] patched {path}')


print('== 1. source gates ==')
# native_bootstrap.py: host profile gates
patch('backends/nvidia/runtime/native_bootstrap.py',
      "host['model'].endswith('GeForce RTX 4090')",
      "host['model'].endswith('GeForce RTX 5060')")
patch('backends/nvidia/runtime/native_bootstrap.py',
      "require(host['card']['device'] == 0x2684, 'BOOTSTRAP_GPU_DEVICE')",
      "require(host['card']['device'] == 0x2d05, 'BOOTSTRAP_GPU_DEVICE')")
# linux_backend.py: CARD_GPU_PROFILE
patch('backends/nvidia/runtime/linux_backend.py',
      "reject(expected.vendor == 0x10de and expected.device == 0x2684, 'CARD_GPU_PROFILE')",
      "reject(expected.vendor == 0x10de and expected.device == 0x2d05, 'CARD_GPU_PROFILE')")
# affine/nvidia_batch_compile.c: SM120 target
C = 'backends/nvidia/compiler/affine/nvidia_batch_compile.c'
patch(C,
      """      } else if (!strcmp(argv[1], "--sm") &&
                 (!strcmp(argv[2], "86") || !strcmp(argv[2], "89"))) {
         sm = !strcmp(argv[2], "89") ? 89 : 86;""",
      """      } else if (!strcmp(argv[1], "--sm") &&
                 (!strcmp(argv[2], "86") || !strcmp(argv[2], "89") || !strcmp(argv[2], "120"))) {
         sm = !strcmp(argv[2], "89") ? 89 : (!strcmp(argv[2], "120") ? 120 : 86);""")
patch(C,
      """   error = "TARGET_PROFILE";
   if (sm != 89 || sizeof(struct nak_shader_info) != 864) goto done;""",
      """   /* LOCAL M1L: GB206 (RTX 5060, 10de:2d05) retarget. chipset is a
    * provisional QMD-uuid informational value; it feeds no compile or QMD
    * layout semantics (only cls_compute and the smem fields do). */
   if (sm == 120) {
      device.device_id = 0x2d05;
      device.chipset = 0x1a6;
      device.sm = 120;
      device.cls_compute = 0xcdc0; /* BLACKWELL_COMPUTE_A */
   }
   error = "TARGET_PROFILE";
   if ((sm != 89 && sm != 120) || sizeof(struct nak_shader_info) != 864) goto done;""")
patch(C,
      """   uint32_t qmd[64] = {0};
   error = "QMD_SIZE";
   if (nak_qmd_size_B(&device) != sizeof(qmd)) goto done;
   nak_fill_qmd(&device, &bin->info, &q, qmd, sizeof(qmd));""",
      """   uint32_t qmd[96] = {0}; /* up to 384 B: Blackwell QMD may exceed Ada's 256 */
   const uint32_t qmd_bytes = nak_qmd_size_B(&device);
   error = "QMD_SIZE";
   if (!qmd_bytes || qmd_bytes % 4 || qmd_bytes > sizeof(qmd)) goto done;
   nak_fill_qmd(&device, &bin->info, &q, qmd, qmd_bytes);""")
patch(C,
      'if (!f || fwrite(qmd, 1, sizeof(qmd), f) != sizeof(qmd)) goto done;',
      'if (!f || fwrite(qmd, 1, qmd_bytes, f) != qmd_bytes) goto done;')
# The actually-linked entry is dxil_shared/compile.c (its own main; the batch
# main above is GC'd as legacy_spirv_main). It hardcodes sm=89 + the 4090
# device; NDX12_SM=120 selects the GB206 target for the local experiment.
D = 'backends/nvidia/compiler/affine/dxil_shared/compile.c'
patch(D,
      """   const unsigned sm = 89;
   struct nv_device_info device = {
      .type = NV_DEVICE_TYPE_DIS, .device_id = 0x2684, .chipset = 0x192,
      .sm = 89, .cls_compute = 0xc9c0, .max_warps_per_mp = 48,
      .max_smem_per_wg_kB = 100, .sm_smem_size_count = 6,
      .sm_smem_sizes_kB = {0, 8, 16, 32, 64, 100},
   };""",
      """   /* LOCAL M1L: NDX12_SM=120 retargets to GB206 (RTX 5060, 10de:2d05).
    * chipset is a provisional QMD-uuid informational value; it feeds no
    * compile or QMD layout semantics (only cls_compute and smem fields). */
   const unsigned sm = getenv("NDX12_SM") && !strcmp(getenv("NDX12_SM"), "120") ? 120 : 89;
   struct nv_device_info device = {
      .type = NV_DEVICE_TYPE_DIS, .device_id = 0x2684, .chipset = 0x192,
      .sm = 89, .cls_compute = 0xc9c0, .max_warps_per_mp = 48,
      .max_smem_per_wg_kB = 100, .sm_smem_size_count = 6,
      .sm_smem_sizes_kB = {0, 8, 16, 32, 64, 100},
   };
   if (sm == 120) {
      device.device_id = 0x2d05;
      device.chipset = 0x1a6;
      device.sm = 120;
      device.cls_compute = 0xcdc0; /* BLACKWELL_COMPUTE_A */
   }""")
patch(D,
      """   uint32_t qmd[64] = {0};
   error = "QMD_SIZE";
   if (nak_qmd_size_B(&device) != sizeof(qmd)) goto done;
   nak_fill_qmd(&device, &bin->info, &q, qmd, sizeof(qmd));""",
      """   uint32_t qmd[96] = {0}; /* up to 384 B: Blackwell QMD may exceed Ada's 256 */
   const uint32_t qmd_bytes = nak_qmd_size_B(&device);
   error = "QMD_SIZE";
   if (!qmd_bytes || qmd_bytes % 4 || qmd_bytes > sizeof(qmd)) goto done;
   nak_fill_qmd(&device, &bin->info, &q, qmd, qmd_bytes);""")
patch(D,
      'if (!f || fwrite(qmd, 1, sizeof(qmd), f) != sizeof(qmd)) goto done;',
      'if (!f || fwrite(qmd, 1, qmd_bytes, f) != qmd_bytes) goto done;')

print('== 2. libndxwords.so rebuild + re-pin ==')
lib_out = OUT / 'libndxwords.so'
words_c = PKG / 'backends/nvidia/native_words.c'
subprocess.run(['gcc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-fno-lto',
                '-I', str(PKG / 'backends/nvidia'), '-fPIC', '-fvisibility=hidden',
                '-shared', '-nostdlib', '-Wl,--no-undefined', '-Wl,-z,noexecstack',
                '-Wl,-z,relro', '-Wl,-z,now', str(words_c), '-o', str(lib_out)], check=True)
os.chmod(lib_out, 0o775)
lib_sha, lib_size = sha(lib_out), lib_out.stat().st_size
nwb = PKG / 'backends/nvidia/runtime/native_words_binding.py'
text = nwb.read_text()
import re
text, n1 = re.subn(r"LIBRARY_SHA256 = '[0-9a-f]{64}'", f"LIBRARY_SHA256 = '{lib_sha}'", text)
text, n2 = re.subn(r'LIBRARY_SIZE = \d+', f'LIBRARY_SIZE = {lib_size}', text)
assert n1 == 1 and n2 == 1, 'native_words_binding re-pin failed'
nwb.write_text(text)
print(f'  [ok] libndxwords.so sha256={lib_sha[:16]}... size={lib_size}')

print('== 3. ABI_SHA constants ==')
abi_path = PKG / 'backends/nvidia/abi/abi.json'
abi_sha = sha(abi_path)
for name in ('replacement_inputs.py', 'mapping_flags.py', 'rm_arena.py'):
    p = PKG / 'backends/nvidia/runtime' / name
    t = p.read_text()
    t2, n = re.subn(r"ABI_SHA = '[0-9a-f]{64}'", f"ABI_SHA = '{abi_sha}'", t)
    assert n == 1, f'{name}: ABI_SHA re-pin failed'
    p.write_text(t2)
print(f'  [ok] ABI_SHA -> {abi_sha[:16]}...')

print('== 4. runtime_inputs.json re-pin ==')
ri_path = PKG / 'backends/nvidia/data/runtime_inputs.json'
ri = json.loads(ri_path.read_bytes())
count, artifacts = 0, []
for name, entry in ri['entries'].items():
    if not entry['path'].startswith('@PACKAGE@'):
        artifacts.append((name, entry['path']))  # build artifacts: untouched here
        continue
    src = Path(entry['path'].replace('@PACKAGE@', str(PKG)))
    info = src.stat()
    entry['sha256'] = sha(src)
    entry['size'] = info.st_size
    # mode: loader requires entry mode == MODES[name]; keep recorded mode and
    # force the file to match it.
    os.chmod(src, entry['mode'])
    count += 1
print(f'  [info] {len(artifacts)} @ARTIFACTS@ entries left as-is: {[a[0] for a in artifacts]}')
ri_path.write_text(json.dumps(ri, indent=2, sort_keys=True) + '\n')
os.chmod(ri_path, 0o664)
print(f'  [ok] re-pinned {count} entries; runtime_inputs.json sha256={sha(ri_path)[:16]}...')

print('== 5. affine direct-compile rebuild ==')
mesa_build = Path(DEPS['mesa_rtx']['build'])
dxil_build = Path(DEPS['dxil_spirv']['build'])
dxil_src = Path(DEPS['dxil_spirv']['source'])
cc = DEPS.get('toolchain', {}).get('cc', {}).get('path', 'gcc')
cxx = DEPS.get('toolchain', {}).get('cxx', {}).get('path', 'g++')
cc = cc if Path(cc).exists() else 'gcc'
cxx = cxx if Path(cxx).exists() else 'g++'

rows = json.loads((mesa_build / 'compile_commands.json').read_bytes())
matches = [r for r in rows if r['file'].endswith('/nak_nir.c')]
assert len(matches) == 1, 'NAK_COMPILE_ROW'
row = matches[0]
args = row.get('arguments') or shlex.split(row['command'])
flags, pos = [], 1
while pos < len(args):
    arg = args[pos]
    if arg in ('-o', '-MF', '-MT', '-MQ'):
        pos += 2
        continue
    if arg not in ('-c', '-MD', '-MMD', row['file']):
        if arg.startswith('-I'):
            arg = '-I' + str((Path(row['directory']) / arg[2:]).resolve())
        flags.append(arg)
    pos += 1
flags += ['-ffunction-sections', '-fdata-sections', '-fPIC']

reader_flags = ['-std=c++17', '-O2', '-fPIC', '-DHAVE_LLVMBC', '-ffunction-sections',
                '-fdata-sections',
                *['-I' + str(dxil_src / n) for n in
                  ('bc', 'util', 'debug', 'third_party/bc-decoder')]]
mesa_libs = ['src/compiler/nir/libnir.a', 'src/compiler/libcompiler.a',
             'src/util/libmesa_util.a', 'src/util/blake3/libblake3.a',
             'src/c11/impl/libmesa_util_c11.a']
nak_libs = ['src/nouveau/compiler/libnak.a', 'src/nouveau/compiler/libnak_rs.a',
            'src/nouveau/nil/libnil.a', 'src/nouveau/nil/liblibnil_format_table.a',
            'src/nouveau/headers/libnvidia_headers_c.a',
            'src/compiler/rust/libcompiler_c_helpers.a',
            'src/compiler/rust/libcompiler_bindings.a']
dxil_libs = ['bc/libllvm-bc.a', 'third_party/libbc-decoder.a',
             'libdxil-utils.a', 'libdxil-debug.a']
libs = [str(mesa_build / n) for n in nak_libs + mesa_libs] + \
       [str(dxil_build / n) for n in dxil_libs]
missing = [p for p in libs if not Path(p).is_file()]
assert not missing, f'LIBRARY_MISSING: {missing}'

bin_dir = OUT / 'affine'
bin_dir.mkdir(exist_ok=True)
source = PKG / 'backends/nvidia/compiler/affine/dxil_shared'
subprocess.run([cxx, *reader_flags, '-c', str(source / 'reader.cpp'),
                '-o', str(bin_dir / 'reader.o')], check=True)
subprocess.run([cc, *flags, '-c', str(source / 'compile.c'),
                '-o', str(bin_dir / 'compile.o')], check=True)
subprocess.run([cxx, str(bin_dir / 'reader.o'), str(bin_dir / 'compile.o'),
                '-Wl,--gc-sections', '-Wl,--start-group', *libs, '-Wl,--end-group',
                '-lz', '-lzstd', '-lm', '-ldl', '-pthread',
                '-o', str(bin_dir / 'direct-compile')], check=True)
print('  [ok] direct-compile linked')

print('== 6. shader compile: DXIL -> SPIR-V -> NIR -> NAK ==')
dxc = DEPS['dxc']['bin']['path']
dxil = bin_dir / 'affine_u32.dxil'
subprocess.run([dxc, '-T', 'cs_6_0', '-E', 'main', '-O3',
                str(PKG / 'shaders/affine_u32.hlsl'), '-Fo', str(dxil)], check=True)
print(f'  [ok] DXC: {dxil.name} sha256={sha(dxil)[:16]}...')

for sm in ('89', '120'):
    prefix = bin_dir / f'affine-sm{sm}'
    env = dict(os.environ, NDX12_SM=sm)
    proc = subprocess.run([str(bin_dir / 'direct-compile'), 'affine-u32',
                           str(dxil), str(prefix)],
                          capture_output=True, text=True, env=env)
    tag = 'REGRESSION' if sm == '89' else 'M1L TARGET'
    if proc.returncode != 0:
        print(f'  [FAIL {tag} sm={sm}] rc={proc.returncode}')
        print('  stderr:', proc.stderr.strip()[:400])
        continue
    doc = json.loads(proc.stdout)
    qmd = (bin_dir / f'affine-sm{sm}.qmd').read_bytes()
    si, tg = doc['shader_info'], doc['target']
    print(f"  [ok {tag} sm={sm}] profile={doc['profile']} info.sm={si['sm']} target.sm={tg['sm']} "
          f"gprs={si['num_gprs']} warps={si['max_warps_per_sm']} instrs={si['num_instrs']} "
          f"code={doc['code_bytes']}B qmd={len(qmd)}B nak={(bin_dir / f'affine-sm{sm}.nak.txt').stat().st_size}B")
    if sm == '120':
        (OUT / 'm1l-summary.json').write_text(json.dumps({
            'target': 'GB206 RTX 5060 (10de:2d05, SM120, driver 620.85.02)',
            'compiler': str(bin_dir / 'direct-compile'),
            'shader_sm120': doc, 'qmd_bytes': len(qmd),
            'shader_sha256': sha(bin_dir / 'affine-sm120.bin'),
        }, indent=2) + '\n')

print('== done ==')