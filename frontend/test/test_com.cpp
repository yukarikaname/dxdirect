/* Host test for the frontend COM core: Typed instantiation, vtable wiring,
 * back-pointer resolution, refcounting, and the E_NOTIMPL/ApiError
 * discipline. No DirectX headers needed — a minimal IFoo stands in. */
#include <dxd_fe/com.h>
#include <dxd_fe/errors.h>

#include <cstdio>
#include <cstdlib>

/* Always-on check: test assertions must not compile out under NDEBUG
 * (CMake Release defines it). */
#define CHECK(cond) \
    do { if (!(cond)) { std::fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #cond); std::abort(); } } while (0)

namespace {

using namespace dxd::fe;

struct IFooVtbl {
    HRESULT (*bar)(void *self);
    HRESULT (*missing)(void *self);
};
struct IFoo {
    const IFooVtbl *lpVtbl;
};

HRESULT foo_bar(void *self)
{
    (void)self;
    return S_OK;
}

HRESULT foo_throws(void *self)
{
    (void)self;
    throw ApiError{E_INVALIDARG};
}

constexpr IFooVtbl k_vtbl{&protected_call<&foo_bar>::call,
                          &protected_call<&foo_throws>::call};

} // namespace

namespace dxd::fe {
template <> struct vtable_source<IFooVtbl> {
    static IFooVtbl get() { return k_vtbl; }
};
} // namespace dxd::fe

namespace {

struct Foo : Typed<IFoo, IFooVtbl, Kind::device> {
    Foo() = default;
};

} // namespace

int main()
{
    Foo foo;
    IFoo *iface = static_cast<IFoo *>(foo.interface_ptr());

    /* vtable + back-pointer wiring */
    CHECK(iface->lpVtbl == &Foo::table);
    CHECK(iface->lpVtbl->bar == &protected_call<&foo_bar>::call);
    CHECK(object(iface) == static_cast<Object *>(&foo));
    CHECK(foo.kind == Kind::device);

    /* implemented slot passes S_OK; throwing slot converts to its HRESULT */
    CHECK(iface->lpVtbl->bar(iface) == S_OK);
    CHECK(iface->lpVtbl->missing(iface) == E_INVALIDARG);

    /* unimplemented-slot discipline: HRESULT slots return E_NOTIMPL;
     * void slots latch it (device-removed placeholder) */
    CHECK(unsupported<HRESULT (*)(void *)>::call(nullptr) == E_NOTIMPL);
    last_error() = S_OK;
    unsupported<void (*)(void *)>::call(nullptr);
    CHECK(last_error() == E_NOTIMPL);

    /* refcounting */
    Object *o = &foo;
    {
        Ref<Object> r{o};
        CHECK(o->refs == 2);
        Ref<Object> r2{std::move(r)};
        CHECK(o->refs == 2 && !r);
    }
    CHECK(o->refs == 1);

    std::puts("com core OK");
    return 0;
}