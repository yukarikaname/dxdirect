// End-to-end D3D12-shaped per-dispatch cost — the dx12->metal chain's
// TOP half, measured where it can be measured without a macOS Wine
// stack: this is the D3D12 API layer (vkd3d-proton) + submission path,
// the exact code that runs on macOS too (vkd3d-proton is
// OS-independent; only the Vulkan driver below it differs).
//
// Chain measured here:  D3D12 app -> vkd3d-proton -> Vulkan API
// Combined with the Mac-measured KosmicKrisp numbers (the Vulkan->Metal
// half), this bounds the full dx12->metal per-dispatch cost:
//   dx12->metal >= vkd3d overhead (this) + KosmicKrisp cost (measured)
//
// Same workload shape and modes as vk_dispatch_bench.c:
//   kernel o[i]=a[i]+b[i], 64 threads/dispatch, 2000 dispatches
//   1. per-dispatch execute+wait   2. batched one list
//   3. pipelined (sustained)       4. record-only CPU
//
// Cross-compile (in the ndx12-ubuntu distrobox on the test host):
//   x86_64-w64-mingw32-gcc -O2 d3d12_bench.c -o d3d12_bench.exe -ld3d12
// DXIL: dxc -T cs_6_0 -E main -Fo add.cso add.hlsl  (then embed add.cso)
// Run (host wine + Proton's vkd3d-proton DLLs):
//   WINEPREFIX=... WINEDLLOVERRIDES="d3d12,d3d12core=n" wine d3d12_bench.exe
#define INITGUID // mingw: DEFINE_GUID emits the GUID data in this TU
#include <windows.h>
#include <d3d12.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "add_dxc.h" // DXIL blob: generated from add.cso (see NOTES)

#define CHK(x)                                                  \
    do {                                                        \
        HRESULT h_ = (x);                                       \
        if (FAILED(h_)) {                                       \
            fprintf(stderr, "HRESULT %08x at %s:%d\n",          \
                    (unsigned)h_, __FILE__, __LINE__);          \
            exit(1);                                            \
        }                                                       \
    } while (0)

static double now_us(void) {
    LARGE_INTEGER f, c;
    QueryPerformanceFrequency(&f);
    QueryPerformanceCounter(&c);
    return (double)c.QuadPart * 1e6 / (double)f.QuadPart;
}

static const int NDISP = 2000;
static const int PER_CB = 64;
static const int NLISTS = 2000; // pipelined-mode lists
static const unsigned BSZ = 64 * sizeof(float);

static ID3D12Device *dev;
static ID3D12CommandQueue *queue;
static ID3D12CommandAllocator *alloc;
static ID3D12GraphicsCommandList *list;
static ID3D12PipelineState *pso;
static ID3D12RootSignature *rsig;
static ID3D12Resource *bufA, *bufB, *bufO, *sA, *sB, *sO;
static D3D12_GPU_VIRTUAL_ADDRESS vaA, vaB, vaO;
static D3D12_GPU_DESCRIPTOR_HANDLE uav_handle;
static ID3D12Fence *fence;
static HANDLE fence_ev;
static UINT64 fence_val;

static void sync_gpu(void) {
    fence_val++;
    queue->Signal(fence, fence_val);
    if (fence->GetCompletedValue() < fence_val) {
        fence->SetEventOnCompletion(fence_val, fence_ev);
        WaitForSingleObject(fence_ev, INFINITE);
    }
}

static void xfer(ID3D12GraphicsCommandList *l, ID3D12Resource *dst,
                 ID3D12Resource *src, D3D12_RESOURCE_STATES ds,
                 D3D12_RESOURCE_STATES ss) {
    D3D12_RESOURCE_BARRIER b1 = {
        .Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        .Transition = {.pResource = dst,
                       .Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                       .StateBefore = D3D12_RESOURCE_STATE_COMMON, .StateAfter = ds},
    };
    D3D12_RESOURCE_BARRIER b2 = {
        .Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        .Transition = {.pResource = dst,
                       .Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                       .StateBefore = ds, .StateAfter = D3D12_RESOURCE_STATE_COPY_SOURCE},
    };
    (void)b2;
    l->ResourceBarrier(1, &b1);
    l->CopyBufferRegion(dst, 0, src, 0, BSZ);
    D3D12_RESOURCE_BARRIER b3 = {
        .Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        .Transition = {.pResource = dst,
                       .Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                       .StateBefore = ds, .StateAfter = D3D12_RESOURCE_STATE_UNORDERED_ACCESS},
    };
    l->ResourceBarrier(1, &b3);
    (void)ss;
}

int main(void) {
    CHK(D3D12CreateDevice(NULL, D3D_FEATURE_LEVEL_12_0,
                          &__uuidof(ID3D12Device), (void**)&dev));
    D3D12_COMMAND_QUEUE_DESC qdesc = {.Type = D3D12_COMMAND_LIST_TYPE_COMPUTE};
    CHK(dev->CreateCommandQueue(&qdesc,
        &__uuidof(ID3D12CommandQueue), (void**)&queue));
    CHK(dev->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE,
        &__uuidof(ID3D12CommandAllocator), (void**)&alloc));
    CHK(dev->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, alloc,
        NULL, &__uuidof(ID3D12GraphicsCommandList), (void**)&list));
    CHK(dev->CreateFence(0, D3D12_FENCE_FLAG_NONE,
        &__uuidof(ID3D12Fence), (void**)&fence));
    fence_ev = CreateEventW(NULL, FALSE, FALSE, NULL);

    // ---- buffers: DEFAULT (UAV) + UPLOAD staging ----
    D3D12_HEAP_PROPERTIES defHeap = {.Type = D3D12_HEAP_TYPE_DEFAULT};
    D3D12_HEAP_PROPERTIES upHeap = {.Type = D3D12_HEAP_TYPE_UPLOAD};
    D3D12_RESOURCE_DESC rd = {
        .Dimension = D3D12_RESOURCE_DIMENSION_BUFFER, .Width = BSZ,
        .Height = 1, .DepthOrArraySize = 1, .MipLevels = 1,
        .SampleDesc = {.Count = 1, .Quality = 0},
        .Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        .Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    D3D12_RESOURCE_DESC ru = rd;
    ru.Flags = D3D12_RESOURCE_FLAG_NONE;
    CHK(dev->CreateCommittedResource(&defHeap, D3D12_HEAP_FLAG_NONE, &rd,
        D3D12_RESOURCE_STATE_COMMON, NULL, &__uuidof(ID3D12Resource), (void**)&bufA));
    CHK(dev->CreateCommittedResource(&defHeap, D3D12_HEAP_FLAG_NONE, &rd,
        D3D12_RESOURCE_STATE_COMMON, NULL, &__uuidof(ID3D12Resource), (void**)&bufB));
    CHK(dev->CreateCommittedResource(&defHeap, D3D12_HEAP_FLAG_NONE, &rd,
        D3D12_RESOURCE_STATE_COMMON, NULL, &__uuidof(ID3D12Resource), (void**)&bufO));
    CHK(dev->CreateCommittedResource(&upHeap, D3D12_HEAP_FLAG_NONE, &ru,
        D3D12_RESOURCE_STATE_GENERIC_READ, NULL, &__uuidof(ID3D12Resource), (void**)&sA));
    CHK(dev->CreateCommittedResource(&upHeap, D3D12_HEAP_FLAG_NONE, &ru,
        D3D12_RESOURCE_STATE_GENERIC_READ, NULL, &__uuidof(ID3D12Resource), (void**)&sB));
    CHK(dev->CreateCommittedResource(&upHeap, D3D12_HEAP_FLAG_NONE, &ru,
        D3D12_RESOURCE_STATE_GENERIC_READ, NULL, &__uuidof(ID3D12Resource), (void**)&sO));
    float *pA, *pB, *pO;
    CHK(sA->Map(0, NULL, (void**)&pA));
    CHK(sB->Map(0, NULL, (void**)&pB));
    CHK(sO->Map(0, NULL, (void**)&pO));
    for (unsigned i = 0; i < 64; i++) {
        pA[i] = (float)i + 1.0f; // O[0] = 1 + 1 = 2 (unambiguous gate)
        pB[i] = 1.0f;
        pO[i] = 0.0f;
    }
    vaA = bufA->GetGPUVirtualAddress();
    vaB = bufB->GetGPUVirtualAddress();
    vaO = bufO->GetGPUVirtualAddress();

    // ---- descriptor heap: 3 UAVs at u0..u2 ----
    ID3D12DescriptorHeap *dheap;
    D3D12_DESCRIPTOR_HEAP_DESC hdesc = {
        .Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        .NumDescriptors = 16,
        .Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
    };
    CHK(dev->CreateDescriptorHeap(&hdesc,
        &__uuidof(ID3D12DescriptorHeap), (void**)&dheap));
    D3D12_CPU_DESCRIPTOR_HANDLE dh =
        dheap->GetCPUDescriptorHandleForHeapStart();
    D3D12_GPU_DESCRIPTOR_HANDLE gh =
        dheap->GetGPUDescriptorHandleForHeapStart();
    uav_handle = gh;
    D3D12_UNORDERED_ACCESS_VIEW_DESC uv = {
        .Format = DXGI_FORMAT_R32_FLOAT,
        .ViewDimension = D3D12_UAV_DIMENSION_BUFFER,
        .Buffer = {.FirstElement = 0, .NumElements = 64},
    };
    SIZE_T inc = dev->GetDescriptorHandleIncrementSize(
        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    dev->CreateUnorderedAccessView(bufA, NULL, &uv, dh);
    D3D12_CPU_DESCRIPTOR_HANDLE hb = dh;
    hb.ptr += inc;
    dev->CreateUnorderedAccessView(bufB, NULL, &uv, hb);
    D3D12_CPU_DESCRIPTOR_HANDLE ho = dh;
    ho.ptr += 2 * inc;
    dev->CreateUnorderedAccessView(bufO, NULL, &uv, ho);

    // ---- root signature: one descriptor table (u0..u2) ----
    D3D12_DESCRIPTOR_RANGE range = {
        .RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        .NumDescriptors = 3,
        .BaseShaderRegister = 0,
        .RegisterSpace = 0,
        .OffsetInDescriptorsFromTableStart = 0,
    };
    D3D12_ROOT_PARAMETER rp = {
        .ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        .DescriptorTable = {
            .NumDescriptorRanges = 1,
            .pDescriptorRanges = &range,
        },
        .ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL,
    };
    D3D12_ROOT_SIGNATURE_DESC rsdesc = {
        .NumParameters = 1,
        .pParameters = &rp,
        .Flags = D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
    };
    ID3DBlob *rsblob = NULL, *rserr = NULL;
    CHK(D3D12SerializeRootSignature(&rsdesc, D3D_ROOT_SIGNATURE_VERSION_1_0,
        &rsblob, &rserr));
    if (rserr) rserr->Release();
    CHK(dev->CreateRootSignature(0, rsblob->GetBufferPointer(),
        rsblob->GetBufferSize(), &__uuidof(ID3D12RootSignature), (void**)&rsig));

    // ---- PSO from the embedded DXIL ----
    D3D12_COMPUTE_PIPELINE_STATE_DESC pdesc = {
        .pRootSignature = rsig,
        .CS = {(void*)add_dxil, add_dxil_len},
    };
    CHK(dev->CreateComputePipelineState(&pdesc,
        &__uuidof(ID3D12PipelineState), (void**)&pso));

    // ---- init: stage A/B into the UAV resources, O -> UAV state ----
    alloc->Reset();
    list->Reset(alloc, NULL);
    xfer(list, bufA, sA, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_GENERIC_READ);
    xfer(list, bufB, sB, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_GENERIC_READ);
    {
        D3D12_RESOURCE_BARRIER b = {
            .Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            .Transition = {.pResource = bufO,
                       .Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                       .StateBefore = D3D12_RESOURCE_STATE_COMMON, .StateAfter = D3D12_RESOURCE_STATE_UNORDERED_ACCESS},
        };
        list->ResourceBarrier(1, &b);
    }
    list->Close();
    {
        ID3D12CommandList *ls = list;
        queue->ExecuteCommandLists(1, &ls);
        sync_gpu();
    }

    // ---- correctness gate: one dispatch, O[0] must be 2.0 ----
    alloc->Reset();
    list->Reset(alloc, pso);
    list->SetDescriptorHeaps(1, &dheap);
    list->SetComputeRootDescriptorTable(0, uav_handle);
    list->Dispatch(1, 1, 1);
    list->Close();
    {
        ID3D12CommandList *ls = list;
        queue->ExecuteCommandLists(1, &ls);
        sync_gpu();
    }
    {
        D3D12_RESOURCE_BARRIER b = {
            .Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            .Transition = {.pResource = bufO,
                       .Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                       .StateBefore = D3D12_RESOURCE_STATE_UNORDERED_ACCESS, .StateAfter = D3D12_RESOURCE_STATE_COPY_SOURCE},
        };
        alloc->Reset();
        list->Reset(alloc, NULL);
        list->ResourceBarrier(1, &b);
        list->CopyBufferRegion(sO, 0, bufO, 0, 32);
        list->Close();
        ID3D12CommandList *ls = list;
        queue->ExecuteCommandLists(1, &ls);
        sync_gpu();
    }
    if (pO[0] != 2.0f) {
        fprintf(stderr, "compute wrong: O[0..7]=%f %f %f %f %f %f %f %f (want 2 3 4 5 6 7 8 9)\n",
                pO[0], pO[1], pO[2], pO[3], pO[4], pO[5], pO[6], pO[7]);
        return 1;
    }
    // Restore bufO to UAV state (the readback left it in COPY_SRC; the
    // benchmark modes dispatch with it as a UAV).
    {
        D3D12_RESOURCE_BARRIER b = {
            .Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            .Transition = {.pResource = bufO,
                           .Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                           .StateBefore = D3D12_RESOURCE_STATE_COPY_SOURCE,
                           .StateAfter = D3D12_RESOURCE_STATE_UNORDERED_ACCESS},
        };
        alloc->Reset();
        list->Reset(alloc, NULL);
        list->ResourceBarrier(1, &b);
        list->Close();
        ID3D12CommandList *ls = list;
        queue->ExecuteCommandLists(1, &ls);
        sync_gpu();
    }

    // ---- mode 1: per-dispatch execute+wait ----
    double t0 = now_us();
    for (int i = 0; i < NDISP; i++) {
        alloc->Reset();
        list->Reset(alloc, pso);
        list->SetDescriptorHeaps(1, &dheap);
        list->SetComputeRootDescriptorTable(0, uav_handle);
        list->Dispatch(1, 1, 1);
        list->Close();
        ID3D12CommandList *ls = list;
        queue->ExecuteCommandLists(1, &ls);
        sync_gpu();
    }
    double m1 = (now_us() - t0) / NDISP;

    // ---- mode 2: batched, one list, N dispatches ----
    t0 = now_us();
    alloc->Reset();
    list->Reset(alloc, pso);
    list->SetDescriptorHeaps(1, &dheap);
    list->SetComputeRootDescriptorTable(0, uav_handle);
    for (int i = 0; i < NDISP; i++) list->Dispatch(1, 1, 1);
    list->Close();
    {
        ID3D12CommandList *ls = list;
        queue->ExecuteCommandLists(1, &ls);
        sync_gpu();
    }
    double m2 = (now_us() - t0) / NDISP;

    // ---- mode 3: pipelined — NLISTS one-dispatch lists, all executed
    // back-to-back, one fence wait (vk mode 3's counterpart) ----
    t0 = now_us();
    alloc->Reset();
    static ID3D12GraphicsCommandList *lists[NLISTS];
    for (int i = 0; i < NLISTS; i++) {
        ID3D12GraphicsCommandList *l2;
        CHK(dev->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, alloc,
            pso, &__uuidof(ID3D12GraphicsCommandList), (void**)&l2));
        l2->SetDescriptorHeaps(1, &dheap);
        l2->SetComputeRootDescriptorTable(0, uav_handle);
        l2->Dispatch(1, 1, 1);
        l2->Close();
        lists[i] = l2;
        ID3D12CommandList *ls = l2;
        queue->ExecuteCommandLists(1, &ls);
    }
    sync_gpu();
    for (int i = 0; i < NLISTS; i++) lists[i]->Release();
    double m3 = (now_us() - t0) / NLISTS;

    // ---- mode 4: record-only CPU (no execute) ----
    t0 = now_us();
    for (int r = 0; r < NDISP / PER_CB; r++) {
        alloc->Reset();
        list->Reset(alloc, pso);
        list->SetDescriptorHeaps(1, &dheap);
        list->SetComputeRootDescriptorTable(0, uav_handle);
        for (int i = 0; i < PER_CB; i++) list->Dispatch(1, 1, 1);
        list->Close();
    }
    double m4 = (now_us() - t0) / NDISP;

    printf("d3d12_bench (D3D12->vkd3d->Vulkan, 64 threads/dispatch, %d dispatches)\n",
           NDISP);
    printf("1. per-dispatch execute+wait: %.3f us/dispatch\n", m1);
    printf("2. batched one list:          %.3f us/dispatch\n", m2);
    printf("3. pipelined (sustained):     %.3f us/dispatch\n", m3);
    printf("4. record-only CPU:           %.3f us/dispatch\n", m4);
    return 0;
}