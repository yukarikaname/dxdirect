# Vendored: Microsoft DirectX-Headers

- Source: https://github.com/microsoft/DirectX-Headers
- Ref: main @ 364a2f4446b845e2046b3121a5d315e9e4e12f78 (fetched 2026-12-25 via codeload tarball)
- License: MIT (see LICENSE)
- Contents: include/directx only (39 headers, ~4.5 MB); d3d12.h pulls in
  d3d12sdklayers.h / d3dcommon.h / dxgiformat.h / dxgicommon.h from here.
- Non-Windows builds: include with COM_NO_WINDOWS_H defined and
  frontend/shim on the include path (winshim.h + rpc.h/rpcndr.h/oaidl.h/
  ocidl.h/winapifamily.h stand-ins). PE builds use the mingw toolchain's own
  windows.h instead. Verified: full C++ interface chain compiles and is
  implementable on macOS arm64 (frontend/test/test_d3d12_headers.cpp).
