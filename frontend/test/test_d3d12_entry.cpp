/* dxdirect D3D12 frontend — bootstrap entry test.
 *
 * Proves the standard first call of any D3D12 app works: D3D12CreateDevice
 * -> ID3D12Device, then the full F0 compute spine through it (queue, fence,
 * allocator, list, compute pipeline, dispatch, execute, signal, wait). */

#define COM_NO_WINDOWS_H 1

#include <dxd_fe/d3d12_entry.h>

#include <cstdio>

using namespace dxd::fe::com;

static const unsigned char kFakeCS[] = {0xd6, 0xa3, 0xf8, 0x5c, 0x01, 0x00, 0x00, 0x00};

#define CHECK_HR(expr)                                                              \
    do {                                                                            \
        const HRESULT hr_ = (expr);                                                 \
        if (FAILED(hr_)) {                                                          \
            std::fprintf(stderr, "FAIL %s:%d: %s -> 0x%08lX\n", __FILE__, __LINE__, \
                         #expr, static_cast<unsigned long>(hr_));                   \
            return 1;                                                               \
        }                                                                           \
    } while (0)

#define CHECK_TRUE(expr)                                                            \
    do {                                                                            \
        if (!(expr)) {                                                              \
            std::fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #expr);    \
            return 1;                                                               \
        }                                                                           \
    } while (0)

int main()
{
    /* ---- bootstrap through the standard entry point ---- */
    ID3D12Device *device = nullptr;
    CHECK_HR(D3D12CreateDevice(nullptr, D3D_FEATURE_LEVEL_1_0_CORE, &IID_ID3D12Device,
                               reinterpret_cast<void **>(&device)));
    CHECK_TRUE(device != nullptr);

    /* argument validation */
    void *dummy = nullptr;
    CHECK_TRUE(D3D12CreateDevice(nullptr, D3D_FEATURE_LEVEL_1_0_CORE, &IID_ID3D12Device, nullptr) ==
               E_POINTER);
    CHECK_TRUE(D3D12CreateDevice(nullptr, static_cast<D3D_FEATURE_LEVEL>(0x0000), &IID_ID3D12Device,
                                 &dummy) == E_INVALIDARG);

    /* ---- the full compute spine through the bootstrapped device ---- */
    ID3D12CommandQueue *queue = nullptr;
    D3D12_COMMAND_QUEUE_DESC qdesc{};
    qdesc.Type = D3D12_COMMAND_LIST_TYPE_COMPUTE;
    CHECK_HR(device->CreateCommandQueue(&qdesc, &IID_ID3D12CommandQueue,
                                        reinterpret_cast<void **>(&queue)));

    ID3D12Fence *fence = nullptr;
    CHECK_HR(device->CreateFence(0, D3D12_FENCE_FLAG_NONE, &IID_ID3D12Fence,
                                 reinterpret_cast<void **>(&fence)));

    ID3D12CommandAllocator *alloc = nullptr;
    CHECK_HR(device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE,
                                            &IID_ID3D12CommandAllocator,
                                            reinterpret_cast<void **>(&alloc)));
    CHECK_HR(alloc->Reset());

    ID3D12GraphicsCommandList *list = nullptr;
    CHECK_HR(device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, alloc, nullptr,
                                       &IID_ID3D12GraphicsCommandList,
                                       reinterpret_cast<void **>(&list)));

    ID3D12PipelineState *pso = nullptr;
    D3D12_COMPUTE_PIPELINE_STATE_DESC pdesc{};
    pdesc.CS.pShaderBytecode = kFakeCS;
    pdesc.CS.BytecodeLength = sizeof(kFakeCS);
    CHECK_HR(device->CreateComputePipelineState(&pdesc, &IID_ID3D12PipelineState,
                                                reinterpret_cast<void **>(&pso)));

    list->SetPipelineState(pso);
    list->Dispatch(1, 1, 1);
    CHECK_HR(list->Close());

    ID3D12CommandList *cmd_list = nullptr;
    CHECK_HR(list->QueryInterface(&IID_ID3D12CommandList, reinterpret_cast<void **>(&cmd_list)));
    queue->ExecuteCommandLists(1, &cmd_list);
    auto *queue_impl = static_cast<CommandQueue *>(queue);
    CHECK_TRUE(queue_impl->last_hresult() == S_OK);
    const uint64_t submitted = queue_impl->last_value();
    CHECK_TRUE(submitted >= 1);
    cmd_list->Release();

    CHECK_HR(queue->Signal(fence, submitted));
    {
        auto *fence_impl = static_cast<Fence *>(fence);
        CHECK_HR(fence_impl->WaitUntilCompleted());
    }
    CHECK_TRUE(fence->GetCompletedValue() == submitted);

    /* ---- teardown ---- */
    pso->Release();
    list->Release();
    alloc->Release();
    fence->Release();
    queue->Release();
    device->Release();

    std::printf("d3d12 entry bootstrap + compute spine (%s): OK (fence value %llu)\n",
                select_backend_kind() == DXD_BACKEND_AGX ? "agx-gpu" : "mock",
                static_cast<unsigned long long>(submitted));
    return 0;
}