#define COM_NO_WINDOWS_H 1
#include <d3d12.h>
#include <type_traits>

/* The C++ interface chain must be complete and inheritable. */
static_assert(std::is_base_of_v<IUnknown, ID3D12Fence>);
static_assert(std::is_base_of_v<IUnknown, ID3D12Device>);
static_assert(std::is_base_of_v<IUnknown, ID3D12CommandQueue>);
static_assert(std::is_base_of_v<IUnknown, ID3D12GraphicsCommandList>);
static_assert(std::is_base_of_v<IUnknown, ID3D12CommandAllocator>);
static_assert(std::is_base_of_v<IUnknown, ID3D12Resource>);

/* A concrete implementer of the F0 subset must be writable. */
struct TestFence : public ID3D12Fence {
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID, void **) override { return E_NOTIMPL; }
    ULONG STDMETHODCALLTYPE AddRef() override { return 1; }
    ULONG STDMETHODCALLTYPE Release() override { return 1; }
    HRESULT STDMETHODCALLTYPE GetPrivateData(REFGUID, UINT *, void *) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE SetPrivateData(REFGUID, UINT, const void *) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE SetPrivateDataInterface(REFGUID, const IUnknown *) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE SetName(LPCWSTR) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE GetDevice(REFIID, void **) override { return E_NOTIMPL; }
    UINT64 STDMETHODCALLTYPE GetCompletedValue() override { return 0; }
    HRESULT STDMETHODCALLTYPE SetEventOnCompletion(UINT64, HANDLE) override { return S_OK; }
    HRESULT STDMETHODCALLTYPE Signal(UINT64) override { return S_OK; }
};

/* Descriptor structs used by F0. */
D3D12_COMMAND_QUEUE_DESC g_queue_desc{};

int main() { return 0; }
