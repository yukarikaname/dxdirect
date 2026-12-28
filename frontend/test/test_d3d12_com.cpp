/* dxdirect D3D12 frontend — F0 end-to-end test over the dxd C ABI (mock).
 *
 * Exercises the real COM path with real vtables and refcounts:
 *   Device -> CreateCommandQueue/CreateFence/CreateCommandAllocator/
 *   CreateCommandList/CreateComputePipelineState ->
 *   SetPipelineState/Dispatch/Close -> ExecuteCommandLists ->
 *   Queue::Signal -> fence wait -> GetCompletedValue.
 *
 * Links against libdxd (dxd-ffi cdylib). */

#define COM_NO_WINDOWS_H 1

#include <dxd_fe/backend_select.h>
#include <dxd_fe/d3d12_com.h>

#include <cstdio>
#include <cstring>

using namespace dxd::fe::com;

/* The mock accepts any non-empty bytecode. */
static const unsigned char kFakeCS[] = {0xd6, 0xa3, 0xf8, 0x5c, 0x01, 0x00, 0x00, 0x00};

/* Always-on checks: the test must stay meaningful under -DNDEBUG. */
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

static HRESULT make_buffer_resource(ID3D12Device *device, UINT64 width,
                                     ID3D12Resource **out)
{
    D3D12_RESOURCE_DESC bd{};
    bd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    bd.Width = width;
    bd.Height = 1;
    bd.DepthOrArraySize = 1;
    bd.MipLevels = 1;
    bd.Format = DXGI_FORMAT_UNKNOWN;
    bd.SampleDesc.Count = 1;
    return device->CreateCommittedResource(nullptr, D3D12_HEAP_FLAG_NONE, &bd,
                                           D3D12_RESOURCE_STATE_COMMON, nullptr,
                                           &IID_ID3D12Resource, reinterpret_cast<void **>(out));
}

/* Copy the 4x4 render target into the staging buffer, submit, wait, and
 * verify every texel equals `expected`. Returns 0 on success. */
static int read_rt_check(ID3D12Device *device, ID3D12CommandQueue *queue,
                         CommandQueue *queue_impl, ID3D12Fence *fence, ID3D12Resource *rt,
                         ID3D12Resource *rb, const uint8_t expected[4], const char *what)
{
    ID3D12CommandAllocator *rb_alloc = nullptr;
    CHECK_HR(device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY,
                                            &IID_ID3D12CommandAllocator,
                                            reinterpret_cast<void **>(&rb_alloc)));
    CHECK_HR(rb_alloc->Reset());
    ID3D12GraphicsCommandList *rb_list = nullptr;
    CHECK_HR(device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, rb_alloc, nullptr,
                                       &IID_ID3D12GraphicsCommandList,
                                       reinterpret_cast<void **>(&rb_list)));
    D3D12_TEXTURE_COPY_LOCATION rt_loc{};
    rt_loc.pResource = rt;
    rt_loc.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
    rt_loc.SubresourceIndex = 0;
    D3D12_TEXTURE_COPY_LOCATION buf_loc{};
    buf_loc.pResource = rb;
    buf_loc.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
    buf_loc.PlacedFootprint.Offset = 0;
    buf_loc.PlacedFootprint.Footprint.Width = 4;
    buf_loc.PlacedFootprint.Footprint.Height = 4;
    buf_loc.PlacedFootprint.Footprint.Depth = 1;
    buf_loc.PlacedFootprint.Footprint.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    rb_list->CopyTextureRegion(&buf_loc, 0, 0, 0, &rt_loc, nullptr);
    CHECK_HR(rb_list->Close());
    ID3D12CommandList *rb_cl = nullptr;
    CHECK_HR(rb_list->QueryInterface(&IID_ID3D12CommandList,
                                     reinterpret_cast<void **>(&rb_cl)));
    queue->ExecuteCommandLists(1, &rb_cl);
    if (queue_impl->last_hresult() != S_OK) {
        std::fprintf(stderr, "FAIL %s: readback execute failed (0x%08lX)\n", what,
                     static_cast<unsigned long>(queue_impl->last_hresult()));
        return 1;
    }
    const uint64_t submitted_rb = queue_impl->last_value();
    rb_cl->Release();
    CHECK_HR(queue->Signal(fence, submitted_rb));
    {
        auto *f = static_cast<Fence *>(fence);
        CHECK_HR(f->WaitUntilCompleted());
    }
    void *map = nullptr;
    CHECK_HR(rb->Map(0, nullptr, &map));
    const uint8_t *bytes = static_cast<const uint8_t *>(map);
    int bad = 0;
    for (int i = 0; i < 16; ++i) {
        for (int c = 0; c < 4; ++c) {
            if (bytes[i * 4 + c] != expected[c]) {
                if (bad == 0) {
                    std::fprintf(stderr, "FAIL %s texel %d channel %d: got %u want %u\n", what,
                                 i, c, bytes[i * 4 + c], expected[c]);
                }
                ++bad;
            }
        }
    }
    rb->Unmap(0, nullptr);
    rb_list->Release();
    rb_alloc->Release();
    return bad == 0 ? 0 : 1;
}

int main()
{
    /* ---- device (select_backend_kind: mock, or the real GPU with
     * DXD_TEST_BACKEND=agx) wrapped in the COM Device ---- */
    dxd_device *raw = nullptr;
    if (dxd_device_create(select_backend_kind(), &raw) != DXD_OK) {
        std::fprintf(stderr, "FAIL: device create (backend %d): %s\n",
                     select_backend_kind(), dxd_last_error());
        return 1;
    }
    Device *device_raw = new (std::nothrow) Device(raw);
    if (device_raw == nullptr) {
        dxd_device_destroy(raw);
        return 1;
    }

    ID3D12Device *device = nullptr;
    CHECK_HR(device_raw->QueryInterface(&IID_ID3D12Device, reinterpret_cast<void **>(&device)));
    device_raw->Release(); /* the QI reference keeps it alive */
    CHECK_TRUE(device != nullptr);

    /* ---- queue ---- */
    ID3D12CommandQueue *queue = nullptr;
    D3D12_COMMAND_QUEUE_DESC qdesc{};
    qdesc.Type = D3D12_COMMAND_LIST_TYPE_COMPUTE;
    qdesc.Priority = 0;
    CHECK_HR(device->CreateCommandQueue(&qdesc, &IID_ID3D12CommandQueue,
                                        reinterpret_cast<void **>(&queue)));
    CHECK_TRUE(queue != nullptr);

    /* ---- fence ---- */
    ID3D12Fence *fence = nullptr;
    CHECK_HR(device->CreateFence(0, D3D12_FENCE_FLAG_NONE, &IID_ID3D12Fence,
                                 reinterpret_cast<void **>(&fence)));
    CHECK_TRUE(fence != nullptr);
    CHECK_TRUE(fence->GetCompletedValue() == 0);

    /* ---- allocator + command list ---- */
    ID3D12CommandAllocator *alloc = nullptr;
    CHECK_HR(device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE,
                                            &IID_ID3D12CommandAllocator,
                                            reinterpret_cast<void **>(&alloc)));
    CHECK_TRUE(alloc != nullptr);
    CHECK_HR(alloc->Reset());

    ID3D12GraphicsCommandList *list = nullptr;
    CHECK_HR(device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, alloc, nullptr,
                                       &IID_ID3D12GraphicsCommandList,
                                       reinterpret_cast<void **>(&list)));
    CHECK_TRUE(list != nullptr);

    /* ---- compute pipeline (fake DXBC blob) ---- */
    ID3D12PipelineState *pso = nullptr;
    D3D12_COMPUTE_PIPELINE_STATE_DESC pdesc{};
    pdesc.CS.pShaderBytecode = kFakeCS;
    pdesc.CS.BytecodeLength = sizeof(kFakeCS);
    CHECK_HR(device->CreateComputePipelineState(&pdesc, &IID_ID3D12PipelineState,
                                                reinterpret_cast<void **>(&pso)));
    CHECK_TRUE(pso != nullptr);

    /* ---- record: SetPipelineState -> Dispatch -> Close ---- */
    list->SetPipelineState(pso);
    list->Dispatch(1, 1, 1);
    CHECK_HR(list->Close());

    /* ---- execute: ID3D12CommandList view of the same object ---- */
    ID3D12CommandList *cmd_list = nullptr;
    CHECK_HR(list->QueryInterface(&IID_ID3D12CommandList, reinterpret_cast<void **>(&cmd_list)));
    queue->ExecuteCommandLists(1, &cmd_list);
    auto *queue_impl = static_cast<CommandQueue *>(queue);
    if (queue_impl->last_hresult() != S_OK) {
        std::fprintf(stderr, "FAIL: ExecuteCommandLists -> 0x%08lX\n",
                     static_cast<unsigned long>(queue_impl->last_hresult()));
        return 1;
    }
    const uint64_t submitted = queue_impl->last_value();
    CHECK_TRUE(submitted >= 1);
    cmd_list->Release();

    /* ---- signal + wait (the D3D12 completion idiom) ---- */
    CHECK_HR(queue->Signal(fence, submitted));
    CHECK_HR(fence->SetEventOnCompletion(submitted, nullptr));
    {
        auto *fence_impl = static_cast<Fence *>(fence);
        CHECK_HR(fence_impl->WaitUntilCompleted());
    }
    CHECK_TRUE(fence->GetCompletedValue() == submitted);

    /* ---- F1a: committed resources, Map, CopyBufferRegion, barrier ---- */
    D3D12_RESOURCE_DESC rdesc{};
    rdesc.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    rdesc.Width = 64;
    rdesc.Height = 1;
    rdesc.DepthOrArraySize = 1;
    rdesc.MipLevels = 1;
    rdesc.Format = DXGI_FORMAT_UNKNOWN;
    rdesc.SampleDesc.Count = 1;

    ID3D12Resource *res_src = nullptr;
    ID3D12Resource *res_dst = nullptr;
    CHECK_HR(device->CreateCommittedResource(
        nullptr, D3D12_HEAP_FLAG_NONE, &rdesc, D3D12_RESOURCE_STATE_COMMON, nullptr,
        &IID_ID3D12Resource, reinterpret_cast<void **>(&res_src)));
    CHECK_HR(device->CreateCommittedResource(
        nullptr, D3D12_HEAP_FLAG_NONE, &rdesc, D3D12_RESOURCE_STATE_COMMON, nullptr,
        &IID_ID3D12Resource, reinterpret_cast<void **>(&res_dst)));
    CHECK_TRUE(res_src != nullptr && res_dst != nullptr);
    CHECK_TRUE(res_src->GetDesc().Width == 64);
    const D3D12_GPU_VIRTUAL_ADDRESS va_src = res_src->GetGPUVirtualAddress();
    const D3D12_GPU_VIRTUAL_ADDRESS va_dst = res_dst->GetGPUVirtualAddress();
    CHECK_TRUE(va_src != 0 && va_dst != 0 && va_src != va_dst);

    uint32_t pattern[16];
    for (int i = 0; i < 16; ++i) {
        pattern[i] = 0xF1A00000u + static_cast<uint32_t>(i);
    }
    void *mapped = nullptr;
    CHECK_HR(res_src->Map(0, nullptr, &mapped));
    CHECK_TRUE(mapped != nullptr);
    memcpy(mapped, pattern, sizeof(pattern));
    res_src->Unmap(0, nullptr);

    /* copy list: CopyBufferRegion + ResourceBarrier on a COPY-type list */
    ID3D12CommandAllocator *copy_alloc = nullptr;
    CHECK_HR(device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY,
                                            &IID_ID3D12CommandAllocator,
                                            reinterpret_cast<void **>(&copy_alloc)));
    CHECK_HR(copy_alloc->Reset());
    ID3D12GraphicsCommandList *copy_list = nullptr;
    CHECK_HR(device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, copy_alloc, nullptr,
                                       &IID_ID3D12GraphicsCommandList,
                                       reinterpret_cast<void **>(&copy_list)));
    copy_list->CopyBufferRegion(res_dst, 0, res_src, 0, sizeof(pattern));
    D3D12_RESOURCE_BARRIER barrier{};
    barrier.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    copy_list->ResourceBarrier(1, &barrier);
    CHECK_HR(copy_list->Close());

    ID3D12CommandList *copy_cl = nullptr;
    CHECK_HR(copy_list->QueryInterface(&IID_ID3D12CommandList,
                                       reinterpret_cast<void **>(&copy_cl)));
    queue->ExecuteCommandLists(1, &copy_cl);
    CHECK_TRUE(queue_impl->last_hresult() == S_OK);
    const uint64_t submitted2 = queue_impl->last_value();
    CHECK_TRUE(submitted2 > submitted);
    copy_cl->Release();

    CHECK_HR(queue->Signal(fence, submitted2));
    {
        auto *fence2 = static_cast<Fence *>(fence);
        CHECK_HR(fence2->WaitUntilCompleted());
    }
    CHECK_TRUE(fence->GetCompletedValue() == submitted2);

    void *mapped_dst = nullptr;
    CHECK_HR(res_dst->Map(0, nullptr, &mapped_dst));
    CHECK_TRUE(mapped_dst != nullptr);
    CHECK_TRUE(memcmp(mapped_dst, pattern, sizeof(pattern)) == 0);
    res_dst->Unmap(0, nullptr);

    /* texture resource: supported format creates, Map is E_NOTIMPL, and an
     * unsupported DXGI format is rejected. Runs on BOTH backends — the AGX
     * backend's textures are BO-backed linear storage (create/gpu-address
     * real; Map stays E_NOTIMPL at the COM layer: the dxd ABI has no
     * texture CPU mapping). */
    {
        D3D12_RESOURCE_DESC tdesc = rdesc;
        tdesc.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        tdesc.Width = 4;
        tdesc.Height = 4;
        tdesc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
        ID3D12Resource *texture = nullptr;
        CHECK_HR(device->CreateCommittedResource(
            nullptr, D3D12_HEAP_FLAG_NONE, &tdesc, D3D12_RESOURCE_STATE_COMMON, nullptr,
            &IID_ID3D12Resource, reinterpret_cast<void **>(&texture)));
        CHECK_TRUE(texture != nullptr && texture->GetGPUVirtualAddress() != 0);
        void *tex_map = reinterpret_cast<void *>(0x1);
        CHECK_TRUE(texture->Map(0, nullptr, &tex_map) == E_NOTIMPL);

        D3D12_RESOURCE_DESC bdesc = tdesc;
        bdesc.Format = DXGI_FORMAT_R32G32B32_FLOAT; /* not in the dxd texture set */
        ID3D12Resource *bad = nullptr;
        CHECK_TRUE(device->CreateCommittedResource(
                       nullptr, D3D12_HEAP_FLAG_NONE, &bdesc, D3D12_RESOURCE_STATE_COMMON, nullptr,
                       &IID_ID3D12Resource, reinterpret_cast<void **>(&bad)) == E_NOTIMPL);

        /* CopyTextureRegion round-trip (the D3D12 staging pattern):
         * buffer -> texture (PLACED_FOOTPRINT source) -> buffer
         * (PLACED_FOOTPRINT destination), bit-exact on both backends. */
        D3D12_RESOURCE_DESC udesc{};
        udesc.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        udesc.Width = 4 * 4 * 4; /* 4x4 RGBA8 = 64 B */
        udesc.Height = 1;
        udesc.DepthOrArraySize = 1;
        udesc.MipLevels = 1;
        udesc.Format = DXGI_FORMAT_UNKNOWN;
        udesc.SampleDesc.Count = 1;
        ID3D12Resource *up_buf = nullptr;
        ID3D12Resource *down_buf = nullptr;
        CHECK_HR(device->CreateCommittedResource(
            nullptr, D3D12_HEAP_FLAG_NONE, &udesc, D3D12_RESOURCE_STATE_COMMON, nullptr,
            &IID_ID3D12Resource, reinterpret_cast<void **>(&up_buf)));
        CHECK_HR(device->CreateCommittedResource(
            nullptr, D3D12_HEAP_FLAG_NONE, &udesc, D3D12_RESOURCE_STATE_COMMON, nullptr,
            &IID_ID3D12Resource, reinterpret_cast<void **>(&down_buf)));
        uint32_t texel[16];
        for (int i = 0; i < 16; ++i) {
            texel[i] = 0xC0FFEE00u + static_cast<uint32_t>(i);
        }
        void *up_map = nullptr;
        CHECK_HR(up_buf->Map(0, nullptr, &up_map));
        memcpy(up_map, texel, sizeof(texel));
        up_buf->Unmap(0, nullptr);

        D3D12_TEXTURE_COPY_LOCATION tex_side{};
        tex_side.pResource = texture;
        tex_side.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
        tex_side.SubresourceIndex = 0;
        D3D12_TEXTURE_COPY_LOCATION buf_side{};
        buf_side.pResource = up_buf;
        buf_side.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
        buf_side.PlacedFootprint.Offset = 0;
        buf_side.PlacedFootprint.Footprint.Width = 4;
        buf_side.PlacedFootprint.Footprint.Height = 4;
        buf_side.PlacedFootprint.Footprint.Depth = 1;
        buf_side.PlacedFootprint.Footprint.Format = DXGI_FORMAT_R8G8B8A8_UNORM;

        ID3D12CommandAllocator *tex_alloc = nullptr;
        CHECK_HR(device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY,
                                                &IID_ID3D12CommandAllocator,
                                                reinterpret_cast<void **>(&tex_alloc)));
        CHECK_HR(tex_alloc->Reset());
        ID3D12GraphicsCommandList *tex_list = nullptr;
        CHECK_HR(device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, tex_alloc, nullptr,
                                           &IID_ID3D12GraphicsCommandList,
                                           reinterpret_cast<void **>(&tex_list)));
        /* upload: buffer -> texture */
        tex_list->CopyTextureRegion(&tex_side, 0, 0, 0, &buf_side, nullptr);
        /* download: texture -> buffer (swap the sides) */
        D3D12_TEXTURE_COPY_LOCATION down_side = buf_side;
        down_side.pResource = down_buf;
        tex_list->CopyTextureRegion(&down_side, 0, 0, 0, &tex_side, nullptr);
        CHECK_HR(tex_list->Close());

        ID3D12CommandList *tex_cl = nullptr;
        CHECK_HR(tex_list->QueryInterface(&IID_ID3D12CommandList,
                                          reinterpret_cast<void **>(&tex_cl)));
        queue->ExecuteCommandLists(1, &tex_cl);
        CHECK_TRUE(queue_impl->last_hresult() == S_OK);
        const uint64_t submitted_tex = queue_impl->last_value();
        CHECK_TRUE(submitted_tex > submitted2);
        tex_cl->Release();
        CHECK_HR(queue->Signal(fence, submitted_tex));
        {
            auto *fence5 = static_cast<Fence *>(fence);
            CHECK_HR(fence5->WaitUntilCompleted());
        }
        CHECK_TRUE(fence->GetCompletedValue() == submitted_tex);

        void *down_map = nullptr;
        CHECK_HR(down_buf->Map(0, nullptr, &down_map));
        CHECK_TRUE(memcmp(down_map, texel, sizeof(texel)) == 0);
        down_buf->Unmap(0, nullptr);

        /* CopyResource (texture<->texture, buffer<->buffer) +
         * CopyTextureRegion (texture->texture, SUB/SUB): whole-storage
         * copies into fresh resources, each verified against the pattern. */
        ID3D12Resource *texture2 = nullptr;
        ID3D12Resource *texture3 = nullptr;
        ID3D12Resource *dl2 = nullptr;
        ID3D12Resource *dl3 = nullptr;
        ID3D12Resource *clone_buf = nullptr;
        for (auto *slot : {&texture2, &texture3}) {
            CHECK_HR(device->CreateCommittedResource(
                nullptr, D3D12_HEAP_FLAG_NONE, &tdesc, D3D12_RESOURCE_STATE_COMMON, nullptr,
                &IID_ID3D12Resource, reinterpret_cast<void **>(slot)));
        }
        for (auto *slot : {&dl2, &dl3, &clone_buf}) {
            CHECK_HR(device->CreateCommittedResource(
                nullptr, D3D12_HEAP_FLAG_NONE, &udesc, D3D12_RESOURCE_STATE_COMMON, nullptr,
                &IID_ID3D12Resource, reinterpret_cast<void **>(slot)));
        }

        ID3D12CommandAllocator *cr_alloc = nullptr;
        CHECK_HR(device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY,
                                                &IID_ID3D12CommandAllocator,
                                                reinterpret_cast<void **>(&cr_alloc)));
        CHECK_HR(cr_alloc->Reset());
        ID3D12GraphicsCommandList *cr_list = nullptr;
        CHECK_HR(device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, cr_alloc, nullptr,
                                           &IID_ID3D12GraphicsCommandList,
                                           reinterpret_cast<void **>(&cr_list)));
        cr_list->CopyResource(texture2, texture); /* texture -> texture */
        D3D12_TEXTURE_COPY_LOCATION tex2_side{};
        tex2_side.pResource = texture2;
        tex2_side.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
        tex2_side.SubresourceIndex = 0;
        D3D12_TEXTURE_COPY_LOCATION tex3_side{};
        tex3_side.pResource = texture3;
        tex3_side.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
        tex3_side.SubresourceIndex = 0;
        cr_list->CopyTextureRegion(&tex3_side, 0, 0, 0, &tex_side, nullptr); /* tex -> tex */
        D3D12_TEXTURE_COPY_LOCATION dl2_side = buf_side;
        dl2_side.pResource = dl2;
        cr_list->CopyTextureRegion(&dl2_side, 0, 0, 0, &tex2_side, nullptr); /* verify 2 */
        D3D12_TEXTURE_COPY_LOCATION dl3_side = buf_side;
        dl3_side.pResource = dl3;
        cr_list->CopyTextureRegion(&dl3_side, 0, 0, 0, &tex3_side, nullptr); /* verify 3 */
        cr_list->CopyResource(clone_buf, down_buf); /* buffer -> buffer */
        CHECK_HR(cr_list->Close());

        ID3D12CommandList *cr_cl = nullptr;
        CHECK_HR(cr_list->QueryInterface(&IID_ID3D12CommandList,
                                         reinterpret_cast<void **>(&cr_cl)));
        queue->ExecuteCommandLists(1, &cr_cl);
        CHECK_TRUE(queue_impl->last_hresult() == S_OK);
        const uint64_t submitted_cr = queue_impl->last_value();
        CHECK_TRUE(submitted_cr > submitted_tex);
        cr_cl->Release();
        CHECK_HR(queue->Signal(fence, submitted_cr));
        {
            auto *fence6 = static_cast<Fence *>(fence);
            CHECK_HR(fence6->WaitUntilCompleted());
        }
        CHECK_TRUE(fence->GetCompletedValue() == submitted_cr);

        for (auto *res : {dl2, dl3, clone_buf}) {
            void *m = nullptr;
            CHECK_HR(res->Map(0, nullptr, &m));
            CHECK_TRUE(memcmp(m, texel, sizeof(texel)) == 0);
            res->Unmap(0, nullptr);
        }

        cr_list->Release();
        cr_alloc->Release();
        texture2->Release();
        texture3->Release();
        dl2->Release();
        dl3->Release();
        clone_buf->Release();
        tex_list->Release();
        tex_alloc->Release();
        up_buf->Release();
        down_buf->Release();
        texture->Release();
    }

    /* ---- F1b: descriptor heaps + handle space ---- */
    D3D12_DESCRIPTOR_HEAP_DESC hdesc{};
    hdesc.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
    hdesc.NumDescriptors = 64;
    ID3D12DescriptorHeap *hp_main = nullptr;
    CHECK_HR(device->CreateDescriptorHeap(&hdesc, &IID_ID3D12DescriptorHeap,
                                          reinterpret_cast<void **>(&hp_main)));
    CHECK_TRUE(hp_main != nullptr);
    CHECK_TRUE(hp_main->GetDesc().NumDescriptors == 64);
    CHECK_TRUE(hp_main->GetDesc().Type == D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);

    const D3D12_CPU_DESCRIPTOR_HANDLE cpu0 = hp_main->GetCPUDescriptorHandleForHeapStart();
    const D3D12_GPU_DESCRIPTOR_HANDLE gpu0 = hp_main->GetGPUDescriptorHandleForHeapStart();
    CHECK_TRUE(cpu0.ptr != 0);
    CHECK_TRUE(gpu0.ptr == cpu0.ptr); /* mock: one opaque handle space */

    const UINT incr =
        device->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    CHECK_TRUE(incr > 0 && (incr & (incr - 1)) == 0); /* power of two */
    CHECK_TRUE(device->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER) <
               incr);

    /* A second heap lives in a different handle space. */
    ID3D12DescriptorHeap *hp_second = nullptr;
    CHECK_HR(device->CreateDescriptorHeap(&hdesc, &IID_ID3D12DescriptorHeap,
                                          reinterpret_cast<void **>(&hp_second)));
    CHECK_TRUE(hp_second->GetCPUDescriptorHandleForHeapStart().ptr != cpu0.ptr);

    /* Zero-descriptor heaps are rejected. */
    D3D12_DESCRIPTOR_HEAP_DESC hdesc_zero = hdesc;
    hdesc_zero.NumDescriptors = 0;
    ID3D12DescriptorHeap *hp_zero = nullptr;
    CHECK_TRUE(device->CreateDescriptorHeap(&hdesc_zero, &IID_ID3D12DescriptorHeap,
                                            reinterpret_cast<void **>(&hp_zero)) == E_INVALIDARG);

    /* ---- F1c: root signature + descriptor binding vertical slice ---- */
    /* buffer resource -> SRV into a heap -> mock-blob root signature with
     * one descriptor table -> PSO with that RS -> SetComputeRootDescriptorTable
     * -> Dispatch -> execute -> fence wait. */
    D3D12_RESOURCE_DESC rdesc2{};
    rdesc2.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    rdesc2.Width = 64;
    rdesc2.Height = 1;
    rdesc2.DepthOrArraySize = 1;
    rdesc2.MipLevels = 1;
    rdesc2.Format = DXGI_FORMAT_UNKNOWN;
    rdesc2.SampleDesc.Count = 1;
    ID3D12Resource *srv_resource = nullptr;
    CHECK_HR(device->CreateCommittedResource(
        nullptr, D3D12_HEAP_FLAG_NONE, &rdesc2, D3D12_RESOURCE_STATE_COMMON, nullptr,
        &IID_ID3D12Resource, reinterpret_cast<void **>(&srv_resource)));

    D3D12_DESCRIPTOR_HEAP_DESC srv_heap_desc{};
    srv_heap_desc.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
    srv_heap_desc.NumDescriptors = 16;
    ID3D12DescriptorHeap *srv_heap = nullptr;
    CHECK_HR(device->CreateDescriptorHeap(&srv_heap_desc, &IID_ID3D12DescriptorHeap,
                                          reinterpret_cast<void **>(&srv_heap)));
    const D3D12_CPU_DESCRIPTOR_HANDLE srv_dest = srv_heap->GetCPUDescriptorHandleForHeapStart();
    device->CreateShaderResourceView(srv_resource, nullptr, srv_dest);

    /* mock blob: 'SXRD' v1, one table {root 0, base register 0, 1 descriptor} */
    static const unsigned char kRsBlob[] = {
        0x53, 0x58, 0x52, 0x44, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    };
    ID3D12RootSignature *root_sig = nullptr;
    CHECK_HR(device->CreateRootSignature(0, kRsBlob, sizeof(kRsBlob),
                                         &IID_ID3D12RootSignature,
                                         reinterpret_cast<void **>(&root_sig)));
    CHECK_TRUE(root_sig != nullptr);

    ID3D12PipelineState *pso_rs = nullptr;
    D3D12_COMPUTE_PIPELINE_STATE_DESC pdesc_rs{};
    pdesc_rs.pRootSignature = root_sig;
    pdesc_rs.CS.pShaderBytecode = kFakeCS;
    pdesc_rs.CS.BytecodeLength = sizeof(kFakeCS);
    CHECK_HR(device->CreateComputePipelineState(&pdesc_rs, &IID_ID3D12PipelineState,
                                                reinterpret_cast<void **>(&pso_rs)));

    ID3D12GraphicsCommandList *bind_list = nullptr;
    CHECK_HR(device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, copy_alloc, nullptr,
                                       &IID_ID3D12GraphicsCommandList,
                                       reinterpret_cast<void **>(&bind_list)));
    bind_list->SetPipelineState(pso_rs);
    const D3D12_GPU_DESCRIPTOR_HANDLE srv_gpu =
        srv_heap->GetGPUDescriptorHandleForHeapStart(); /* descriptor 0 */
    bind_list->SetComputeRootDescriptorTable(0, srv_gpu);
    bind_list->Dispatch(1, 1, 1);
    CHECK_HR(bind_list->Close());

    ID3D12CommandList *bind_cl = nullptr;
    CHECK_HR(bind_list->QueryInterface(&IID_ID3D12CommandList,
                                       reinterpret_cast<void **>(&bind_cl)));
    queue->ExecuteCommandLists(1, &bind_cl);
    CHECK_TRUE(queue_impl->last_hresult() == S_OK);
    const uint64_t submitted3 = queue_impl->last_value();
    CHECK_TRUE(submitted3 > submitted2);
    bind_cl->Release();

    CHECK_HR(queue->Signal(fence, submitted3));
    {
        auto *fence3 = static_cast<Fence *>(fence);
        CHECK_HR(fence3->WaitUntilCompleted());
    }
    CHECK_TRUE(fence->GetCompletedValue() == submitted3);

    /* ---- F1d: real RTS0 chunk parsing (DXBC container form) ----
     * Hand-built v1.0 RTS0 chunk: one descriptor-table parameter with one
     * SRV range of 1 descriptor. Layout per LLVM DXContainer docs /
     * Microsoft SerializedRootSignatures: chunk = 'RTS0' + size + payload;
     * payload header {version, num_params, params_off, num_samplers,
     * samplers_off, flags}; param header {type, visibility, payload_off};
     * table payload {num_ranges, ranges_off}; range (20 B) {type, num,
     * base_reg, space, table_start_offset}. */
    {
        uint32_t payload[17] = {0};
        payload[0] = 1;   /* version: v1.0 */
        payload[1] = 1;   /* num_parameters */
        payload[2] = 24;  /* parameters_offset: right after the header */
        payload[3] = 0;   /* num_static_samplers */
        payload[4] = 0;   /* static_samplers_offset */
        payload[5] = 0;   /* flags */
        payload[6] = 0;   /* param 0: type = descriptor table */
        payload[7] = 0;   /* visibility = all */
        payload[8] = 36;  /* payload offset: after the 12 B param header */
        payload[9] = 1;   /* num_ranges */
        payload[10] = 48; /* ranges_offset: payload[12] */
        payload[12] = 0;  /* range 0: type = SRV */
        payload[13] = 1;  /* num_descriptors */
        payload[14] = 0;  /* base_shader_register */
        payload[15] = 0;  /* register_space */
        payload[16] = 0;  /* offset_in_descriptors_from_table_start */

        unsigned char rts0_blob[8 + sizeof(payload)];
        const uint32_t chunk_size = static_cast<uint32_t>(sizeof(payload));
        rts0_blob[0] = 'R'; rts0_blob[1] = 'T'; rts0_blob[2] = 'S'; rts0_blob[3] = '0';
        memcpy(rts0_blob + 4, &chunk_size, 4);
        memcpy(rts0_blob + 8, payload, sizeof(payload));

        ID3D12RootSignature *rts0_rs = nullptr;
        CHECK_HR(device->CreateRootSignature(0, rts0_blob, sizeof(rts0_blob),
                                             &IID_ID3D12RootSignature,
                                             reinterpret_cast<void **>(&rts0_rs)));
        CHECK_TRUE(rts0_rs != nullptr);

        /* bind + dispatch through it, exactly like the mock-blob path */
        ID3D12PipelineState *pso_rts0 = nullptr;
        D3D12_COMPUTE_PIPELINE_STATE_DESC pdesc_rts0{};
        pdesc_rts0.pRootSignature = rts0_rs;
        pdesc_rts0.CS.pShaderBytecode = kFakeCS;
        pdesc_rts0.CS.BytecodeLength = sizeof(kFakeCS);
        CHECK_HR(device->CreateComputePipelineState(&pdesc_rts0, &IID_ID3D12PipelineState,
                                                    reinterpret_cast<void **>(&pso_rts0)));

        ID3D12GraphicsCommandList *rts0_list = nullptr;
        CHECK_HR(device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, copy_alloc,
                                           nullptr, &IID_ID3D12GraphicsCommandList,
                                           reinterpret_cast<void **>(&rts0_list)));
        rts0_list->SetPipelineState(pso_rts0);
        rts0_list->SetComputeRootDescriptorTable(0, srv_gpu);
        rts0_list->Dispatch(1, 1, 1);
        CHECK_HR(rts0_list->Close());

        ID3D12CommandList *rts0_cl = nullptr;
        CHECK_HR(rts0_list->QueryInterface(&IID_ID3D12CommandList,
                                           reinterpret_cast<void **>(&rts0_cl)));
        queue->ExecuteCommandLists(1, &rts0_cl);
        CHECK_TRUE(queue_impl->last_hresult() == S_OK);
        const uint64_t submitted4 = queue_impl->last_value();
        CHECK_TRUE(submitted4 > submitted3);
        rts0_cl->Release();

        CHECK_HR(queue->Signal(fence, submitted4));
        {
            auto *fence4 = static_cast<Fence *>(fence);
            CHECK_HR(fence4->WaitUntilCompleted());
        }
        CHECK_TRUE(fence->GetCompletedValue() == submitted4);

        rts0_list->Release();
        pso_rts0->Release();
        rts0_rs->Release();
    }

    /* malformed blobs are rejected; out-of-range tables and PSO-less binding
     * are ignored without crashing */
    ID3D12RootSignature *bad_rs = nullptr;
    static const unsigned char kBadBlob[] = {0x00, 0x01, 0x02, 0x03};
    CHECK_TRUE(device->CreateRootSignature(0, kBadBlob, sizeof(kBadBlob),
                                           &IID_ID3D12RootSignature,
                                           reinterpret_cast<void **>(&bad_rs)) == E_INVALIDARG);
    CHECK_TRUE(bad_rs == nullptr);

    bind_list->SetComputeRootDescriptorTable(7, srv_gpu); /* no PSO state after Close? still set */
    ID3D12GraphicsCommandList *orphan_list = nullptr;
    CHECK_HR(device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, copy_alloc, nullptr,
                                       &IID_ID3D12GraphicsCommandList,
                                       reinterpret_cast<void **>(&orphan_list)));
    orphan_list->SetComputeRootDescriptorTable(0, srv_gpu); /* no pipeline: ignored */
    orphan_list->Dispatch(1, 1, 1);
    CHECK_HR(orphan_list->Close());
    orphan_list->Release();

    /* ---- F1e: graphics spine — render target, clear, IA views, indexed draw,
     * graphics root table, execute, readback, and Reset re-recording. Runs on
     * both backends: the clear is materialized into the texture storage
     * (host-side on AGX BO-backed textures, in the mock texture bytes). ---- */
    {
        static const unsigned char kFakeVS[] = {0x44, 0x58, 0x42, 0x43, 0x01,
                                                0x00, 0x00, 0x00};
        static const unsigned char kFakePS[] = {0x44, 0x58, 0x42, 0x43, 0x02,
                                                0x00, 0x00, 0x00};

        D3D12_RESOURCE_DESC tdesc{};
        tdesc.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        tdesc.Width = 4;
        tdesc.Height = 4;
        tdesc.DepthOrArraySize = 1;
        tdesc.MipLevels = 1;
        tdesc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
        tdesc.SampleDesc.Count = 1;
        tdesc.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
        ID3D12Resource *rt = nullptr;
        CHECK_HR(device->CreateCommittedResource(
            nullptr, D3D12_HEAP_FLAG_NONE, &tdesc, D3D12_RESOURCE_STATE_COMMON, nullptr,
            &IID_ID3D12Resource, reinterpret_cast<void **>(&rt)));

        D3D12_DESCRIPTOR_HEAP_DESC rtv_heap_desc{};
        rtv_heap_desc.Type = D3D12_DESCRIPTOR_HEAP_TYPE_RTV;
        rtv_heap_desc.NumDescriptors = 4;
        ID3D12DescriptorHeap *rtv_heap = nullptr;
        CHECK_HR(device->CreateDescriptorHeap(&rtv_heap_desc, &IID_ID3D12DescriptorHeap,
                                              reinterpret_cast<void **>(&rtv_heap)));
        const D3D12_CPU_DESCRIPTOR_HANDLE rtv0 =
            rtv_heap->GetCPUDescriptorHandleForHeapStart();
        device->CreateRenderTargetView(rt, nullptr, rtv0);

        ID3D12Resource *vb = nullptr;
        ID3D12Resource *ib = nullptr;
        ID3D12Resource *rb = nullptr;
        CHECK_HR(make_buffer_resource(device, 36, &vb));
        CHECK_HR(make_buffer_resource(device, 8, &ib));
        CHECK_HR(make_buffer_resource(device, 64, &rb));

        const float verts[9] = {-0.5f, -0.5f, 0.0f, 0.5f, -0.5f, 0.0f, 0.0f, 0.5f, 0.0f};
        const uint16_t idx[4] = {0, 1, 2, 0};
        void *m = nullptr;
        CHECK_HR(vb->Map(0, nullptr, &m));
        memcpy(m, verts, sizeof(verts));
        vb->Unmap(0, nullptr);
        CHECK_HR(ib->Map(0, nullptr, &m));
        memcpy(m, idx, sizeof(idx));
        ib->Unmap(0, nullptr);

        /* Graphics PSO with the real root signature (empty layout path is
         * exercised by the vertex-only PSO below). */
        D3D12_GRAPHICS_PIPELINE_STATE_DESC gdesc{};
        gdesc.pRootSignature = root_sig;
        gdesc.VS.pShaderBytecode = kFakeVS;
        gdesc.VS.BytecodeLength = sizeof(kFakeVS);
        gdesc.PS.pShaderBytecode = kFakePS;
        gdesc.PS.BytecodeLength = sizeof(kFakePS);
        gdesc.BlendState.RenderTarget[0].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL;
        gdesc.RasterizerState.FillMode = D3D12_FILL_MODE_SOLID;
        gdesc.RasterizerState.CullMode = D3D12_CULL_MODE_NONE;
        gdesc.SampleMask = UINT_MAX;
        gdesc.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        gdesc.NumRenderTargets = 1;
        gdesc.RTVFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
        gdesc.SampleDesc.Count = 1;
        ID3D12PipelineState *pso_gfx = nullptr;
        CHECK_HR(device->CreateGraphicsPipelineState(
            &gdesc, &IID_ID3D12PipelineState, reinterpret_cast<void **>(&pso_gfx)));
        CHECK_TRUE(pso_gfx != nullptr);

        /* Vertex-only graphics PSO (no pixel shader, no root signature). */
        D3D12_GRAPHICS_PIPELINE_STATE_DESC gdesc_vs = gdesc;
        gdesc_vs.pRootSignature = nullptr;
        gdesc_vs.PS = D3D12_SHADER_BYTECODE{};
        ID3D12PipelineState *pso_gfx_vs = nullptr;
        CHECK_HR(device->CreateGraphicsPipelineState(
            &gdesc_vs, &IID_ID3D12PipelineState, reinterpret_cast<void **>(&pso_gfx_vs)));
        CHECK_TRUE(pso_gfx_vs != nullptr);

        ID3D12CommandAllocator *gfx_alloc = nullptr;
        CHECK_HR(device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT,
                                                &IID_ID3D12CommandAllocator,
                                                reinterpret_cast<void **>(&gfx_alloc)));
        CHECK_HR(gfx_alloc->Reset());
        ID3D12GraphicsCommandList *gfx_list = nullptr;
        CHECK_HR(device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, gfx_alloc, nullptr,
                                           &IID_ID3D12GraphicsCommandList,
                                           reinterpret_cast<void **>(&gfx_list)));

        gfx_list->SetDescriptorHeaps(1, &rtv_heap);
        gfx_list->SetGraphicsRootSignature(root_sig);
        D3D12_VIEWPORT vp{};
        vp.Width = 4.0f;
        vp.Height = 4.0f;
        vp.MaxDepth = 1.0f;
        gfx_list->RSSetViewports(1, &vp);
        D3D12_RECT sc{0, 0, 4, 4};
        gfx_list->RSSetScissorRects(1, &sc);
        gfx_list->OMSetRenderTargets(1, &rtv0, 0, nullptr);
        const FLOAT clear_rgba[4] = {0.25f, 0.5f, 0.75f, 1.0f};
        gfx_list->ClearRenderTargetView(rtv0, clear_rgba, 0, nullptr);
        gfx_list->IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        D3D12_VERTEX_BUFFER_VIEW vbv{};
        vbv.BufferLocation = vb->GetGPUVirtualAddress();
        vbv.SizeInBytes = 36;
        vbv.StrideInBytes = 12;
        gfx_list->IASetVertexBuffers(0, 1, &vbv);
        D3D12_INDEX_BUFFER_VIEW ibv{};
        ibv.BufferLocation = ib->GetGPUVirtualAddress();
        ibv.SizeInBytes = 6;
        ibv.Format = DXGI_FORMAT_R16_UINT;
        gfx_list->IASetIndexBuffer(&ibv);
        gfx_list->SetGraphicsRootDescriptorTable(0, srv_gpu);
        gfx_list->SetPipelineState(pso_gfx);
        gfx_list->DrawIndexedInstanced(3, 1, 0, 0, 0);
        gfx_list->DrawInstanced(3, 1, 0, 0);
        CHECK_HR(gfx_list->Close());

        const uint64_t before_gfx = queue_impl->last_value();
        ID3D12CommandList *gfx_cl = nullptr;
        CHECK_HR(gfx_list->QueryInterface(&IID_ID3D12CommandList,
                                          reinterpret_cast<void **>(&gfx_cl)));
        queue->ExecuteCommandLists(1, &gfx_cl);
        CHECK_TRUE(queue_impl->last_hresult() == S_OK);
        const uint64_t submitted_gfx = queue_impl->last_value();
        CHECK_TRUE(submitted_gfx > before_gfx);
        gfx_cl->Release();
        CHECK_HR(queue->Signal(fence, submitted_gfx));
        {
            auto *fence7 = static_cast<Fence *>(fence);
            CHECK_HR(fence7->WaitUntilCompleted());
        }
        CHECK_TRUE(fence->GetCompletedValue() == submitted_gfx);

        /* Read back the cleared render target through a staging copy. */
        const uint8_t expected_clear[4] = {64, 128, 191, 255};
        CHECK_TRUE(read_rt_check(device, queue, queue_impl, fence, rt, rb, expected_clear,
                                 "gfx clear") == 0);

        /* Reset the list, re-record with a different clear and DrawInstanced
         * only (no index buffer needed), execute, and verify. */
        CHECK_HR(gfx_list->Reset(gfx_alloc, nullptr));
        gfx_list->SetPipelineState(pso_gfx);
        gfx_list->OMSetRenderTargets(1, &rtv0, 0, nullptr);
        /* F1f: clearing viewports/scissor (0, NULL) and invalid values leave
         * the recorded stream valid. */
        D3D12_VIEWPORT bad_viewport{};
        bad_viewport.Width = -1.0f;
        bad_viewport.Height = 4.0f;
        bad_viewport.MaxDepth = 1.0f;
        gfx_list->RSSetViewports(1, &bad_viewport);
        gfx_list->RSSetViewports(0, nullptr);
        gfx_list->RSSetScissorRects(0, nullptr);
        const FLOAT clear_red[4] = {1.0f, 0.0f, 0.0f, 1.0f};
        gfx_list->ClearRenderTargetView(rtv0, clear_red, 0, nullptr);
        gfx_list->IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        gfx_list->IASetVertexBuffers(0, 1, &vbv);
        gfx_list->DrawInstanced(3, 1, 0, 0);
        CHECK_HR(gfx_list->Close());
        CHECK_HR(gfx_list->QueryInterface(&IID_ID3D12CommandList,
                                          reinterpret_cast<void **>(&gfx_cl)));
        queue->ExecuteCommandLists(1, &gfx_cl);
        CHECK_TRUE(queue_impl->last_hresult() == S_OK);
        const uint64_t submitted_reset = queue_impl->last_value();
        CHECK_TRUE(submitted_reset > submitted_gfx);
        gfx_cl->Release();
        CHECK_HR(queue->Signal(fence, submitted_reset));
        {
            auto *fence8 = static_cast<Fence *>(fence);
            CHECK_HR(fence8->WaitUntilCompleted());
        }
        const uint8_t expected_red[4] = {255, 0, 0, 255};
        CHECK_TRUE(read_rt_check(device, queue, queue_impl, fence, rt, rb, expected_red,
                                 "gfx reset clear") == 0);

        /* Validation at submit: indexed draw without an index buffer fails
         * the submission (last_hresult is not S_OK, timeline unchanged). */
        ID3D12GraphicsCommandList *bad_list = nullptr;
        CHECK_HR(device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, gfx_alloc, nullptr,
                                           &IID_ID3D12GraphicsCommandList,
                                           reinterpret_cast<void **>(&bad_list)));
        bad_list->SetPipelineState(pso_gfx_vs);
        bad_list->DrawIndexedInstanced(3, 1, 0, 0, 0);
        CHECK_HR(bad_list->Close());
        ID3D12CommandList *bad_cl = nullptr;
        CHECK_HR(bad_list->QueryInterface(&IID_ID3D12CommandList,
                                          reinterpret_cast<void **>(&bad_cl)));
        const uint64_t before_bad = queue_impl->last_value();
        queue->ExecuteCommandLists(1, &bad_cl);
        CHECK_TRUE(queue_impl->last_hresult() != S_OK);
        CHECK_TRUE(queue_impl->last_value() == before_bad);
        bad_cl->Release();
        bad_list->Release();

        /* F1f: CreateGraphicsPipelineState maps the full D3D12 desc onto the
         * ABI v3.4 lowering state; states the core cannot lower fail PSO
         * creation with E_INVALIDARG instead of being silently dropped. */
        {
            auto try_pso = [&](const D3D12_GRAPHICS_PIPELINE_STATE_DESC &d) -> HRESULT {
                ID3D12PipelineState *p = nullptr;
                HRESULT hr = device->CreateGraphicsPipelineState(
                    &d, &IID_ID3D12PipelineState, reinterpret_cast<void **>(&p));
                if (p != nullptr) {
                    p->Release();
                }
                return hr;
            };
            CHECK_TRUE(try_pso(gdesc) == S_OK);
            D3D12_GRAPHICS_PIPELINE_STATE_DESC bad = gdesc;
            bad.RTVFormats[0] = DXGI_FORMAT_R32_FLOAT;
            CHECK_TRUE(try_pso(bad) == E_INVALIDARG);
            bad = gdesc;
            bad.SampleDesc.Count = 3;
            CHECK_TRUE(try_pso(bad) == E_INVALIDARG);
            bad = gdesc;
            bad.NumRenderTargets = DXD_MAX_RENDER_TARGETS + 1;
            CHECK_TRUE(try_pso(bad) == E_INVALIDARG);
            bad = gdesc;
            bad.DepthStencilState.DepthEnable = 1;
            CHECK_TRUE(try_pso(bad) == E_INVALIDARG);
            bad = gdesc;
            bad.PrimitiveTopologyType = static_cast<D3D12_PRIMITIVE_TOPOLOGY_TYPE>(9);
            CHECK_TRUE(try_pso(bad) == E_INVALIDARG);
            bad = gdesc;
            bad.RasterizerState.FillMode = static_cast<D3D12_FILL_MODE>(9);
            CHECK_TRUE(try_pso(bad) == E_INVALIDARG);
            bad = gdesc;
            bad.RasterizerState.CullMode = static_cast<D3D12_CULL_MODE>(9);
            CHECK_TRUE(try_pso(bad) == E_INVALIDARG);
            bad = gdesc;
            bad.BlendState.RenderTarget[0].RenderTargetWriteMask = 0x10;
            CHECK_TRUE(try_pso(bad) == E_INVALIDARG);

            D3D12_INPUT_ELEMENT_DESC elem{};
            elem.SemanticName = "POSITION";
            elem.SemanticIndex = 0;
            elem.Format = DXGI_FORMAT_R32G32B32_FLOAT;
            elem.InputSlot = 0;
            elem.AlignedByteOffset = 0;
            elem.InputSlotClass = D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA;
            elem.InstanceDataStepRate = 0;
            bad = gdesc;
            bad.InputLayout.pInputElementDescs = &elem;
            bad.InputLayout.NumElements = 1;
            bad.DSVFormat = DXGI_FORMAT_D32_FLOAT;
            bad.DepthStencilState.DepthEnable = 1;
            bad.DepthStencilState.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ALL;
            bad.DepthStencilState.DepthFunc = D3D12_COMPARISON_FUNC_LESS_EQUAL;
            bad.RasterizerState.CullMode = D3D12_CULL_MODE_BACK;
            bad.RasterizerState.FrontCounterClockwise = 1;
            CHECK_TRUE(try_pso(bad) == S_OK);
            bad.DepthStencilState.DepthFunc = D3D12_COMPARISON_FUNC_ALWAYS;
            CHECK_TRUE(try_pso(bad) == S_OK);
            bad.RasterizerState.CullMode = static_cast<D3D12_CULL_MODE>(0);
            CHECK_TRUE(try_pso(bad) == E_INVALIDARG);
            bad = gdesc;
            bad.InputLayout.pInputElementDescs = &elem;
            bad.InputLayout.NumElements = DXD_MAX_VERTEX_INPUT_ELEMENTS + 1;
            CHECK_TRUE(try_pso(bad) == E_INVALIDARG);
            bad.InputLayout.NumElements = 1;
            bad.InputLayout.pInputElementDescs = &elem;
            D3D12_INPUT_ELEMENT_DESC unsupported = elem;
            unsupported.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
            bad.InputLayout.pInputElementDescs = &unsupported;
            CHECK_TRUE(try_pso(bad) == E_INVALIDARG);
            D3D12_INPUT_ELEMENT_DESC bad_class = elem;
            bad_class.InputSlotClass = static_cast<D3D12_INPUT_CLASSIFICATION>(7);
            bad.InputLayout.pInputElementDescs = &bad_class;
            CHECK_TRUE(try_pso(bad) == E_INVALIDARG);
            D3D12_INPUT_ELEMENT_DESC bad_per_vertex = elem;
            bad_per_vertex.InstanceDataStepRate = 1;
            bad.InputLayout.pInputElementDescs = &bad_per_vertex;
            CHECK_TRUE(try_pso(bad) == E_INVALIDARG);
            bad.InputLayout.pInputElementDescs = &elem;
            bad.VS.pShaderBytecode = nullptr;
            bad.VS.BytecodeLength = 0;
            CHECK_TRUE(try_pso(bad) == E_INVALIDARG);
        }

        gfx_list->Release();
        gfx_alloc->Release();
        pso_gfx_vs->Release();
        pso_gfx->Release();
        rt->Release();
        vb->Release();
        ib->Release();
        rb->Release();
        rtv_heap->Release();
    }

    /* ---- refcount / QI discipline ---- */
    CHECK_TRUE(fence->AddRef() == 2); /* creator + test each hold one reference */
    fence->Release();
    void *bogus = reinterpret_cast<void *>(0x1234);
    CHECK_TRUE(fence->QueryInterface(&IID_ID3D12Device, &bogus) == E_NOINTERFACE);
    CHECK_TRUE(bogus == nullptr);
    CHECK_TRUE(fence->QueryInterface(nullptr, &bogus) == E_NOINTERFACE);
    CHECK_TRUE(bogus == nullptr);

    /* ---- argument validation + unimplemented surface ---- */
    ID3D12DescriptorHeap *heap = nullptr;
    CHECK_TRUE(device->CreateDescriptorHeap(nullptr, &IID_ID3D12DescriptorHeap,
                                             reinterpret_cast<void **>(&heap)) == E_POINTER);
    CHECK_TRUE(heap == nullptr);

    /* CreateRootSignature is implemented (F1c): a malformed blob is
     * rejected, not crashed on. */
    ID3D12RootSignature *rs_rejected = nullptr;
    CHECK_TRUE(device->CreateRootSignature(0, kFakeCS, sizeof(kFakeCS),
                                           &IID_ID3D12RootSignature,
                                           reinterpret_cast<void **>(&rs_rejected)) ==
               E_INVALIDARG);
    CHECK_TRUE(rs_rejected == nullptr);

    /* ---- teardown (Release drops the last references) ---- */
    bind_list->Release();
    pso_rs->Release();
    root_sig->Release();
    srv_heap->Release();
    srv_resource->Release();
    hp_main->Release();
    hp_second->Release();
    res_src->Release();
    res_dst->Release();
    copy_list->Release();
    copy_alloc->Release();
    pso->Release();
    list->Release();
    alloc->Release();
    fence->Release();
    queue->Release();
    device->Release();

    std::printf("d3d12 COM F0-F1e end-to-end (%s): OK (fence value %llu)\n",
                select_backend_kind() == DXD_BACKEND_AGX ? "agx-gpu" : "mock",
                static_cast<unsigned long long>(submitted));
    return 0;
}