/* dxdirect frontend shim — stand-in for the Windows SDK rpc.h.
 * d3d12.h includes it unconditionally; it needs no RPC machinery beyond the
 * version gates, so pull in the base shim. */
#pragma once
#include "winshim.h"
#ifndef __REQUIRED_RPCSAL_H_VERSION__
#define __REQUIRED_RPCSAL_H_VERSION__ 100
#endif

/* Minimal RPC surface referenced by the DirectX headers (d3dcommon.h). */
typedef void *RPC_IF_HANDLE;
typedef unsigned long RPCOLEACTCTX;
