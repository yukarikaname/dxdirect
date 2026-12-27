# Fallback build path (CMakeLists.txt is the intended build system; both are
# kept green). The COM-over-ABI test needs libdxd: run `cargo build -p dxd-ffi`
# at the repo root first.
CXX ?= c++
CXXFLAGS ?= -std=c++20 -Wall -Wextra -Werror -Iinclude

.PHONY: test test-agx clean
test: test_com d3d12-headers-check test_d3d12_com test_d3d12_entry
	./test_com
	./test_d3d12_com
	./test_d3d12_entry

# The COM spine against the real GPU (Apple Silicon only; needs libdxd built
# with the dxd-agx backend). Mock semantics stay identical — dispatch is
# validation-only on both backends; copies execute on the GPU.
test-agx: test_com d3d12-headers-check test_d3d12_com test_d3d12_entry
	DXD_TEST_BACKEND=agx ./test_com
	DXD_TEST_BACKEND=agx ./test_d3d12_com
	DXD_TEST_BACKEND=agx ./test_d3d12_entry

DXD_DX_HEADERS := ../third_party/directx-headers/directx
DXD_SHIM := shim
DXD_COM_FLAGS := -Wno-unknown-pragmas -I$(DXD_SHIM) -I$(DXD_DX_HEADERS) \
  -Igenerated -I../include

d3d12-headers-check:
	$(CXX) $(CXXFLAGS) -Wno-unknown-pragmas -fsyntax-only \
	  -I$(DXD_SHIM) -I$(DXD_DX_HEADERS) test/test_d3d12_headers.cpp
	@echo "d3d12 headers + shim: OK"

test_com: test/test_com.cpp include/dxd_fe/com.h include/dxd_fe/errors.h
	$(CXX) $(CXXFLAGS) test/test_com.cpp -o $@

# F0 COM classes + end-to-end mock test over libdxd (dxd-ffi cdylib).
test_d3d12_com: test/test_d3d12_com.cpp src/d3d12_com_iids.cpp \
    include/dxd_fe/d3d12_com.h generated/d3d12_com_gen.inc
	$(CXX) $(CXXFLAGS) $(DXD_COM_FLAGS) test/test_d3d12_com.cpp \
	  src/d3d12_com_iids.cpp -L../target/debug -ldxd -o $@

# Bootstrap entry (D3D12CreateDevice) + compute spine through it.
test_d3d12_entry: test/test_d3d12_entry.cpp src/d3d12_com_iids.cpp \
    include/dxd_fe/d3d12_entry.h include/dxd_fe/d3d12_com.h generated/d3d12_com_gen.inc
	$(CXX) $(CXXFLAGS) $(DXD_COM_FLAGS) test/test_d3d12_entry.cpp \
	  src/d3d12_com_iids.cpp -L../target/debug -ldxd -o $@

generated/d3d12_com_gen.inc: ../tools/gen_d3d12_com.py \
    ../third_party/directx-headers/directx/d3d12.h
	python3 ../tools/gen_d3d12_com.py

clean:
	rm -f test_com test_d3d12_com test_d3d12_entry