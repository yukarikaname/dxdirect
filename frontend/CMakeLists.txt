cmake_minimum_required(VERSION 3.20)
project(dxd_fe CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

# Header-only COM core + HRESULT discipline; real interfaces arrive with the
# DirectX-Headers dependency (docs/FRONTEND-D3D12.md §6).
add_library(dxd_fe INTERFACE)
target_include_directories(dxd_fe INTERFACE
    ${CMAKE_CURRENT_SOURCE_DIR}/include
    ${CMAKE_CURRENT_SOURCE_DIR}/../include)  # dxd.h (C ABI v3 fence wrapper)

enable_testing()
add_executable(test_com test/test_com.cpp)
target_link_libraries(test_com PRIVATE dxd_fe)
target_compile_options(test_com PRIVATE -Wall -Wextra -Werror)
add_test(NAME com COMMAND test_com)

# Vendored Microsoft DirectX-Headers compile on native toolchains through
# frontend/shim (COM_NO_WINDOWS_H). Provenance: third_party/directx-headers/
# PROVENANCE.md. PE builds use the mingw toolchain's own windows.h instead.
add_executable(test_d3d12_headers test/test_d3d12_headers.cpp)
target_include_directories(test_d3d12_headers PRIVATE
    ${CMAKE_CURRENT_SOURCE_DIR}/shim
    ${CMAKE_CURRENT_SOURCE_DIR}/../third_party/directx-headers/directx)
target_compile_options(test_d3d12_headers PRIVATE
    -Wall -Wextra -Werror -Wno-unknown-pragmas)
add_test(NAME d3d12_headers COMMAND test_d3d12_headers)

# ---- F0 COM classes over the dxd C ABI (mock end-to-end) ----
# libdxd is the dxd-ffi cdylib; build it first with `cargo build -p dxd-ffi`
# at the repo root (or point -DDXD_LIBDXD=... at an existing dylib/so).
set(DXD_LIBDXD "" CACHE FILEPATH "path to libdxd (dxd-ffi cdylib)")
if(DXD_LIBDXD STREQUAL "")
    # find_library refuses to search when a cache entry already exists, so
    # the result lands in a private variable.
    find_library(DXD_LIBDXD_LIB NAMES dxd
        PATHS
            ${CMAKE_CURRENT_SOURCE_DIR}/../target/debug
            ${CMAKE_CURRENT_SOURCE_DIR}/../target/release
        NO_DEFAULT_PATH)
    if(DXD_LIBDXD_LIB)
        set(DXD_LIBDXD ${DXD_LIBDXD_LIB} CACHE FILEPATH "" FORCE)
    endif()
endif()
if(DXD_LIBDXD STREQUAL "")
    message(FATAL_ERROR
        "libdxd not found; run 'cargo build -p dxd-ffi' at the repo root "
        "or configure -DDXD_LIBDXD=/path/to/libdxd.dylib")
endif()

# Generated COM scaffolding (IID stubs); regenerate with
# `python3 tools/gen_d3d12_com.py` after touching the vendored headers.
add_library(dxd_fe_com STATIC src/d3d12_com_iids.cpp)
target_include_directories(dxd_fe_com PUBLIC
    ${CMAKE_CURRENT_SOURCE_DIR}/include
    ${CMAKE_CURRENT_SOURCE_DIR}/generated
    ${CMAKE_CURRENT_SOURCE_DIR}/shim
    ${CMAKE_CURRENT_SOURCE_DIR}/../third_party/directx-headers/directx
    ${CMAKE_CURRENT_SOURCE_DIR}/../include)
target_link_libraries(dxd_fe_com PUBLIC ${DXD_LIBDXD})
target_compile_options(dxd_fe_com PRIVATE -Wall -Wextra -Werror -Wno-unknown-pragmas)

add_executable(test_d3d12_com test/test_d3d12_com.cpp)
target_link_libraries(test_d3d12_com PRIVATE dxd_fe_com)
target_compile_options(test_d3d12_com PRIVATE -Wall -Wextra -Werror -Wno-unknown-pragmas)
add_test(NAME d3d12_com COMMAND test_d3d12_com)

# Bootstrap entry (D3D12CreateDevice) + compute spine through it.
add_executable(test_d3d12_entry test/test_d3d12_entry.cpp)
target_link_libraries(test_d3d12_entry PRIVATE dxd_fe_com)
target_compile_options(test_d3d12_entry PRIVATE -Wall -Wextra -Werror -Wno-unknown-pragmas)
add_test(NAME d3d12_entry COMMAND test_d3d12_entry)