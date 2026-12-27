/* dxdirect D3D12 frontend — COM core.
 *
 * Object model follows Native-DX12-Linux src/frontend/runtime.cpp (the proven
 * compute-first D3D12 COM subset shape): Object + Box<I> + Typed<I, V, Kind>
 * + Ref<T>. Interface and vtable types come from the D3D12 header set
 * (DirectX-Headers) in real use; this core is header-only and dependency-free
 * so it can be exercised without them (see frontend/test/test_com.cpp).
 *
 * Design: docs/FRONTEND-D3D12.md (§3). */
#pragma once

#include <atomic>
#include <cstdint>
#include <utility>

namespace dxd {
namespace fe {

enum class Kind : std::uint32_t {
    device,
    resource,
    allocator,
    list,
    queue,
    fence,
    root,
    heap,
    pipeline,
};

struct Object {
    std::atomic<std::uint32_t> refs{1};
    void *owner; /* the owning device object, for removal propagation */
    Kind kind;
    explicit Object(Kind k) : owner(nullptr), kind(k) {}
    virtual ~Object() = default;
    Object(const Object &) = delete;
    Object &operator=(const Object &) = delete;
    virtual void *interface_ptr() = 0;
    std::uint32_t add() { return ++refs; }
    std::uint32_t release()
    {
        const std::uint32_t n = --refs;
        if (!n) delete this;
        return n;
    }
};

template <class I> struct Box { I iface; Object *object; };

template <class I> Object *object(I *p)
{
    return reinterpret_cast<Box<I> *>(p)->object;
}

/* Per-vtable fill, mirroring runtime.cpp's `template<class V> V defaults()`
 * + vtables.inc: specialize to return the fully wrapped vtable (protected_call
 * for implemented slots, unsupported for the rest). Forgetting the
 * specialization is a compile error — gaps fail loudly. */
template <class V> struct vtable_source;

template <class I, class V, Kind K> struct Typed : Object {
    using Interface = I;
    using VTable = V;
    inline static V table = vtable_source<V>::get();
    Box<I> box;
    Typed() : Object(K), box{{&table}, this} {}
    void *interface_ptr() override { return &box.iface; }
};

template <class T> class Ref {
    T *p = nullptr;
public:
    Ref() = default;
    explicit Ref(T *v) : p(v) { if (p) p->add(); }
    Ref(const Ref &r) : Ref(r.p) {}
    Ref(Ref &&r) noexcept : p(std::exchange(r.p, nullptr)) {}
    ~Ref() { if (p) p->release(); }
    Ref &operator=(Ref r) noexcept { std::swap(p, r.p); return *this; }
    T *get() const { return p; }
    T *operator->() const { return p; }
    explicit operator bool() const { return p != nullptr; }
};

} // namespace fe
} // namespace dxd