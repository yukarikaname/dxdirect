#!/bin/sh
# Build agx3c against a configured Mesa (aurora-wip) build tree.
#
# Environment:
#   MESA_SRC   Mesa source tree (default: /Volumes/Lenovo/Developer/wayremote/ref-repos/mesa)
#   MESA_BUILD Mesa build directory (default: $MESA_SRC/build)
#
# The Mesa tree must be configured with:
#   meson setup build -Dplatforms=macos -Dgallium-drivers=[] \
#       -Dvulkan-drivers=[] -Dtools=aurora -Dllvm=enabled
# and built at least: src/aurora/clc/asahi_clc (pulls the compiler libs).
set -e

MESA_SRC="${MESA_SRC:-/Volumes/Lenovo/Developer/wayremote/ref-repos/mesa}"
MESA_BUILD="${MESA_BUILD:-$MESA_SRC/build}"
HERE="$(cd "$(dirname "$0")" && pwd)"

if [ ! -f "$MESA_BUILD/src/aurora/compiler/libasahi_compiler.a" ]; then
   echo "agx3c: $MESA_BUILD lacks the aurora toolchain; see build.sh header" >&2
   exit 1
fi

# spirv-tools / zstd locations (homebrew defaults on this host)
SPIRV_TOOLS="${SPIRV_TOOLS:-/opt/homebrew/Cellar/spirv-tools/1.4.370.0/lib}"
ZSTD="${ZSTD:-/opt/homebrew/opt/zstd/lib}"

INCLUDES="-I$MESA_SRC/include
   -I$MESA_SRC/src -I$MESA_SRC/src/aurora -I$MESA_SRC/src/aurora/compiler
   -I$MESA_SRC/src/compiler -I$MESA_SRC/src/compiler/glsl
   -I$MESA_SRC/src/compiler/nir -I$MESA_SRC/src/compiler/spirv
   -I$MESA_SRC/src/util -I$MESA_SRC/src/gallium/include
   -I$MESA_BUILD/src -I$MESA_BUILD/src/aurora
   -I$MESA_BUILD/src/compiler -I$MESA_BUILD/src/compiler/glsl
   -I$MESA_BUILD/src/compiler/nir -I$MESA_BUILD/src/util
   -I$MESA_BUILD/src/util/format -I$MESA_BUILD/src/c11/include"

# CRITICAL: the shim must see the SAME struct layouts as the prebuilt Mesa
# libraries. Mesa's build defines HAVE_FUNC_ATTRIBUTE_PACKED (among others),
# which packs enums like nir_instr_type to 1 byte and changes sizeof(nir_instr)
# (32 vs 40) — i.e. every NIR field offset. Extract the exact -D set from
# build.ninja (the libnir compile line) and reuse it verbatim.
MESON_DEFS="$(python3 - "$MESA_BUILD/build.ninja" <<'PY'
import re, shlex, sys
txt = open(sys.argv[1]).read()
m = re.search(r'build src/compiler/nir/libnir\.a\.p/nir\.c\.o:.*?\n'
              r'(?:.*?\n)*?\s*ARGS = ([^\n]+)', txt)
if not m:
    sys.exit("build.sh: could not find the libnir compile line in build.ninja")
args = shlex.split(m.group(1))
defs = [a for a in args if a.startswith('-D')]
print(' '.join(shlex.quote(d) for d in defs))
PY
)"
if [ -z "$MESON_DEFS" ]; then
   echo "agx3c: failed to extract Mesa's -D defines" >&2
   exit 1
fi

# Compile as C (the shim is C11), link as C++ (libagx.cpp needs libc++).
# MESON_DEFS is a shell-quoted token string; eval re-parses its quoting.
# shellcheck disable=SC2086
eval clang -std=c11 -g -O1 -DHAVE_STRUCT_TIMESPEC -DHAVE_PTHREAD \
   $MESON_DEFS $INCLUDES \
   -c "$HERE/agx3c.c" -o "$HERE/agx3c.o"

# shellcheck disable=SC2086
clang++ \
   -std=c++17 -g -O1 \
   "$HERE/agx3c.o" \
   "$MESA_BUILD/src/aurora/compiler/libasahi_compiler.a" \
   "$MESA_BUILD/src/aurora/compiler/libagx3_compose.a" \
   "$MESA_BUILD/src/aurora/isa/libagx2_disasm.a" \
   "$MESA_BUILD/src/aurora/isa/libagx3b_disasm.a" \
   "$MESA_BUILD/src/aurora/isa/libagx3c_disasm.a" \
   "$MESA_BUILD/src/aurora/isa/libagx3d_disasm.a" \
   "$MESA_BUILD/src/compiler/nir/libnir.a" \
   "$MESA_BUILD/src/compiler/libcompiler.a" \
   "$MESA_BUILD/src/util/libmesa_util.a" \
   "$MESA_BUILD/src/util/libmesa_util_simd.a" \
   "$MESA_BUILD/src/util/blake3/libblake3.a" \
   "$MESA_BUILD/src/c11/impl/libmesa_util_c11.a" \
   "$MESA_BUILD/src/compiler/spirv/libvtn.a" \
   -L"$SPIRV_TOOLS" -lSPIRV-Tools-link -lSPIRV-Tools-opt -lSPIRV-Tools \
   -L"$ZSTD" -lzstd -lz -lm \
   -Wl,-rpath,"$SPIRV_TOOLS" -Wl,-rpath,"$ZSTD" \
   -o "$HERE/agx3c"

rm -f "$HERE/agx3c.o"
echo "built $HERE/agx3c"