/* dxdirect D3D12 frontend — standard bootstrap entry.
 *
 * D3D12CreateDevice is the first call every D3D12 app (and Wine's d3d12
 * core) makes. The vendored Microsoft headers declare it as an extern
 * function; since we link no d3d12.dll, the frontend provides the
 * definition here. Adapter enumeration does not exist yet — pAdapter is
 * ignored and the device is created on the best available dxd backend
 * (currently the mock; AGX/NVIDIA wire in here as dxd-core Backend
 * implementations land).
 *
 * Requires COM_NO_WINDOWS_H + frontend/shim on the include path for native
 * builds (see third_party/directx-headers/PROVENANCE.md). */
#pragma once

#ifndef COM_NO_WINDOWS_H
#define COM_NO_WINDOWS_H 1
#endif

#include <d3d12.h>
#include <dxd.h>

#include <dxd_fe/backend_select.h>
#include <dxd_fe/d3d12_com.h>

#include <new>

namespace dxd {
namespace fe {
namespace com {

/* Backend selection: shared with the frontend tests
 * (dxd_fe/backend_select.h) — DXD_TEST_BACKEND=agx runs the whole COM
 * spine on the real GPU. */

} // namespace com
} // namespace fe
} // namespace dxd

/* The vendored header declares this inside its extern "C" block, so the
 * definition carries C language linkage. */
extern "C" HRESULT WINAPI D3D12CreateDevice(IUnknown *p_adapter,
                                            D3D_FEATURE_LEVEL minimum_feature_level,
                                            REFIID riid,
                                            void **pp_device)
{
    using namespace dxd::fe::com;

    if (pp_device == nullptr) {
        return E_POINTER;
    }
    *pp_device = nullptr;
    if (minimum_feature_level < D3D_FEATURE_LEVEL_1_0_CORE) {
        return E_INVALIDARG;
    }
    (void)p_adapter; /* no adapter enumeration yet */

    dxd_device *raw = nullptr;
    const int32_t rc = dxd_device_create(select_backend_kind(), &raw);
    if (rc != DXD_OK || raw == nullptr) {
        return hresult_from_dxd(rc != DXD_OK ? rc : DXD_ERR_BACKEND);
    }

    Device *device = new (std::nothrow) Device(raw);
    if (device == nullptr) {
        dxd_device_destroy(raw);
        return E_OUTOFMEMORY;
    }
    /* create_and_query hands the caller exactly one reference (QI +1, then
     * its own Release drops the construction reference); on a failed QI the
     * object deletes itself. No extra Release here — that would drop the
     * caller's reference out from under pp_device. */
    return create_and_query(device, riid, pp_device);
}