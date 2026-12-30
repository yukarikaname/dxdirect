#!/bin/sh
# Build the dxdirect Vulkan ICD skeleton dylib.
# Needs: brew vulkan-headers (vulkan/vulkan.h), macOS IOKit/CoreFoundation.
set -e
HERE="$(cd "$(dirname "$0")" && pwd)"
VH="${VULKAN_HEADERS:-/opt/homebrew/include}"
if [ ! -f "$VH/vulkan/vulkan.h" ]; then
   VH="$(brew --prefix vulkan-headers 2>/dev/null)/include"
fi
if [ ! -f "$VH/vulkan/vulkan.h" ]; then
   echo "dxd-vk: vulkan/vulkan.h not found (brew install vulkan-headers)" >&2
   exit 1
fi
# Baked-in defaults for the libdxd compute ABI and the agx3c compiler
# (both overridable at runtime via DXD_LIB / DXD_AGX3C).
DXD_LIB_DEFAULT="${DXD_LIB:-$HERE/../../target/debug/libdxd.dylib}"
DXD_AGX3C_DEFAULT="${DXD_AGX3C:-$HERE/../agx3c/agx3c}"
DXD_TRI_CAP_DEFAULT="${DXD_TRI_CAP:-../../backends/agx/refs/tri_m6.cap}"

clang -dynamiclib -O2 -Wall -Wextra -o "$HERE/libdxd_vk.dylib" \
   "$HERE/dxd_vk_icd.c" -I"$VH" \
   "-DDD_LIB_DEFAULT=\"$DXD_LIB_DEFAULT\"" \
   "-DDD_AGX3C_DEFAULT=\"$DXD_AGX3C_DEFAULT\"" \
   "-DDD_TRI_CAP_DEFAULT=\"$DXD_TRI_CAP_DEFAULT\"" \
   -framework IOKit -framework CoreFoundation -lobjc \
   -install_name "@rpath/libdxd_vk.dylib"

# Generated manifest with the absolute dylib path (the loader requires one).
mkdir -p "$HERE/build"
sed "s|TOOLS_DIR|$HERE|" "$HERE/dxdirect.json" > "$HERE/build/dxdirect.json"
echo "built $HERE/libdxd_vk.dylib"
echo "manifest: $HERE/build/dxdirect.json"