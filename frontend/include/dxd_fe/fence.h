/* dxdirect D3D12 frontend — D3D12-style fence wrapper over the dxd C ABI (v3).
 *
 * This is the shape the real ID3D12Fence / ID3D12CommandQueue COM objects
 * expose (Signal / GetCompletedValue / WaitUntilCompleted), minus the vtable
 * machinery that arrives with the DirectX-Headers dependency. The queue-wide
 * monotonic timeline lives in the device; a fence is a (queue, value) pair
 * (docs/FRONTEND-D3D12.md §5 G1). SetEventOnCompletion is frontend-side:
 * poll TryGetValue and set your own OS event. */
#pragma once

#include <dxd.h>

#include <cstdint>
#include <stdexcept>
#include <utility>

namespace dxd {
namespace fe {

/* RAII owner of one dxd_fence handle. Not copyable; movable. */
class Fence {
public:
    Fence(const Fence &) = delete;
    Fence &operator=(const Fence &) = delete;

    Fence(Fence &&other) noexcept
        : device_(other.device_), handle_(other.handle_)
    {
        other.handle_ = nullptr;
    }

    Fence &operator=(Fence &&other) noexcept
    {
        if (this != &other) {
            if (handle_) {
                dxd_fence_destroy(handle_);
            }
            device_ = other.device_;
            handle_ = other.handle_;
            other.handle_ = nullptr;
        }
        return *this;
    }

    /* ID3D12Device::CreateFence(initialValue). */
    Fence(dxd_device *device, std::uint64_t initial) : device_(device)
    {
        if (device == nullptr) {
            throw std::invalid_argument("dxdirect frontend: null device");
        }
        if (dxd_fence_create(device, initial, &handle_) != DXD_OK) {
            throw std::runtime_error(dxd_last_error());
        }
    }

    ~Fence()
    {
        if (handle_) {
            dxd_fence_destroy(handle_);
        }
    }

    /* ID3D12CommandQueue::Signal(fence, value): submit `list`; the fence
     * binds the submission's timeline value. Returns the bound value. */
    std::uint64_t Signal(dxd_command_list *list)
    {
        std::uint64_t value = 0;
        if (dxd_fence_signal(device_, list, handle_, &value) != DXD_OK) {
            throw std::runtime_error(dxd_last_error());
        }
        return value;
    }

    /* ID3D12Fence::GetCompletedValue. Non-const: the ABI advances the
     * tracked completed value when the timeline passes the pending value. */
    std::uint64_t GetCompletedValue()
    {
        std::uint64_t value = 0;
        if (dxd_fence_get_value(device_, handle_, &value) != DXD_OK) {
            throw std::runtime_error(dxd_last_error());
        }
        return value;
    }

    /* ID3D12Fence::WaitUntilCompleted (blocking; an unsignaled fence
     * returns immediately). */
    void WaitUntilCompleted()
    {
        if (dxd_fence_wait(device_, handle_) != DXD_OK) {
            throw std::runtime_error(dxd_last_error());
        }
    }

    /* SetEventOnCompletion support: non-blocking observation. The frontend
     * polls this and sets its own OS event when GetCompletedValue-style
     * progress reaches the wanted value. */
    bool TryGetValue(std::uint64_t *out)
    {
        if (out == nullptr) {
            return false;
        }
        return dxd_fence_get_value(device_, handle_, out) == DXD_OK;
    }

    dxd_fence *get() const { return handle_; }

private:
    dxd_device *device_;
    dxd_fence *handle_ = nullptr;
};

} // namespace fe
} // namespace dxd