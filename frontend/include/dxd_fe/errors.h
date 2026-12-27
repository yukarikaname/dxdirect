/* dxdirect D3D12 frontend — HRESULT discipline.
 *
 * Follows Native-DX12-Linux src/frontend/runtime.cpp exactly: vtable
 * implementations may throw ApiError{hr}; protected_call converts it to the
 * slot's return (HRESULT slots return the code; void slots latch it — the
 * full frontend latches onto the owning Device for GetDeviceRemovedReason,
 * the skeleton keeps a thread-local placeholder); unimplemented slots use
 * unsupported (E_NOTIMPL) so gaps fail loudly instead of silently
 * succeeding. Design: docs/FRONTEND-D3D12.md (§3). */
#pragma once

#include <cstdint>
#include <new>
#include <type_traits>

namespace dxd {
namespace fe {

using HRESULT = std::int32_t;

inline constexpr HRESULT S_OK = 0;
inline constexpr HRESULT E_FAIL = static_cast<HRESULT>(0x80004005);
inline constexpr HRESULT E_NOTIMPL = static_cast<HRESULT>(0x80004001);
inline constexpr HRESULT E_INVALIDARG = static_cast<HRESULT>(0x80070057);
inline constexpr HRESULT E_OUTOFMEMORY = static_cast<HRESULT>(0x8007000E);
inline constexpr HRESULT E_UNEXPECTED = static_cast<HRESULT>(0x8000FFFF);

struct ApiError {
    HRESULT hr;
};

/* Placeholder for the device error latch (runtime.cpp latches void-slot
 * failures onto the Device object). */
inline HRESULT &last_error()
{
    static thread_local HRESULT hr = S_OK;
    return hr;
}

template <class R> R failure(void *owner, HRESULT hr)
{
    (void)owner;
    if constexpr (std::is_same_v<R, HRESULT>) return hr;
    else
    {
        last_error() = hr;
        if constexpr (!std::is_void_v<R>) return R{};
    }
}

template <auto F> struct protected_call;

template <class R, class I, class... A, R (*F)(I *, A...)>
struct protected_call<F> {
    static R call(I *self, A... args) noexcept
    {
        try {
            if constexpr (std::is_void_v<R>) { F(self, args...); }
            else { return F(self, args...); }
        } catch (const ApiError &e) {
            return failure<R>(nullptr, e.hr);
        } catch (const std::bad_alloc &) {
            return failure<R>(nullptr, E_OUTOFMEMORY);
        } catch (...) {
            return failure<R>(nullptr, E_FAIL);
        }
    }
};

template <class F> struct unsupported;

template <class R, class I, class... A>
struct unsupported<R (*)(I *, A...)> {
    static R call(I *, A...) noexcept { return failure<R>(nullptr, E_NOTIMPL); }
};

} // namespace fe
} // namespace dxd