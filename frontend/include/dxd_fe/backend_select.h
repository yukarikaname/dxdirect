/* dxd_fe/backend_select.h — backend selection for the frontend tests and
 * the D3D12CreateDevice entry point.
 *
 * DXD_TEST_BACKEND=agx selects the real AGX backend (Apple Silicon only);
 * anything else — or any other platform — keeps the mock. The AGX backend
 * executes real GPU work (BO memory, GPU copies via the native session);
 * the mock keeps the semantic-only spine testable everywhere. */
#ifndef DXD_FE_BACKEND_SELECT_H
#define DXD_FE_BACKEND_SELECT_H

#include <dxd.h>

#include <cstdlib>
#include <cstring>

namespace dxd {
namespace fe {
namespace com {

inline int32_t select_backend_kind(void)
{
#if defined(__APPLE__) && defined(__aarch64__)
    const char *kind = std::getenv("DXD_TEST_BACKEND");
    if (kind != nullptr && std::strcmp(kind, "agx") == 0) {
        return DXD_BACKEND_AGX;
    }
#endif
    return DXD_BACKEND_MOCK;
}

} // namespace com
} // namespace fe
} // namespace dxd

#endif /* DXD_FE_BACKEND_SELECT_H */