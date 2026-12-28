/* dxdirect D3D12 frontend — COM classes over the dxd C ABI (v3).
 *
 * F0 compute spine: CreateComputePipelineState → CreateCommandAllocator/List
 * → SetPipelineState/Dispatch/Close → ExecuteCommandLists → Signal →
 * WaitUntilCompleted.
 * F1 graphics spine: CreateGraphicsPipelineState, RTV/DSV descriptors,
 * OMSetRenderTargets, ClearRenderTargetView, vertex/index buffer views,
 * primitive topology, DrawInstanced/DrawIndexedInstanced, viewport/scissor,
 * graphics root signature + descriptor table, Reset. Unimplemented surface
 * returns E_NOTIMPL through generated stubs
 * (frontend/generated/d3d12_com_gen.inc, produced by
 * tools/gen_d3d12_com.py from the vendored Microsoft DirectX headers).
 *
 * Lifetime: child objects hold a non-owning dxd_device*; the device must
 * outlive them (COM refcounts enforce this in practice).
 *
 * Requires COM_NO_WINDOWS_H + frontend/shim on the include path for native
 * builds (see third_party/directx-headers/PROVENANCE.md). */
#pragma once

#ifndef COM_NO_WINDOWS_H
#define COM_NO_WINDOWS_H 1
#endif

#include <d3d12.h>
#include <dxd.h>

#include <dxd_fe/com.h> /* HRESULT discipline (ApiError/protected_call) */

#include <algorithm>
#include <atomic>
#include <cstring>
#include <map>
#include <new>
#include <unordered_map>
#include <vector>

#include "d3d12_com_gen.inc"

namespace dxd {
namespace fe {
namespace com {

/* ---- shared COM plumbing ---- */

inline const IID IID_IUnknown = {0x00000000, 0x0000, 0x0000,
                                 {0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46}};

inline HRESULT hresult_from_dxd(int32_t rc)
{
    switch (rc) {
    case DXD_OK: return S_OK;
    case DXD_ERR_INVALID_ARGUMENT: return E_INVALIDARG;
    case DXD_ERR_OUT_OF_MEMORY: return E_OUTOFMEMORY;
    case DXD_ERR_UNSUPPORTED: return E_NOTIMPL;
    case DXD_ERR_DEVICE_LOST: return E_FAIL;
    default: return E_FAIL;
    }
}

/* QueryInterface for single-inheritance objects: every accepted IID maps to
 * the same address. `iids` must include IID_IUnknown. */
inline HRESULT query_interface(void *self, std::atomic<ULONG> *refs, const IID *iids,
                               size_t count, REFIID riid, void **ppv)
{
    if (ppv == nullptr) {
        return E_POINTER;
    }
    if (riid != nullptr) {
        for (size_t i = 0; i < count; ++i) {
            if (IsEqualGUID(*riid, iids[i])) {
                *ppv = self;
                refs->fetch_add(1, std::memory_order_relaxed);
                return S_OK;
            }
        }
    }
    *ppv = nullptr;
    return E_NOINTERFACE;
}

/* The IUnknown trio + refcount member. `TABLE` is a `static const IID[]`
 * visible in the enclosing class. */
#define DXD_COM_TRIO(TABLE, COUNT)                                                   \
public:                                                                              \
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void **ppv) override       \
    {                                                                                \
        return dxd::fe::com::query_interface(this, &refs_, TABLE, (COUNT), riid, ppv); \
    }                                                                                \
    ULONG STDMETHODCALLTYPE AddRef() override                                        \
    {                                                                                \
        return refs_.fetch_add(1, std::memory_order_relaxed) + 1;                    \
    }                                                                                \
    ULONG STDMETHODCALLTYPE Release() override                                       \
    {                                                                                \
        const ULONG n = refs_.fetch_sub(1, std::memory_order_acq_rel) - 1;           \
        if (n == 0) {                                                                \
            delete this;                                                             \
        }                                                                            \
        return n;                                                                    \
    }                                                                                \
                                                                                     \
protected:                                                                           \
    std::atomic<ULONG> refs_{1};

/* Create-and-QI helper: constructs `OBJ`, hands the caller a reference via
 * `QI`, and drops the construction reference. On failure the object deletes
 * itself through Release. */
template <class T>
inline HRESULT create_and_query(T *obj, REFIID riid, void **ppv)
{
    const HRESULT hr = obj->QueryInterface(riid, ppv);
    obj->Release();
    return hr;
}

/* Mock descriptor-handle increment sizes (documented, not hardware values):
 * 0x20 for CBV/SRV/UAV heaps, 0x10 for everything else. */
inline uint32_t descriptor_increment(D3D12_DESCRIPTOR_HEAP_TYPE type)
{
    return type == D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV ? 0x20u : 0x10u;
}

class DescriptorHeap;

/* Mock-only global registry: heap base -> heap. GPU descriptor handles are
 * self-identifying (heaps are 1 MiB apart, so base = ptr & ~0xFFFFF), which
 * lets SetComputeRootDescriptorTable resolve the heap a handle points into.
 * Single-process mock; real backends resolve handles through the dxd heap
 * object (ABI v4 candidate). */
inline std::unordered_map<uint64_t, DescriptorHeap *> &descriptor_heap_registry()
{
    static std::unordered_map<uint64_t, DescriptorHeap *> registry;
    return registry;
}

/* ---- DescriptorHeap (F1b: mock handle space) ----
 *
 * The dxd ABI has no descriptor-heap object yet, so the heap is frontend-
 * only state: a validated descriptor + a synthesized opaque handle base.
 * Mock handle semantics: CPU and GPU starts share one opaque 64-bit space,
 * heaps are spaced 1 MiB apart, and descriptor entries are addressed as
 * base + index * increment. Real backends replace this with the dxd heap
 * object when it lands (ABI v4 candidate). */

class DescriptorHeap final : public ID3D12DescriptorHeap {
public:
    struct Entry {
        bool in_use = false;
        uint64_t resource = 0; /* dxd buffer/texture handle */
        int32_t kind = DXD_BINDING_BUFFER;
    };

    DescriptorHeap(dxd_device *device, D3D12_DESCRIPTOR_HEAP_DESC desc, uint64_t handle_base)
        : device_(device), desc_(desc), handle_base_(handle_base),
          entries_(desc.NumDescriptors)
    {
        descriptor_heap_registry()[handle_base] = this;
    }
    ~DescriptorHeap() { descriptor_heap_registry().erase(handle_base_); }

    DXD_COM_TRIO(kQis, 5)

    D3D12_DESCRIPTOR_HEAP_DESC STDMETHODCALLTYPE GetDesc(void) override { return desc_; }

    D3D12_CPU_DESCRIPTOR_HANDLE STDMETHODCALLTYPE GetCPUDescriptorHandleForHeapStart(void) override
    {
        D3D12_CPU_DESCRIPTOR_HANDLE handle{};
        handle.ptr = static_cast<SIZE_T>(handle_base_);
        return handle;
    }

    D3D12_GPU_DESCRIPTOR_HANDLE STDMETHODCALLTYPE GetGPUDescriptorHandleForHeapStart(void) override
    {
        D3D12_GPU_DESCRIPTOR_HANDLE handle{};
        handle.ptr = handle_base_;
        return handle;
    }

public:
    uint64_t handle_base() const { return handle_base_; }
    uint32_t increment() const { return descriptor_increment(desc_.Type); }

    /* Writes (or overwrites) the descriptor at `index`; false when out of
     * range. Mock entries carry the resource handle + binding kind only —
     * view descriptions (format/dimension) land with the real dxd heap. */
    bool write_entry(uint32_t index, uint64_t resource, int32_t kind)
    {
        if (index >= desc_.NumDescriptors) {
            return false;
        }
        entries_[index] = Entry{true, resource, kind};
        return true;
    }

    const Entry *entry(uint32_t index) const
    {
        return index < desc_.NumDescriptors ? &entries_[index] : nullptr;
    }

protected:
    dxd_device *device_;
    D3D12_DESCRIPTOR_HEAP_DESC desc_;
    uint64_t handle_base_;
    std::vector<Entry> entries_;
    static const IID kQis[];
    DXD_STUBS_ID3D12DescriptorHeap
};

/* Resolve a 64-bit descriptor handle (CPU or GPU) to its heap entry. */
inline const DescriptorHeap::Entry *lookup_descriptor(uint64_t ptr,
                                                     uint32_t *out_index = nullptr,
                                                     DescriptorHeap **out_heap = nullptr)
{
    const uint64_t base = ptr & ~static_cast<uint64_t>(0xFFFFFu);
    auto it = descriptor_heap_registry().find(base);
    if (it == descriptor_heap_registry().end() || it->second == nullptr) {
        return nullptr;
    }
    DescriptorHeap *heap = it->second;
    const uint64_t incr = heap->increment();
    if (incr == 0 || (ptr - base) % incr != 0) {
        return nullptr;
    }
    const uint32_t index = static_cast<uint32_t>((ptr - base) / incr);
    if (out_index != nullptr) {
        *out_index = index;
    }
    if (out_heap != nullptr) {
        *out_heap = heap;
    }
    return heap->entry(index);
}

/* Frontend GPU-VA registry: D3D12 input-assembly views carry a GPU virtual
 * address (BufferLocation), not a resource pointer, so resources register
 * their dxd GPU address here when created and unregister on destruction. */
struct GpuAddressEntry {
    uint64_t handle;
    bool is_buffer;
    uint64_t size;
};

inline std::map<uint64_t, GpuAddressEntry> &gpu_address_registry()
{
    static std::map<uint64_t, GpuAddressEntry> registry;
    return registry;
}

/* Resolve a GPU virtual address inside a registered buffer to its dxd buffer
 * handle and byte offset (D3D12 view BufferLocation may include an offset). */
inline bool resolve_gpu_buffer_address(uint64_t location, uint64_t &handle, uint64_t &offset)
{
    auto &registry = gpu_address_registry();
    auto it = registry.upper_bound(location);
    if (it == registry.begin()) {
        return false;
    }
    --it;
    const GpuAddressEntry &entry = it->second;
    if (!entry.is_buffer) {
        return false;
    }
    const uint64_t delta = location - it->first;
    if (delta >= entry.size) {
        return false;
    }
    handle = entry.handle;
    offset = delta;
    return true;
}

/* D3D12 -> dxd lowering-state mappings (F1f, ABI v3.4). Only the formats the
 * core currently models are accepted; unsupported formats fail PSO creation
 * instead of being silently dropped. */
inline bool dxd_pipeline_format_from_dxgi(DXGI_FORMAT fmt, int32_t &out)
{
    switch (fmt) {
    case DXGI_FORMAT_R8G8B8A8_UNORM:
        out = DXD_FORMAT_R8G8B8A8_UNORM;
        return true;
    case DXGI_FORMAT_R32G32B32A32_FLOAT:
        out = DXD_FORMAT_R32G32B32A32_FLOAT;
        return true;
    case DXGI_FORMAT_D32_FLOAT:
        out = DXD_FORMAT_D32_FLOAT;
        return true;
    default:
        return false;
    }
}

inline bool dxd_vertex_format_from_dxgi(DXGI_FORMAT fmt, int32_t &out)
{
    switch (fmt) {
    case DXGI_FORMAT_R32G32_FLOAT: out = DXD_VERTEX_FORMAT_FLOAT32X2; return true;
    case DXGI_FORMAT_R32G32B32_FLOAT: out = DXD_VERTEX_FORMAT_FLOAT32X3; return true;
    case DXGI_FORMAT_R32G32B32A32_FLOAT: out = DXD_VERTEX_FORMAT_FLOAT32X4; return true;
    case DXGI_FORMAT_R32_UINT: out = DXD_VERTEX_FORMAT_UINT32X1; return true;
    case DXGI_FORMAT_R32G32_UINT: out = DXD_VERTEX_FORMAT_UINT32X2; return true;
    case DXGI_FORMAT_R32G32B32_UINT: out = DXD_VERTEX_FORMAT_UINT32X3; return true;
    case DXGI_FORMAT_R32G32B32A32_UINT: out = DXD_VERTEX_FORMAT_UINT32X4; return true;
    case DXGI_FORMAT_R32_SINT: out = DXD_VERTEX_FORMAT_SINT32X1; return true;
    case DXGI_FORMAT_R32G32_SINT: out = DXD_VERTEX_FORMAT_SINT32X2; return true;
    case DXGI_FORMAT_R32G32B32_SINT: out = DXD_VERTEX_FORMAT_SINT32X3; return true;
    case DXGI_FORMAT_R32G32B32A32_SINT: out = DXD_VERTEX_FORMAT_SINT32X4; return true;
    case DXGI_FORMAT_R8G8B8A8_UNORM: out = DXD_VERTEX_FORMAT_UNORM8X4; return true;
    case DXGI_FORMAT_R8G8B8A8_SNORM: out = DXD_VERTEX_FORMAT_SNORM8X4; return true;
    case DXGI_FORMAT_R16G16_UNORM: out = DXD_VERTEX_FORMAT_UNORM16X2; return true;
    case DXGI_FORMAT_R16G16B16A16_UNORM: out = DXD_VERTEX_FORMAT_UNORM16X4; return true;
    case DXGI_FORMAT_R16G16_FLOAT: out = DXD_VERTEX_FORMAT_FLOAT16X2; return true;
    case DXGI_FORMAT_R16G16B16A16_FLOAT: out = DXD_VERTEX_FORMAT_FLOAT16X4; return true;
    default: return false;
    }
}

inline bool dxd_topology_type_from_d3d(D3D12_PRIMITIVE_TOPOLOGY_TYPE type, int32_t &out)
{
    switch (type) {
    case D3D12_PRIMITIVE_TOPOLOGY_TYPE_POINT: out = DXD_TOPOLOGY_TYPE_POINT; return true;
    case D3D12_PRIMITIVE_TOPOLOGY_TYPE_LINE: out = DXD_TOPOLOGY_TYPE_LINE; return true;
    case D3D12_PRIMITIVE_TOPOLOGY_TYPE_PATCH: out = DXD_TOPOLOGY_TYPE_PATCH; return true;
    case D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE: out = DXD_TOPOLOGY_TYPE_TRIANGLE; return true;
    default: return false;
    }
}

inline bool dxd_fill_mode_from_d3d(D3D12_FILL_MODE mode, int32_t &out)
{
    switch (mode) {
    case D3D12_FILL_MODE_WIREFRAME: out = DXD_FILL_WIREFRAME; return true;
    case D3D12_FILL_MODE_SOLID: out = DXD_FILL_SOLID; return true;
    default: return false;
    }
}

inline bool dxd_cull_mode_from_d3d(D3D12_CULL_MODE mode, int32_t &out)
{
    switch (mode) {
    case D3D12_CULL_MODE_NONE: out = DXD_CULL_NONE; return true;
    case D3D12_CULL_MODE_FRONT: out = DXD_CULL_FRONT; return true;
    case D3D12_CULL_MODE_BACK: out = DXD_CULL_BACK; return true;
    default: return false;
    }
}

inline bool dxd_compare_op_from_d3d(D3D12_COMPARISON_FUNC func, int32_t &out)
{
    const int value = static_cast<int>(func);
    if (value < static_cast<int>(D3D12_COMPARISON_FUNC_NEVER) ||
        value > static_cast<int>(D3D12_COMPARISON_FUNC_ALWAYS)) {
        return false;
    }
    out = value - static_cast<int>(D3D12_COMPARISON_FUNC_NEVER);
    return true;
}

/* ---- Resource (F1a: buffer or texture over the dxd resource handles) ---- */

class Resource final : public ID3D12Resource {
public:
    enum Kind { kBuffer, kTexture };

    Resource(dxd_device *device, Kind kind, uint64_t handle, D3D12_RESOURCE_DESC desc)
        : device_(device), kind_(kind), handle_(handle), desc_(desc)
    {
        const uint64_t va = gpu_va();
        if (va != 0) {
            const uint64_t size =
                kind_ == kBuffer
                    ? desc_.Width
                    : desc_.Width * (desc_.Height ? desc_.Height : 1) *
                          (desc_.Format == DXGI_FORMAT_R32G32B32A32_FLOAT
                               ? 16
                               : (desc_.Format == DXGI_FORMAT_R8G8B8A8_UNORM ||
                                          desc_.Format == DXGI_FORMAT_D32_FLOAT
                                      ? 4
                                      : 0));
            gpu_address_registry()[va] = GpuAddressEntry{handle_, kind_ == kBuffer, size};
        }
    }
    ~Resource()
    {
        const uint64_t va = gpu_va();
        if (va != 0) {
            auto it = gpu_address_registry().find(va);
            if (it != gpu_address_registry().end() && it->second.handle == handle_) {
                gpu_address_registry().erase(it);
            }
        }
        if (kind_ == kBuffer) {
            dxd_device_destroy_buffer(device_, handle_);
        } else {
            dxd_device_destroy_texture(device_, handle_);
        }
    }

    DXD_COM_TRIO(kQis, 5)

public:
    uint64_t native() const { return handle_; }
    Kind kind() const { return kind_; }

    uint64_t gpu_va() const
    {
        uint64_t va = 0;
        const int32_t rc =
            kind_ == kBuffer ? dxd_buffer_get_gpu_address(device_, handle_, &va)
                             : dxd_texture_get_gpu_address(device_, handle_, &va);
        return rc == DXD_OK ? va : 0;
    }

    /* Mock semantics: one allocation per resource, so Map ignores the
     * subresource/read-range and maps the whole buffer. Textures have no
     * CPU mapping in the dxd ABI — Map answers E_NOTIMPL there. */
    HRESULT STDMETHODCALLTYPE Map(UINT Subresource, const D3D12_RANGE *p_read_range,
                                  void **pp_data) override
    {
        (void)Subresource;
        (void)p_read_range;
        if (pp_data == nullptr) {
            return E_POINTER;
        }
        if (kind_ != kBuffer) {
            return hresult_from_dxd(DXD_ERR_UNSUPPORTED);
        }
        void *ptr = nullptr;
        const int32_t rc =
            dxd_buffer_map(device_, handle_, 0, static_cast<size_t>(desc_.Width), &ptr);
        if (rc != DXD_OK) {
            return hresult_from_dxd(rc);
        }
        *pp_data = ptr;
        return S_OK;
    }

    void STDMETHODCALLTYPE Unmap(UINT Subresource, const D3D12_RANGE *p_written_range) override
    {
        (void)Subresource;
        (void)p_written_range;
        if (kind_ == kBuffer) {
            dxd_buffer_unmap(device_, handle_);
        }
    }

    D3D12_RESOURCE_DESC STDMETHODCALLTYPE GetDesc(void) override { return desc_; }

    D3D12_GPU_VIRTUAL_ADDRESS STDMETHODCALLTYPE GetGPUVirtualAddress(void) override
    {
        uint64_t va = 0;
        const int32_t rc =
            kind_ == kBuffer ? dxd_buffer_get_gpu_address(device_, handle_, &va)
                             : dxd_texture_get_gpu_address(device_, handle_, &va);
        return rc == DXD_OK ? static_cast<D3D12_GPU_VIRTUAL_ADDRESS>(va) : 0;
    }

protected:
    dxd_device *device_;
    Kind kind_;
    uint64_t handle_;
    D3D12_RESOURCE_DESC desc_;
    static const IID kQis[];
    DXD_STUBS_ID3D12Resource
};

/* ---- RootSignature (F1c mock + F1d real RTS0 formats) ----
 *
 * CreateRootSignature auto-detects the blob format:
 *
 * 1. REAL: a DXBC container whose "RTS0" chunk holds the serialized root
 *    signature (what D3D12SerializeRootSignature / DXC emit). Layout per the
 *    LLVM DXContainer docs + Microsoft DirectX-Specs SerializedRootSignatures
 *    (chunk payload, all offsets relative to the chunk data start):
 *      header (24 B): version u32 (1 = v1.0, 2 = v1.1), num_parameters,
 *        parameters_offset, num_static_samplers, static_samplers_offset,
 *        flags;
 *      per parameter (12 B): {parameter_type, shader_visibility,
 *        parameter_offset}; types: 0 = descriptor table, 1 = 32-bit root
 *        constants, 2/3/4 = CBV/SRV/UAV root descriptor, 5 = root descriptor;
 *      descriptor table payload: {num_ranges, ranges_offset}; each range 20 B
 *        (v1.0) or 24 B (v1.1, flags dword before the table-start offset):
 *        {range_type (0 SRV/1 UAV/2 CBV/3 SAMPLER), num_descriptors,
 *        base_shader_register, register_space, offset_in_descriptors_...};
 *      static samplers 52 B each (parsed, not yet acted on).
 *    v1.2+ and unbounded (0xFFFFFFFF) ranges are rejected for now.
 *
 * 2. MOCK ('SXRD'): little-endian u32s — [0] magic 0x44525853, [1] version
 *    = 1, [2] table count N, then N * 3 u32s {root_parameter_index,
 *    base_shader_register, num_descriptors}.
 *
 * Each descriptor-table parameter maps to one dxd descriptor-set layout
 * (slots = base_shader_register + k over the table's descriptor count); a
 * combined layout (sorted union) backs pipelines. Non-table parameters are
 * parsed and preserved (root-index-addressable, empty) for the upcoming
 * SetComputeRoot32BitConstants / CBV work. */

class RootSignature final : public ID3D12RootSignature {
public:
    struct Table {
        uint32_t root_index;
        uint32_t base_register;
        uint32_t num_descriptors;
        int32_t range_type; /* 0 SRV / 1 UAV / 2 CBV / 3 SAMPLER / -1 non-table */
    };

    static const uint32_t kMagic = 0x44525853u; /* 'SXRD' */
    static const uint32_t kVersion = 1;
    static const uint32_t kMaxTables = 64;

    static uint32_t read_u32(const uint8_t *blob, size_t off)
    {
        uint32_t v = 0;
        memcpy(&v, blob + off, sizeof(v));
        return v;
    }

    /* Parses a blob into per-root-parameter Tables. Descriptor tables carry
     * their range detail; other parameter types become empty tables
     * (range_type -1) so root-parameter indexing stays aligned. Returns
     * false on any malformation. */
    static bool parse_tables(const uint8_t *blob, size_t blob_len,
                             std::vector<Table> &out)
    {
        /* Mock 'SXRD' format. */
        uint32_t header[3] = {0, 0, 0};
        memcpy(header, blob, sizeof(header));
        if (header[0] == kMagic) {
            if (header[1] != kVersion || header[2] == 0 || header[2] > kMaxTables) {
                return false;
            }
            if (blob_len < 12 + static_cast<size_t>(header[2]) * 12) {
                return false;
            }
            for (uint32_t i = 0; i < header[2]; ++i) {
                const size_t triple = 12 + i * 12;
                const uint32_t root_index = read_u32(blob, triple);
                const uint32_t base = read_u32(blob, triple + 4);
                const uint32_t count = read_u32(blob, triple + 8);
                if (count == 0 || count > 4096) {
                    return false;
                }
                out.push_back(Table{root_index, base, count, 0});
            }
            std::sort(out.begin(), out.end(),
                      [](const Table &a, const Table &b) { return a.root_index < b.root_index; });
            return true;
        }

        /* Real DXBC/RTS0: locate the chunk (fourcc + size + payload). */
        for (size_t at = 0; at + 8 <= blob_len; ++at) {
            if (blob[at] != 'R' || blob[at + 1] != 'T' || blob[at + 2] != 'S' ||
                blob[at + 3] != '0') {
                continue;
            }
            const size_t chunk_size = read_u32(blob, at + 4);
            const size_t payload = at + 8;
            if (chunk_size < 24 || payload + chunk_size > blob_len) {
                continue;
            }
            return parse_rts0(blob, payload, chunk_size, out);
        }
        return false;
    }

    /* RTS0 chunk payload (offsets relative to `payload`). Versions 1.0/1.1
     * only; v1.2+ and unbounded ranges are rejected. */
    static bool parse_rts0(const uint8_t *blob, size_t payload, size_t chunk_size,
                           std::vector<Table> &out)
    {
        const uint32_t version = read_u32(blob, payload);
        const uint32_t num_params = read_u32(blob, payload + 4);
        const uint32_t params_off = read_u32(blob, payload + 8);
        const uint32_t num_samplers = read_u32(blob, payload + 12);
        const uint32_t samplers_off = read_u32(blob, payload + 16);
        /* flags at payload+20 — parsed for future use, not acted on. */
        (void)samplers_off;
        (void)num_samplers;

        if (version != 1 && version != 2) {
            return false; /* v1.2+/chunked: future work */
        }
        if (num_params == 0 || num_params > kMaxTables) {
            return false;
        }
        if (static_cast<size_t>(params_off) + num_params * 12 > chunk_size) {
            return false;
        }

        const bool ranges_24 = version >= 2;
        const size_t range_size = ranges_24 ? 24 : 20;

        for (uint32_t i = 0; i < num_params; ++i) {
            const size_t hdr = params_off + i * 12;
            const uint32_t type = read_u32(blob, payload + hdr);
            const uint32_t param_off = read_u32(blob, payload + hdr + 8);
            if (static_cast<size_t>(param_off) + 8 > chunk_size) {
                return false;
            }
            if (type == 0) {
                /* descriptor table: {num_ranges, ranges_offset} */
                const uint32_t num_ranges = read_u32(blob, payload + param_off);
                const uint32_t ranges_off = read_u32(blob, payload + param_off + 4);
                if (num_ranges == 0 || num_ranges > 4096) {
                    return false;
                }
                if (static_cast<size_t>(ranges_off) + num_ranges * range_size > chunk_size) {
                    return false;
                }
                uint32_t base_register = 0;
                uint64_t total = 0;
                int32_t range_type = 0;
                bool first = true;
                for (uint32_t r = 0; r < num_ranges; ++r) {
                    const size_t range = ranges_off + r * range_size;
                    const uint32_t rtype = read_u32(blob, payload + range);
                    const uint32_t num = read_u32(blob, payload + range + 4);
                    const uint32_t base = read_u32(blob, payload + range + 8);
                    if (num == 0xFFFFFFFFu) {
                        return false; /* unbounded: not supported yet */
                    }
                    if (num > 4096) {
                        return false;
                    }
                    if (first) {
                        base_register = base;
                        range_type = static_cast<int32_t>(rtype);
                        first = false;
                    }
                    total += num;
                }
                if (total == 0 || total > 65535) {
                    return false;
                }
                out.push_back(Table{i, base_register, static_cast<uint32_t>(total), range_type});
            } else if (type >= 1 && type <= 5) {
                /* constants / CBV / SRV / UAV / root descriptor: parsed for
                 * future binding work; empty table keeps root indexing. */
                out.push_back(Table{i, 0, 0, -1});
            } else {
                return false;
            }
        }
        return true;
    }

    /* Parses `blob` (auto-detects RTS0 vs 'SXRD'); returns nullptr on any
     * malformation (nothing created). On success the object owns one dxd
     * layout per descriptor-table parameter plus the combined layout. */
    static RootSignature *create(dxd_device *device, const void *blob, size_t blob_len)
    {
        if (blob == nullptr || blob_len < 12) {
            return nullptr;
        }
        const uint8_t *bytes = static_cast<const uint8_t *>(blob);

        std::vector<Table> tables;
        if (!parse_tables(bytes, blob_len, tables)) {
            return nullptr;
        }

        std::vector<uint64_t> layouts;
        std::vector<uint32_t> combined_slots;
        layouts.reserve(tables.size());

        for (size_t i = 0; i < tables.size(); ++i) {
            const Table &table = tables[i];
            std::vector<dxd_descriptor_slot> slots;
            slots.reserve(table.num_descriptors);
            for (uint32_t k = 0; k < table.num_descriptors; ++k) {
                slots.push_back(dxd_descriptor_slot{table.base_register + k, DXD_BINDING_BUFFER});
                combined_slots.push_back(table.base_register + k);
            }
            uint64_t layout = 0;
            if (dxd_device_create_descriptor_set_layout(device, slots.data(), slots.size(),
                                                        &layout) != DXD_OK) {
                destroy_partial(device, layouts, {});
                return nullptr;
            }
            layouts.push_back(layout);
        }

        /* Combined layout: sorted, deduplicated slot list. */
        std::sort(combined_slots.begin(), combined_slots.end());
        combined_slots.erase(std::unique(combined_slots.begin(), combined_slots.end()),
                             combined_slots.end());
        std::vector<dxd_descriptor_slot> combined;
        combined.reserve(combined_slots.size());
        for (uint32_t slot : combined_slots) {
            combined.push_back(dxd_descriptor_slot{slot, DXD_BINDING_BUFFER});
        }
        uint64_t combined_layout = 0;
        if (dxd_device_create_descriptor_set_layout(device, combined.data(), combined.size(),
                                                    &combined_layout) != DXD_OK) {
            destroy_partial(device, layouts, {});
            return nullptr;
        }

        auto *rs = new (std::nothrow) RootSignature(device, std::move(tables),
                                                    std::move(layouts), combined_layout);
        if (rs == nullptr) {
            destroy_partial(device, layouts, combined_layout);
            return nullptr;
        }
        return rs;
    }

    ~RootSignature()
    {
        for (uint64_t layout : layouts_) {
            dxd_device_destroy_descriptor_set_layout(device_, layout);
        }
        if (combined_layout_ != 0) {
            dxd_device_destroy_descriptor_set_layout(device_, combined_layout_);
        }
    }

    DXD_COM_TRIO(kQis, 4)

public:
    const std::vector<Table> &tables() const { return tables_; }
    size_t table_count() const { return tables_.size(); }
    uint64_t layout_for_table(size_t index) const
    {
        return index < layouts_.size() ? layouts_[index] : 0;
    }
    uint64_t combined_layout() const { return combined_layout_; }

protected:
    RootSignature(dxd_device *device, std::vector<Table> tables, std::vector<uint64_t> layouts,
                  uint64_t combined_layout)
        : device_(device), tables_(std::move(tables)), layouts_(std::move(layouts)),
          combined_layout_(combined_layout)
    {
    }

    static void destroy_partial(dxd_device *device, const std::vector<uint64_t> &layouts,
                                uint64_t extra)
    {
        for (uint64_t layout : layouts) {
            dxd_device_destroy_descriptor_set_layout(device, layout);
        }
        if (extra != 0) {
            dxd_device_destroy_descriptor_set_layout(device, extra);
        }
    }

    dxd_device *device_;
    std::vector<Table> tables_;
    std::vector<uint64_t> layouts_;
    uint64_t combined_layout_;
    static const IID kQis[];
    DXD_STUBS_ID3D12RootSignature
};

/* ---- PipelineState (owns one dxd pipeline + its layout/shader) ---- */

class PipelineState final : public ID3D12PipelineState {
public:
    PipelineState(dxd_device *device, uint64_t layout, uint64_t vertex_shader,
                  uint64_t pixel_shader, uint64_t pipeline, bool owns_layout,
                  ID3D12RootSignature *root_signature)
        : device_(device), layout_(layout), vertex_shader_(vertex_shader),
          pixel_shader_(pixel_shader), pipeline_(pipeline), owns_layout_(owns_layout),
          root_signature_(root_signature)
    {
        if (root_signature_ != nullptr) {
            root_signature_->AddRef();
        }
    }
    ~PipelineState()
    {
        dxd_device_destroy_pipeline(device_, pipeline_);
        if (owns_layout_) {
            dxd_device_destroy_descriptor_set_layout(device_, layout_);
        }
        if (vertex_shader_ != 0) {
            dxd_device_destroy_shader(device_, vertex_shader_);
        }
        if (pixel_shader_ != 0) {
            dxd_device_destroy_shader(device_, pixel_shader_);
        }
        if (root_signature_ != nullptr) {
            root_signature_->Release();
        }
    }

    DXD_COM_TRIO(kQis, 2)

public:
    uint64_t native_pipeline() const { return pipeline_; }

    /* Borrowed typed view of the pipeline's root signature (nullptr when the
     * PSO was created without one). The RS reference is held by the PSO. */
    RootSignature *root_signature_impl() const
    {
        if (root_signature_ == nullptr) {
            return nullptr;
        }
        ID3D12RootSignature *typed = nullptr;
        if (FAILED(root_signature_->QueryInterface(&IID_ID3D12RootSignature,
                                                   reinterpret_cast<void **>(&typed)))) {
            return nullptr;
        }
        auto *rs = static_cast<RootSignature *>(typed);
        typed->Release();
        return rs;
    }

protected:
    dxd_device *device_;
    uint64_t layout_;
    uint64_t vertex_shader_;
    uint64_t pixel_shader_;
    uint64_t pipeline_;
    bool owns_layout_;
    ID3D12RootSignature *root_signature_;
    static const IID kQis[];
    DXD_STUBS_ID3D12PipelineState
};

/* ---- CommandList ---- */

class CommandList final : public ID3D12GraphicsCommandList {
public:
    CommandList(dxd_device *device, dxd_command_list *list)
        : device_(device), list_(list)
    {
    }
    ~CommandList()
    {
        reset_state();
        dxd_cmdlist_destroy(list_);
    }

    DXD_COM_TRIO(kQis, 3)

public:
    bool is_closed() const { return closed_; }
    dxd_command_list *native() const { return list_; }

    /* Drops list-side GPU references and frontend state (shared by Reset and
     * the destructor). Descriptor sets are created per root-table binding and
     * owned by the list. */
    void reset_state()
    {
        for (uint64_t set : owned_sets_) {
            dxd_device_destroy_descriptor_set(device_, set);
        }
        owned_sets_.clear();
        if (pso_ref_ != nullptr) {
            pso_ref_->Release();
            pso_ref_ = nullptr;
        }
        if (graphics_rs_ref_ != nullptr) {
            graphics_rs_ref_->Release();
            graphics_rs_ref_ = nullptr;
        }
        viewports_.clear();
        scissor_rects_.clear();
    }

    RootSignature *pso_root_signature() const
    {
        if (pso_ref_ == nullptr) {
            return nullptr;
        }
        auto *pso = static_cast<PipelineState *>(pso_ref_);
        return pso->root_signature_impl();
    }

    RootSignature *graphics_root_signature() const
    {
        if (graphics_rs_ref_ != nullptr) {
            ID3D12RootSignature *typed = nullptr;
            if (FAILED(graphics_rs_ref_->QueryInterface(
                    &IID_ID3D12RootSignature, reinterpret_cast<void **>(&typed)))) {
                return nullptr;
            }
            auto *rs = static_cast<RootSignature *>(typed);
            typed->Release();
            return rs;
        }
        return pso_root_signature();
    }

    void STDMETHODCALLTYPE SetPipelineState(ID3D12PipelineState *pPipelineState) override
    {
        if (pPipelineState == nullptr) {
            return;
        }
        ID3D12PipelineState *native = nullptr;
        if (FAILED(pPipelineState->QueryInterface(&IID_ID3D12PipelineState,
                                                  reinterpret_cast<void **>(&native)))) {
            return;
        }
        auto *impl = static_cast<PipelineState *>(native);
        dxd_cmdlist_set_pipeline(list_, impl->native_pipeline());
        native->Release();
        /* Hold the PSO so SetComputeRootDescriptorTable can reach its root
         * signature for the list's lifetime (Reset/replace drops the old
         * reference; the destructor releases the last one). */
        if (pso_ref_ != nullptr) {
            pso_ref_->Release();
        }
        pso_ref_ = pPipelineState;
        pPipelineState->AddRef();
    }

    void STDMETHODCALLTYPE Dispatch(UINT x, UINT y, UINT z) override
    {
        dxd_cmdlist_dispatch(list_, x, y, z);
    }

    /* F1c binding: resolve the GPU descriptor handle through the mock heap
     * registry, collect the table's live descriptors into a dxd descriptor
     * set on the RS's per-table layout, and bind it. Malformed inputs are
     * ignored (the mock records nothing); D3D12 proper would fault the
     * call. Sets live until this list is Reset or destroyed. */
    void bind_root_descriptor_table(RootSignature *rs, UINT root_parameter_index,
                                    D3D12_GPU_DESCRIPTOR_HANDLE base_location)
    {
        if (rs == nullptr || root_parameter_index >= rs->table_count()) {
            return;
        }
        const RootSignature::Table &table = rs->tables()[root_parameter_index];
        uint32_t start = 0;
        DescriptorHeap *heap = nullptr;
        if (lookup_descriptor(base_location.ptr, &start, &heap) == nullptr) {
            return;
        }

        std::vector<dxd_descriptor_binding> bindings;
        bindings.reserve(table.num_descriptors);
        for (uint32_t k = 0; k < table.num_descriptors; ++k) {
            const DescriptorHeap::Entry *entry = heap->entry(start + k);
            if (entry == nullptr || !entry->in_use) {
                continue;
            }
            bindings.push_back(
                dxd_descriptor_binding{table.base_register + k, entry->kind, entry->resource});
        }
        if (bindings.empty()) {
            return;
        }

        /* Pipelines are created against the root signature's combined layout,
         * so every table's set is created against that same layout (the table's
         * live bindings are a subset of its slots). */
        uint64_t set = 0;
        if (dxd_device_create_descriptor_set(device_, rs->combined_layout(), bindings.data(),
                                             bindings.size(), &set) != DXD_OK) {
            return;
        }
        owned_sets_.push_back(set);
        dxd_cmdlist_bind_descriptor_set(list_, set);
    }

    void STDMETHODCALLTYPE SetComputeRootDescriptorTable(UINT RootParameterIndex,
                                                         D3D12_GPU_DESCRIPTOR_HANDLE BaseLocation)
        override
    {
        bind_root_descriptor_table(pso_root_signature(), RootParameterIndex, BaseLocation);
    }

    void STDMETHODCALLTYPE SetGraphicsRootSignature(ID3D12RootSignature *pRootSignature) override
    {
        if (graphics_rs_ref_ != nullptr) {
            graphics_rs_ref_->Release();
            graphics_rs_ref_ = nullptr;
        }
        if (pRootSignature != nullptr) {
            pRootSignature->AddRef();
            graphics_rs_ref_ = pRootSignature;
        }
    }

    void STDMETHODCALLTYPE SetGraphicsRootDescriptorTable(
        UINT RootParameterIndex, D3D12_GPU_DESCRIPTOR_HANDLE BaseDescriptor) override
    {
        bind_root_descriptor_table(graphics_root_signature(), RootParameterIndex, BaseDescriptor);
    }

    HRESULT STDMETHODCALLTYPE Close() override
    {
        closed_ = true;
        return S_OK;
    }

    /* F1e reset: discard recorded commands and bindings; optionally start a
     * new list with `p_initial_state` already bound (the D3D12 idiom). */
    HRESULT STDMETHODCALLTYPE Reset(ID3D12CommandAllocator *p_allocator,
                                    ID3D12PipelineState *p_initial_state) override
    {
        (void)p_allocator; /* allocator memory is backend-owned; no dxd handle */
        if (p_allocator == nullptr) {
            return E_INVALIDARG;
        }
        reset_state();
        const int32_t rc = dxd_cmdlist_reset(list_);
        if (rc != DXD_OK) {
            return hresult_from_dxd(rc);
        }
        closed_ = false;
        if (p_initial_state != nullptr) {
            SetPipelineState(p_initial_state);
        }
        return S_OK;
    }

    /* Descriptor heaps resolve through the frontend heap registry, so the
     * mock records nothing per heap; the call is accepted for API flow. */
    void STDMETHODCALLTYPE SetDescriptorHeaps(UINT NumDescriptorHeaps,
                                              ID3D12DescriptorHeap *const *ppDescriptorHeaps) override
    {
        (void)NumDescriptorHeaps;
        (void)ppDescriptorHeaps;
    }

    /* F1e render-target binding: CPU descriptor handles -> heap entries ->
     * texture handles. Depth-stencil binding is parsed but not yet submitted
     * (no core depth command in this increment). */
    void STDMETHODCALLTYPE OMSetRenderTargets(
        UINT NumRenderTargetDescriptors, const D3D12_CPU_DESCRIPTOR_HANDLE *pRenderTargetDescriptors,
        BOOL RTsSingleHandleToDescriptorRange,
        const D3D12_CPU_DESCRIPTOR_HANDLE *pDepthStencilDescriptor) override
    {
        (void)pDepthStencilDescriptor;
        std::vector<uint64_t> targets;
        if (NumRenderTargetDescriptors > 0 && pRenderTargetDescriptors != nullptr) {
            targets.reserve(NumRenderTargetDescriptors);
            if (RTsSingleHandleToDescriptorRange) {
                uint32_t start = 0;
                DescriptorHeap *heap = nullptr;
                if (lookup_descriptor(pRenderTargetDescriptors[0].ptr, &start, &heap) !=
                    nullptr) {
                    for (UINT i = 0; i < NumRenderTargetDescriptors; ++i) {
                        const DescriptorHeap::Entry *entry = heap->entry(start + i);
                        if (entry != nullptr && entry->in_use &&
                            entry->kind == DXD_BINDING_TEXTURE) {
                            targets.push_back(entry->resource);
                        }
                    }
                }
            } else {
                for (UINT i = 0; i < NumRenderTargetDescriptors; ++i) {
                    const DescriptorHeap::Entry *entry =
                        lookup_descriptor(pRenderTargetDescriptors[i].ptr);
                    if (entry != nullptr && entry->in_use && entry->kind == DXD_BINDING_TEXTURE) {
                        targets.push_back(entry->resource);
                    }
                }
            }
        }
        dxd_cmdlist_bind_render_targets(list_, targets.empty() ? nullptr : targets.data(),
                                        targets.size());
    }

    /* Full-target clear subset; partial-rect lists clear the whole target. */
    void STDMETHODCALLTYPE ClearRenderTargetView(D3D12_CPU_DESCRIPTOR_HANDLE RenderTargetView,
                                                 const FLOAT ColorRGBA[4], UINT NumRects,
                                                 const D3D12_RECT *pRects) override
    {
        (void)NumRects;
        (void)pRects;
        if (ColorRGBA == nullptr) {
            return;
        }
        const DescriptorHeap::Entry *entry = lookup_descriptor(RenderTargetView.ptr);
        if (entry == nullptr || !entry->in_use || entry->kind != DXD_BINDING_TEXTURE) {
            return;
        }
        const float color[4] = {ColorRGBA[0], ColorRGBA[1], ColorRGBA[2], ColorRGBA[3]};
        dxd_cmdlist_clear_render_target(list_, entry->resource, color);
    }

    /* F1e input assembly: views carry GPU virtual addresses (BufferLocation);
     * resolve them through the frontend GPU-VA registry. */
    void STDMETHODCALLTYPE IASetVertexBuffers(UINT StartSlot, UINT NumViews,
                                              const D3D12_VERTEX_BUFFER_VIEW *pViews) override
    {
        if (pViews == nullptr) {
            return;
        }
        for (UINT i = 0; i < NumViews; ++i) {
            const D3D12_VERTEX_BUFFER_VIEW &view = pViews[i];
            const uint32_t slot = StartSlot + i;
            if (view.BufferLocation == 0) {
                dxd_cmdlist_bind_vertex_buffer(list_, slot, 0, 0, 0);
                continue;
            }
            uint64_t handle = 0, offset = 0;
            if (!resolve_gpu_buffer_address(view.BufferLocation, handle, offset)) {
                continue;
            }
            dxd_cmdlist_bind_vertex_buffer(list_, slot, handle, offset, view.StrideInBytes);
        }
    }

    void STDMETHODCALLTYPE IASetIndexBuffer(const D3D12_INDEX_BUFFER_VIEW *pView) override
    {
        if (pView == nullptr) {
            return;
        }
        if (pView->BufferLocation == 0) {
            dxd_cmdlist_bind_index_buffer(list_, 0, 0, DXD_INDEX_FORMAT_U16);
            return;
        }
        int32_t format = -1;
        switch (pView->Format) {
        case DXGI_FORMAT_R16_UINT:
            format = DXD_INDEX_FORMAT_U16;
            break;
        case DXGI_FORMAT_R32_UINT:
            format = DXD_INDEX_FORMAT_U32;
            break;
        default:
            return; /* unsupported index format: ignore like other bad views */
        }
        uint64_t handle = 0, offset = 0;
        if (!resolve_gpu_buffer_address(pView->BufferLocation, handle, offset)) {
            return;
        }
        dxd_cmdlist_bind_index_buffer(list_, handle, offset, format);
    }

    void STDMETHODCALLTYPE IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY PrimitiveTopology) override
    {
        dxd_cmdlist_set_primitive_topology(list_, static_cast<uint32_t>(PrimitiveTopology));
    }

    void STDMETHODCALLTYPE DrawInstanced(UINT VertexCountPerInstance, UINT InstanceCount,
                                         UINT StartVertexLocation,
                                         UINT StartInstanceLocation) override
    {
        dxd_cmdlist_draw(list_, VertexCountPerInstance, InstanceCount, StartVertexLocation,
                         StartInstanceLocation);
    }

    void STDMETHODCALLTYPE DrawIndexedInstanced(UINT IndexCountPerInstance, UINT InstanceCount,
                                                UINT StartIndexLocation, INT BaseVertexLocation,
                                                UINT StartInstanceLocation) override
    {
        dxd_cmdlist_draw_indexed(list_, IndexCountPerInstance, InstanceCount, StartIndexLocation,
                                 BaseVertexLocation, StartInstanceLocation);
    }

    void STDMETHODCALLTYPE RSSetViewports(UINT NumViewports,
                                          const D3D12_VIEWPORT *pViewports) override
    {
        viewports_.clear();
        std::vector<dxd_viewport> views;
        if (NumViewports > 0 && pViewports != nullptr) {
            viewports_.assign(pViewports, pViewports + NumViewports);
            views.reserve(NumViewports);
            for (UINT i = 0; i < NumViewports; ++i) {
                views.push_back(dxd_viewport{pViewports[i].TopLeftX, pViewports[i].TopLeftY,
                                             pViewports[i].Width, pViewports[i].Height,
                                             pViewports[i].MinDepth, pViewports[i].MaxDepth});
            }
        }
        dxd_cmdlist_set_viewports(list_, views.empty() ? nullptr : views.data(), views.size());
    }

    void STDMETHODCALLTYPE RSSetScissorRects(UINT NumRects, const D3D12_RECT *pRects) override
    {
        scissor_rects_.clear();
        std::vector<dxd_rect> rects;
        if (NumRects > 0 && pRects != nullptr) {
            scissor_rects_.assign(pRects, pRects + NumRects);
            rects.reserve(NumRects);
            for (UINT i = 0; i < NumRects; ++i) {
                rects.push_back(
                    dxd_rect{pRects[i].left, pRects[i].top, pRects[i].right, pRects[i].bottom});
            }
        }
        dxd_cmdlist_set_scissor_rects(list_, rects.empty() ? nullptr : rects.data(),
                                      rects.size());
    }

    /* Buffer-to-buffer copy. Non-buffer resources and null pointers are
     * ignored (the mock records nothing). Texture transfers live in
     * CopyTextureRegion below (full-size subset). */
    void STDMETHODCALLTYPE CopyBufferRegion(ID3D12Resource *p_dst_buffer, UINT64 dst_offset,
                                            ID3D12Resource *p_src_buffer, UINT64 src_offset,
                                            UINT64 num_bytes) override
    {
        if (p_dst_buffer == nullptr || p_src_buffer == nullptr) {
            return;
        }
        ID3D12Resource *dst = nullptr;
        ID3D12Resource *src = nullptr;
        if (FAILED(p_dst_buffer->QueryInterface(&IID_ID3D12Resource,
                                                reinterpret_cast<void **>(&dst)))) {
            return;
        }
        if (FAILED(p_src_buffer->QueryInterface(&IID_ID3D12Resource,
                                                reinterpret_cast<void **>(&src)))) {
            dst->Release();
            return;
        }
        auto *d = static_cast<Resource *>(dst);
        auto *s = static_cast<Resource *>(src);
        if (d->kind() == Resource::kBuffer && s->kind() == Resource::kBuffer) {
            dxd_cmdlist_copy_buffer(list_, d->native(), dst_offset, s->native(), src_offset,
                                    static_cast<size_t>(num_bytes));
        }
        dst->Release();
        src->Release();
    }

    /* Minimal D3D12 subset of CopyTextureRegion: a FULL-SIZE transfer
     * between (a) a 2D texture (subresource 0) and a buffer with a
     * placed footprint (packed rows) — the upload/download staging
     * pattern D3D12 apps use — or (b) two same-desc textures (whole
     * storage). Recorded as the dxd whole-copy commands;
     * usage/range/format validation happens at submit time (backend
     * rules mirror the mock's). Everything else (offsets, mip/array
     * slices, partial boxes) is ignored, per CopyBufferRegion's
     * record-time discipline. */
    void STDMETHODCALLTYPE CopyTextureRegion(const D3D12_TEXTURE_COPY_LOCATION *p_dst, UINT dst_x,
                                            UINT dst_y, UINT dst_z,
                                            const D3D12_TEXTURE_COPY_LOCATION *p_src,
                                            const D3D12_BOX *p_src_box) override
    {
        if (p_dst == nullptr || p_src == nullptr || p_dst->pResource == nullptr ||
            p_src->pResource == nullptr) {
            return;
        }
        // Texture -> texture (both SUBRESOURCE_INDEX, subresource 0):
        // the whole-storage copy, same descs only.
        if (p_dst->Type == D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX &&
            p_src->Type == D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX) {
            if (p_dst->SubresourceIndex != 0 || p_src->SubresourceIndex != 0 || dst_x != 0 ||
                dst_y != 0 || dst_z != 0) {
                return;
            }
            ID3D12Resource *dst_raw = nullptr;
            ID3D12Resource *src_raw = nullptr;
            if (FAILED(p_dst->pResource->QueryInterface(&IID_ID3D12Resource,
                                                        reinterpret_cast<void **>(&dst_raw))) ||
                FAILED(p_src->pResource->QueryInterface(&IID_ID3D12Resource,
                                                        reinterpret_cast<void **>(&src_raw)))) {
                if (dst_raw != nullptr) {
                    dst_raw->Release();
                }
                if (src_raw != nullptr) {
                    src_raw->Release();
                }
                return;
            }
            auto *dst_t = static_cast<Resource *>(dst_raw);
            auto *src_t = static_cast<Resource *>(src_raw);
            if (dst_t->kind() == Resource::kTexture && src_t->kind() == Resource::kTexture) {
                const D3D12_RESOURCE_DESC dd = dst_t->GetDesc();
                const D3D12_RESOURCE_DESC sd = src_t->GetDesc();
                if (dd.Width == sd.Width && dd.Height == sd.Height && dd.Format == sd.Format) {
                    dxd_cmdlist_copy_texture_to_texture(list_, dst_t->native(), src_t->native());
                }
            }
            dst_raw->Release();
            src_raw->Release();
            return;
        }
        // One side must be the texture (SUBRESOURCE_INDEX, subresource 0),
        // the other the buffer (PLACED_FOOTPRINT at offset 0); direction
        // falls out of which side is which.
        const D3D12_TEXTURE_COPY_LOCATION *tex_loc = nullptr;
        const D3D12_TEXTURE_COPY_LOCATION *buf_loc = nullptr;
        if (p_dst->Type == D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX &&
            p_src->Type == D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT) {
            tex_loc = p_dst;
            buf_loc = p_src; /* upload: buffer -> texture */
        } else if (p_src->Type == D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX &&
                   p_dst->Type == D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT) {
            tex_loc = p_src;
            buf_loc = p_dst; /* download: texture -> buffer */
        } else {
            return;
        }
        if (tex_loc->SubresourceIndex != 0 || buf_loc->PlacedFootprint.Offset != 0 ||
            dst_x != 0 || dst_y != 0 || dst_z != 0) {
            return;
        }
        if (p_src_box != nullptr &&
            (p_src_box->left != 0 || p_src_box->top != 0 || p_src_box->front != 0)) {
            return;
        }
        ID3D12Resource *tex_raw = nullptr;
        ID3D12Resource *buf_raw = nullptr;
        if (FAILED(tex_loc->pResource->QueryInterface(&IID_ID3D12Resource,
                                                      reinterpret_cast<void **>(&tex_raw))) ||
            FAILED(buf_loc->pResource->QueryInterface(&IID_ID3D12Resource,
                                                      reinterpret_cast<void **>(&buf_raw)))) {
            if (tex_raw != nullptr) {
                tex_raw->Release();
            }
            if (buf_raw != nullptr) {
                buf_raw->Release();
            }
            return;
        }
        auto *tex = static_cast<Resource *>(tex_raw);
        auto *buf = static_cast<Resource *>(buf_raw);
        if (tex->kind() == Resource::kTexture && buf->kind() == Resource::kBuffer) {
            const D3D12_RESOURCE_DESC td = tex->GetDesc();
            const D3D12_SUBRESOURCE_FOOTPRINT &fp = buf_loc->PlacedFootprint.Footprint;
            if (td.DepthOrArraySize == 1 && fp.Depth <= 1 && fp.Width == td.Width &&
                fp.Height == td.Height && fp.Format == td.Format) {
                if (tex_loc == p_dst) {
                    dxd_cmdlist_copy_buffer_to_texture(list_, buf->native(), 0, tex->native());
                } else {
                    dxd_cmdlist_copy_texture_to_buffer(list_, tex->native(), buf->native(), 0);
                }
            }
        }
        tex_raw->Release();
        buf_raw->Release();
    }

    /* Whole-resource copy: buffer -> buffer (full Width) or texture ->
     * texture (same descs). Mixed kinds and mismatched texture descs are
     * ignored (D3D12 rejects them at debug time; record-time discipline
     * here). Usage/range validation happens at submit time. */
    void STDMETHODCALLTYPE CopyResource(ID3D12Resource *p_dst_resource,
                                       ID3D12Resource *p_src_resource) override
    {
        if (p_dst_resource == nullptr || p_src_resource == nullptr) {
            return;
        }
        ID3D12Resource *dst_raw = nullptr;
        ID3D12Resource *src_raw = nullptr;
        if (FAILED(p_dst_resource->QueryInterface(&IID_ID3D12Resource,
                                                  reinterpret_cast<void **>(&dst_raw))) ||
            FAILED(p_src_resource->QueryInterface(&IID_ID3D12Resource,
                                                  reinterpret_cast<void **>(&src_raw)))) {
            if (dst_raw != nullptr) {
                dst_raw->Release();
            }
            if (src_raw != nullptr) {
                src_raw->Release();
            }
            return;
        }
        auto *dst = static_cast<Resource *>(dst_raw);
        auto *src = static_cast<Resource *>(src_raw);
        if (dst->kind() == Resource::kBuffer && src->kind() == Resource::kBuffer) {
            const uint64_t size = dst->GetDesc().Width;
            if (size != 0 && src->GetDesc().Width == size) {
                dxd_cmdlist_copy_buffer(list_, dst->native(), 0, src->native(), 0,
                                        static_cast<size_t>(size));
            }
        } else if (dst->kind() == Resource::kTexture && src->kind() == Resource::kTexture) {
            const D3D12_RESOURCE_DESC dd = dst->GetDesc();
            const D3D12_RESOURCE_DESC sd = src->GetDesc();
            if (dd.Width == sd.Width && dd.Height == sd.Height && dd.Format == sd.Format) {
                dxd_cmdlist_copy_texture_to_texture(list_, dst->native(), src->native());
            }
        }
        dst_raw->Release();
        src_raw->Release();
    }

    /* The mock executes recorded commands in order, so any barrier request
     * maps onto the dxd full barrier; individual transition semantics are
     * ordering no-ops here. */
    void STDMETHODCALLTYPE ResourceBarrier(UINT NumBarriers,
                                          const D3D12_RESOURCE_BARRIER *p_barriers) override
    {
        if (NumBarriers == 0 || p_barriers == nullptr) {
            return;
        }
        dxd_cmdlist_barrier_all(list_);
    }

protected:
    dxd_device *device_;
    dxd_command_list *list_;
    bool closed_ = false;
    ID3D12PipelineState *pso_ref_ = nullptr;
    ID3D12RootSignature *graphics_rs_ref_ = nullptr;
    std::vector<uint64_t> owned_sets_;
    std::vector<D3D12_VIEWPORT> viewports_;
    std::vector<D3D12_RECT> scissor_rects_;
    static const IID kQis[];
    DXD_STUBS_ID3D12GraphicsCommandList
};

/* ---- CommandAllocator (no dxd object; Reset is a no-op on the mock) ---- */

class Allocator final : public ID3D12CommandAllocator {
public:
    explicit Allocator(dxd_device *device) : device_(device) {}
    DXD_COM_TRIO(kQis, 2)
    HRESULT STDMETHODCALLTYPE Reset() override { return S_OK; }
    /* The full ID3D12CommandAllocator surface is tiny; the generated stubs
     * cover the rest of the chain. */
    DXD_STUBS_ID3D12CommandAllocator
protected:
    dxd_device *device_;
    static const IID kQis[];
};

/* ---- Fence ---- */

class Fence final : public ID3D12Fence {
public:
    Fence(dxd_device *device, uint64_t initial) : device_(device)
    {
        dxd_fence_create(device, initial, &handle_);
    }
    ~Fence() { dxd_fence_destroy(handle_); }

    DXD_COM_TRIO(kQis, 2)

public:
    /* Frontend helper (not part of ID3D12Fence): blocking wait on the queue
     * timeline. Real frontends drive SetEventOnCompletion + an OS event. */
    HRESULT WaitUntilCompleted() { return hresult_from_dxd(dxd_fence_wait(device_, handle_)); }

    dxd_fence *native() const { return handle_; }

    UINT64 STDMETHODCALLTYPE GetCompletedValue() override
    {
        uint64_t value = 0;
        dxd_fence_get_value(device_, handle_, &value);
        return value;
    }

    /* The mock has no OS events: SetEventOnCompletion acknowledges and the
     * frontend polls GetCompletedValue (or calls WaitUntilCompleted below). */
    HRESULT STDMETHODCALLTYPE SetEventOnCompletion(UINT64, HANDLE) override { return S_OK; }

    HRESULT STDMETHODCALLTYPE Signal(UINT64 value) override
    {
        return hresult_from_dxd(dxd_fence_bind(device_, handle_, value));
    }

protected:
    dxd_device *device_;
    dxd_fence *handle_ = nullptr;
    static const IID kQis[];
    DXD_STUBS_ID3D12Fence
};

/* ---- CommandQueue ---- */

class CommandQueue final : public ID3D12CommandQueue {
public:
    explicit CommandQueue(dxd_device *device) : device_(device) {}
    DXD_COM_TRIO(kQis, 2)

public:
    uint64_t last_value() const { return last_value_; }
    HRESULT last_hresult() const { return last_hr_; }

protected:
    dxd_device *device_;
    uint64_t last_value_ = 0;
    HRESULT last_hr_ = S_OK;

    /* D3D12's ExecuteCommandLists is void (failures surface through
     * GetDeviceRemovedReason on real runtimes); the mock records the outcome
     * in last_hr_ so tests can observe it. */
    void STDMETHODCALLTYPE ExecuteCommandLists(UINT num_commands,
                                               ID3D12CommandList *const *pp_command_lists)
        override
    {
        last_hr_ = S_OK;
        if (pp_command_lists == nullptr && num_commands != 0) {
            last_hr_ = E_POINTER;
            return;
        }
        for (UINT i = 0; i < num_commands; ++i) {
            if (pp_command_lists[i] == nullptr) {
                last_hr_ = E_INVALIDARG;
                return;
            }
            ID3D12GraphicsCommandList *graphics = nullptr;
            const HRESULT hr = pp_command_lists[i]
                                   ->QueryInterface(&IID_ID3D12GraphicsCommandList,
                                                    reinterpret_cast<void **>(&graphics));
            if (FAILED(hr)) {
                last_hr_ = hr;
                return;
            }
            auto *impl = static_cast<CommandList *>(graphics);
            uint64_t value = 0;
            const int32_t rc = dxd_device_submit(device_, impl->native(), &value);
            graphics->Release();
            if (rc != DXD_OK) {
                last_hr_ = hresult_from_dxd(rc);
                return;
            }
            last_value_ = value;
        }
    }

    /* Binds `value` to the fence without submitting (the fence completes when
     * the queue timeline reaches it). Frontends signal the most recent
     * submission's value. */
    HRESULT STDMETHODCALLTYPE Signal(ID3D12Fence *pFence, UINT64 value) override
    {
        if (pFence == nullptr) {
            return E_INVALIDARG;
        }
        ID3D12Fence *native = nullptr;
        const HRESULT hr = pFence->QueryInterface(&IID_ID3D12Fence,
                                                  reinterpret_cast<void **>(&native));
        if (FAILED(hr)) {
            return hr;
        }
        auto *fence = static_cast<Fence *>(native);
        const HRESULT rc = hresult_from_dxd(dxd_fence_bind(device_, fence->native(), value));
        native->Release();
        return rc;
    }

    HRESULT STDMETHODCALLTYPE Wait(ID3D12Fence *pFence, UINT64 value) override
    {
        (void)pFence;
        return hresult_from_dxd(dxd_device_queue_wait(device_, value));
    }

    static const IID kQis[];
    DXD_STUBS_ID3D12CommandQueue
};

/* ---- Device (owns the dxd_device) ---- */

class Device final : public ID3D12Device {
public:
    explicit Device(dxd_device *device) : device_(device) {}
    ~Device()
    {
        if (device_ != nullptr) {
            dxd_device_destroy(device_);
            device_ = nullptr;
        }
    }

    DXD_COM_TRIO(kQis, 2)

public:
    dxd_device *native() const { return device_; }

protected:
    dxd_device *device_;
    uint64_t next_heap_handle_base_ = 0x100000; /* 1 MiB-aligned handle space */

    HRESULT STDMETHODCALLTYPE CreateCommandQueue(const D3D12_COMMAND_QUEUE_DESC *,
                                                REFIID riid, void **pp_queue) override
    {
        if (pp_queue == nullptr) {
            return E_POINTER;
        }
        auto *queue = new (std::nothrow) CommandQueue(device_);
        if (queue == nullptr) {
            return E_OUTOFMEMORY;
        }
        return create_and_query(queue, riid, pp_queue);
    }

    HRESULT STDMETHODCALLTYPE CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE, REFIID riid,
                                                    void **pp_allocator) override
    {
        if (pp_allocator == nullptr) {
            return E_POINTER;
        }
        auto *allocator = new (std::nothrow) Allocator(device_);
        if (allocator == nullptr) {
            return E_OUTOFMEMORY;
        }
        return create_and_query(allocator, riid, pp_allocator);
    }

    HRESULT STDMETHODCALLTYPE CreateCommandList(UINT, D3D12_COMMAND_LIST_TYPE,
                                               ID3D12CommandAllocator *,
                                               ID3D12PipelineState *, REFIID riid,
                                               void **pp_list) override
    {
        if (pp_list == nullptr) {
            return E_POINTER;
        }
        dxd_command_list *list = nullptr;
        const int32_t rc = dxd_cmdlist_create(&list);
        if (rc != DXD_OK) {
            return hresult_from_dxd(rc);
        }
        auto *impl = new (std::nothrow) CommandList(device_, list);
        if (impl == nullptr) {
            dxd_cmdlist_destroy(list);
            return E_OUTOFMEMORY;
        }
        return create_and_query(impl, riid, pp_list);
    }

    /* Stage bytecode -> dxd shader handle. DXBC containers are detected by
     * their fourcc; everything else is submitted as DXIL (SM6+). */
    int32_t create_stage_shader(const void *bytecode, SIZE_T length, int32_t stage,
                                uint64_t *out_shader)
    {
        if (bytecode == nullptr || length == 0) {
            return DXD_ERR_INVALID_ARGUMENT;
        }
        int32_t source_kind = DXD_SHADER_DXIL;
        if (length >= 4 && std::memcmp(bytecode, "DXBC", 4) == 0) {
            source_kind = DXD_SHADER_DXBC;
        }
        return dxd_device_create_shader(device_, stage, source_kind, bytecode,
                                        static_cast<size_t>(length), out_shader);
    }

    HRESULT STDMETHODCALLTYPE CreateComputePipelineState(
        const D3D12_COMPUTE_PIPELINE_STATE_DESC *p_desc, REFIID riid,
        void **pp_pipeline_state) override
    {
        if (p_desc == nullptr || pp_pipeline_state == nullptr) {
            return E_POINTER;
        }
        uint64_t shader = 0, layout = 0, pipeline = 0;
        int32_t rc = create_stage_shader(p_desc->CS.pShaderBytecode, p_desc->CS.BytecodeLength,
                                         DXD_STAGE_COMPUTE, &shader);
        if (rc != DXD_OK) {
            return hresult_from_dxd(rc);
        }

        /* With a root signature the pipeline uses the RS's combined layout
         * (RS-owned; the PSO only holds the reference). Without one, an
         * empty layout is created and owned by the PSO. */
        bool owns_layout = true;
        ID3D12RootSignature *rs = p_desc->pRootSignature;
        if (rs != nullptr) {
            ID3D12RootSignature *typed = nullptr;
            if (FAILED(rs->QueryInterface(&IID_ID3D12RootSignature,
                                          reinterpret_cast<void **>(&typed)))) {
                dxd_device_destroy_shader(device_, shader);
                return E_INVALIDARG;
            }
            auto *rs_impl = static_cast<RootSignature *>(typed);
            layout = rs_impl->combined_layout();
            typed->Release();
            owns_layout = false;
        } else {
            rc = dxd_device_create_descriptor_set_layout(device_, nullptr, 0, &layout);
            if (rc != DXD_OK) {
                dxd_device_destroy_shader(device_, shader);
                return hresult_from_dxd(rc);
            }
        }

        rc = dxd_device_create_compute_pipeline(device_, layout, shader, &pipeline);
        if (rc != DXD_OK) {
            if (owns_layout) {
                dxd_device_destroy_descriptor_set_layout(device_, layout);
            }
            dxd_device_destroy_shader(device_, shader);
            return hresult_from_dxd(rc);
        }
        auto *pso = new (std::nothrow)
            PipelineState(device_, layout, shader, 0, pipeline, owns_layout, rs);
        if (pso == nullptr) {
            dxd_device_destroy_pipeline(device_, pipeline);
            if (owns_layout) {
                dxd_device_destroy_descriptor_set_layout(device_, layout);
            }
            dxd_device_destroy_shader(device_, shader);
            return E_OUTOFMEMORY;
        }
        return create_and_query(pso, riid, pp_pipeline_state);
    }

    /* F1e/F1f graphics PSO: vertex + optional pixel shader (empty pixel
     * bytecode = vertex-only pipeline), root signature resolution mirrors
     * compute, and the full D3D12 output/input/fixed-function state is
     * mapped into the ABI v3.4 description and validated by the core. */
    HRESULT STDMETHODCALLTYPE CreateGraphicsPipelineState(
        const D3D12_GRAPHICS_PIPELINE_STATE_DESC *p_desc, REFIID riid,
        void **pp_pipeline_state) override
    {
        if (p_desc == nullptr || pp_pipeline_state == nullptr) {
            return E_POINTER;
        }
        uint64_t vs = 0, ps = 0, layout = 0, pipeline = 0;
        int32_t rc = create_stage_shader(p_desc->VS.pShaderBytecode, p_desc->VS.BytecodeLength,
                                         DXD_STAGE_VERTEX, &vs);
        if (rc != DXD_OK) {
            return hresult_from_dxd(rc);
        }
        if (p_desc->PS.pShaderBytecode != nullptr && p_desc->PS.BytecodeLength != 0) {
            rc = create_stage_shader(p_desc->PS.pShaderBytecode, p_desc->PS.BytecodeLength,
                                     DXD_STAGE_PIXEL, &ps);
            if (rc != DXD_OK) {
                dxd_device_destroy_shader(device_, vs);
                return hresult_from_dxd(rc);
            }
        }

        bool owns_layout = true;
        ID3D12RootSignature *rs = p_desc->pRootSignature;
        if (rs != nullptr) {
            ID3D12RootSignature *typed = nullptr;
            if (FAILED(rs->QueryInterface(&IID_ID3D12RootSignature,
                                          reinterpret_cast<void **>(&typed)))) {
                dxd_device_destroy_shader(device_, vs);
                if (ps != 0) {
                    dxd_device_destroy_shader(device_, ps);
                }
                return E_INVALIDARG;
            }
            auto *rs_impl = static_cast<RootSignature *>(typed);
            layout = rs_impl->combined_layout();
            typed->Release();
            owns_layout = false;
        } else {
            rc = dxd_device_create_descriptor_set_layout(device_, nullptr, 0, &layout);
            if (rc != DXD_OK) {
                dxd_device_destroy_shader(device_, vs);
                if (ps != 0) {
                    dxd_device_destroy_shader(device_, ps);
                }
                return hresult_from_dxd(rc);
            }
        }

        auto cleanup = [&]() {
            if (owns_layout) {
                dxd_device_destroy_descriptor_set_layout(device_, layout);
            }
            dxd_device_destroy_shader(device_, vs);
            if (ps != 0) {
                dxd_device_destroy_shader(device_, ps);
            }
        };

        dxd_graphics_pipeline_desc desc{};
        desc.layout = layout;
        desc.vertex_shader = vs;
        desc.pixel_shader = ps;
        if (!dxd_topology_type_from_d3d(p_desc->PrimitiveTopologyType, desc.topology_type) ||
            !dxd_fill_mode_from_d3d(p_desc->RasterizerState.FillMode, desc.fill_mode) ||
            !dxd_cull_mode_from_d3d(p_desc->RasterizerState.CullMode, desc.cull_mode)) {
            cleanup();
            return E_INVALIDARG;
        }
        desc.sample_count = p_desc->SampleDesc.Count ? p_desc->SampleDesc.Count : 1;
        desc.front_ccw = p_desc->RasterizerState.FrontCounterClockwise ? 1u : 0u;
        desc.depth_clip = p_desc->RasterizerState.DepthClipEnable ? 1u : 0u;
        desc.alpha_to_coverage = p_desc->BlendState.AlphaToCoverageEnable ? 1u : 0u;
        if (p_desc->NumRenderTargets > DXD_MAX_RENDER_TARGETS) {
            cleanup();
            return E_INVALIDARG;
        }
        desc.num_render_targets = p_desc->NumRenderTargets;
        for (UINT i = 0; i < p_desc->NumRenderTargets; ++i) {
            int32_t format = 0;
            if (!dxd_pipeline_format_from_dxgi(p_desc->RTVFormats[i], format)) {
                cleanup();
                return E_INVALIDARG;
            }
            desc.render_target_formats[i] = format;
            const UINT write_mask = p_desc->BlendState.RenderTarget[i].RenderTargetWriteMask;
            if (write_mask > 0xFu) {
                cleanup();
                return E_INVALIDARG;
            }
            desc.render_target_write_mask[i] = write_mask;
            if (p_desc->BlendState.RenderTarget[i].BlendEnable) {
                desc.blend_enable_mask |= 1u << i;
            }
        }
        desc.depth_format = -1;
        if (p_desc->DSVFormat != DXGI_FORMAT_UNKNOWN) {
            int32_t format = 0;
            if (!dxd_pipeline_format_from_dxgi(p_desc->DSVFormat, format) ||
                format != DXD_FORMAT_D32_FLOAT) {
                cleanup();
                return E_INVALIDARG;
            }
            desc.depth_format = format;
        }
        desc.depth_enable = p_desc->DepthStencilState.DepthEnable ? 1u : 0u;
        desc.depth_write = p_desc->DepthStencilState.DepthWriteMask == D3D12_DEPTH_WRITE_MASK_ALL
                               ? 1u
                               : 0u;
        int32_t depth_compare = DXD_COMPARE_LESS;
        if (desc.depth_enable &&
            !dxd_compare_op_from_d3d(p_desc->DepthStencilState.DepthFunc, depth_compare)) {
            cleanup();
            return E_INVALIDARG;
        }
        desc.depth_compare = depth_compare;
        if (p_desc->InputLayout.NumElements > DXD_MAX_VERTEX_INPUT_ELEMENTS) {
            cleanup();
            return E_INVALIDARG;
        }
        desc.num_input_elements = p_desc->InputLayout.NumElements;
        for (UINT i = 0; i < p_desc->InputLayout.NumElements; ++i) {
            const D3D12_INPUT_ELEMENT_DESC &element = p_desc->InputLayout.pInputElementDescs[i];
            int32_t format = 0;
            if (element.Format == DXGI_FORMAT_UNKNOWN ||
                !dxd_vertex_format_from_dxgi(element.Format, format)) {
                cleanup();
                return E_INVALIDARG;
            }
            int32_t classification = DXD_INPUT_PER_VERTEX;
            if (element.InputSlotClass == D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA) {
                classification = DXD_INPUT_PER_INSTANCE;
            } else if (element.InputSlotClass != D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA) {
                cleanup();
                return E_INVALIDARG;
            }
            desc.input_elements[i].slot = element.InputSlot;
            desc.input_elements[i].offset = element.AlignedByteOffset;
            desc.input_elements[i].format = format;
            desc.input_elements[i].classification = classification;
            desc.input_elements[i].instance_step_rate = element.InstanceDataStepRate;
        }

        rc = dxd_device_create_graphics_pipeline2(device_, &desc, &pipeline);
        if (rc != DXD_OK) {
            cleanup();
            return hresult_from_dxd(rc);
        }
        auto *pso = new (std::nothrow)
            PipelineState(device_, layout, vs, ps, pipeline, owns_layout, rs);
        if (pso == nullptr) {
            dxd_device_destroy_pipeline(device_, pipeline);
            cleanup();
            return E_OUTOFMEMORY;
        }
        return create_and_query(pso, riid, pp_pipeline_state);
    }

    /* F1e views: heap entries carry resource handle + binding kind (the mock
     * has no format metadata). RTV/DSV resolve like SRV/UAV descriptors. */
    void STDMETHODCALLTYPE CreateRenderTargetView(
        ID3D12Resource *p_resource, const D3D12_RENDER_TARGET_VIEW_DESC *,
        D3D12_CPU_DESCRIPTOR_HANDLE dest) override
    {
        write_heap_descriptor(dest, p_resource, /*unordered_access=*/false);
    }

    void STDMETHODCALLTYPE CreateDepthStencilView(
        ID3D12Resource *p_resource, const D3D12_DEPTH_STENCIL_VIEW_DESC *,
        D3D12_CPU_DESCRIPTOR_HANDLE dest) override
    {
        write_heap_descriptor(dest, p_resource, /*unordered_access=*/false);
    }

    /* Mock descriptor writes: resolve the destination handle through the
     * heap registry and store the resource (+ binding kind). View
     * descriptions are ignored for now, and SRV/UAV share one entry kind
     * (the dxd ABI distinguishes buffer vs texture only). */
    void write_heap_descriptor(D3D12_CPU_DESCRIPTOR_HANDLE dest, ID3D12Resource *resource,
                               bool unordered_access)
    {
        (void)unordered_access;
        if (resource == nullptr) {
            return;
        }
        ID3D12Resource *native = nullptr;
        if (FAILED(resource->QueryInterface(&IID_ID3D12Resource,
                                            reinterpret_cast<void **>(&native)))) {
            return;
        }
        auto *res = static_cast<Resource *>(native);
        const uint64_t base = dest.ptr & ~static_cast<uint64_t>(0xFFFFFu);
        auto &registry = descriptor_heap_registry();
        auto it = registry.find(base);
        if (it == registry.end() || it->second == nullptr) {
            native->Release();
            return;
        }
        DescriptorHeap *heap = it->second;
        const uint64_t incr = heap->increment();
        if (incr == 0 || (dest.ptr - base) % incr != 0) {
            native->Release();
            return;
        }
        const uint32_t index = static_cast<uint32_t>((dest.ptr - base) / incr);
        const int32_t kind =
            res->kind() == Resource::kTexture ? DXD_BINDING_TEXTURE : DXD_BINDING_BUFFER;
        heap->write_entry(index, res->native(), kind);
        native->Release();
    }

    void STDMETHODCALLTYPE CreateShaderResourceView(ID3D12Resource *p_resource,
                                                    const D3D12_SHADER_RESOURCE_VIEW_DESC *,
                                                    D3D12_CPU_DESCRIPTOR_HANDLE dest) override
    {
        write_heap_descriptor(dest, p_resource, /*unordered_access=*/false);
    }

    void STDMETHODCALLTYPE CreateUnorderedAccessView(ID3D12Resource *p_resource,
                                                     ID3D12Resource *,
                                                     const D3D12_UNORDERED_ACCESS_VIEW_DESC *,
                                                     D3D12_CPU_DESCRIPTOR_HANDLE dest) override
    {
        write_heap_descriptor(dest, p_resource, /*unordered_access=*/true);
    }

    /* Mock root-signature blob format — see RootSignature for the layout.
     * The real D3D12SerializeRootSignature parser is future work. */
    HRESULT STDMETHODCALLTYPE CreateRootSignature(UINT, const void *p_blob_with_root_signature,
                                                  SIZE_T blob_length_in_bytes, REFIID riid,
                                                  void **pp_root_signature) override
    {
        if (p_blob_with_root_signature == nullptr || pp_root_signature == nullptr) {
            return E_POINTER;
        }
        RootSignature *rs = RootSignature::create(device_, p_blob_with_root_signature,
                                                  blob_length_in_bytes);
        if (rs == nullptr) {
            return hresult_from_dxd(DXD_ERR_INVALID_ARGUMENT);
        }
        return create_and_query(rs, riid, pp_root_signature);
    }

    /* Mock handle space: each heap gets its own opaque base, spaced 1 MiB
     * apart; entries live at base + index * increment. */
    HRESULT STDMETHODCALLTYPE CreateDescriptorHeap(const D3D12_DESCRIPTOR_HEAP_DESC *p_desc,
                                                   REFIID riid, void **pp_heap) override
    {
        if (p_desc == nullptr || pp_heap == nullptr) {
            return E_POINTER;
        }
        if (p_desc->NumDescriptors == 0) {
            return hresult_from_dxd(DXD_ERR_INVALID_ARGUMENT);
        }
        const uint64_t base = next_heap_handle_base_;
        next_heap_handle_base_ += 0x100000;
        auto *heap = new (std::nothrow) DescriptorHeap(device_, *p_desc, base);
        if (heap == nullptr) {
            return E_OUTOFMEMORY;
        }
        return create_and_query(heap, riid, pp_heap);
    }

    UINT STDMETHODCALLTYPE GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE type) override
    {
        return descriptor_increment(type);
    }

    /* F1a resource creation. Mock semantics: heap properties/flags, initial
     * state, clear value and (for placed/reserved) the heap placement are
     * all ignored — the dxd backend owns a single allocation per resource.
     * Buffers get every usage flag; textures map the three formats the dxd
     * ABI knows and reject the rest with E_NOTIMPL. */
    HRESULT create_resource(const D3D12_RESOURCE_DESC *p_desc, REFIID riid, void **ppv)
    {
        if (p_desc == nullptr || ppv == nullptr) {
            return E_POINTER;
        }
        if (p_desc->Dimension == D3D12_RESOURCE_DIMENSION_BUFFER) {
            if (p_desc->Width == 0) {
                return hresult_from_dxd(DXD_ERR_INVALID_ARGUMENT);
            }
            const uint32_t usage = DXD_BUFFER_USAGE_COPY_SRC | DXD_BUFFER_USAGE_COPY_DST |
                                   DXD_BUFFER_USAGE_SHADER_READ | DXD_BUFFER_USAGE_SHADER_WRITE |
                                   DXD_BUFFER_USAGE_HOST_VISIBLE;
            uint64_t handle = 0;
            const int32_t rc = dxd_device_create_buffer(device_, p_desc->Width, usage, &handle);
            if (rc != DXD_OK) {
                return hresult_from_dxd(rc);
            }
            auto *res = new (std::nothrow)
                Resource(device_, Resource::kBuffer, handle, *p_desc);
            if (res == nullptr) {
                dxd_device_destroy_buffer(device_, handle);
                return E_OUTOFMEMORY;
            }
            return create_and_query(res, riid, ppv);
        }

        int32_t format;
        switch (p_desc->Format) {
        case DXGI_FORMAT_R8G8B8A8_UNORM:
            format = DXD_FORMAT_R8G8B8A8_UNORM;
            break;
        case DXGI_FORMAT_R32G32B32A32_FLOAT:
            format = DXD_FORMAT_R32G32B32A32_FLOAT;
            break;
        case DXGI_FORMAT_D32_FLOAT:
            format = DXD_FORMAT_D32_FLOAT;
            break;
        default:
            return hresult_from_dxd(DXD_ERR_UNSUPPORTED);
        }
        const uint32_t usage = DXD_TEXTURE_USAGE_COPY_SRC | DXD_TEXTURE_USAGE_COPY_DST |
                               DXD_TEXTURE_USAGE_SHADER_READ | DXD_TEXTURE_USAGE_RENDER_TARGET;
        uint64_t handle = 0;
        const int32_t rc = dxd_device_create_texture(
            device_, p_desc->Width, p_desc->Height ? p_desc->Height : 1, format, usage, &handle);
        if (rc != DXD_OK) {
            return hresult_from_dxd(rc);
        }
        auto *res = new (std::nothrow)
            Resource(device_, Resource::kTexture, handle, *p_desc);
        if (res == nullptr) {
            dxd_device_destroy_texture(device_, handle);
            return E_OUTOFMEMORY;
        }
        return create_and_query(res, riid, ppv);
    }

    HRESULT STDMETHODCALLTYPE CreateCommittedResource(const D3D12_HEAP_PROPERTIES *,
                                                      D3D12_HEAP_FLAGS,
                                                      const D3D12_RESOURCE_DESC *p_desc,
                                                      D3D12_RESOURCE_STATES,
                                                      const D3D12_CLEAR_VALUE *, REFIID riid,
                                                      void **ppv_resource) override
    {
        return create_resource(p_desc, riid, ppv_resource);
    }

    HRESULT STDMETHODCALLTYPE CreatePlacedResource(ID3D12Heap *, UINT64,
                                                   const D3D12_RESOURCE_DESC *p_desc,
                                                   D3D12_RESOURCE_STATES,
                                                   const D3D12_CLEAR_VALUE *, REFIID riid,
                                                   void **ppv_resource) override
    {
        return create_resource(p_desc, riid, ppv_resource); /* placement ignored (mock) */
    }

    HRESULT STDMETHODCALLTYPE CreateReservedResource(const D3D12_RESOURCE_DESC *p_desc,
                                                     D3D12_RESOURCE_STATES,
                                                     const D3D12_CLEAR_VALUE *, REFIID riid,
                                                     void **ppv_resource) override
    {
        return create_resource(p_desc, riid, ppv_resource); /* reservation ignored (mock) */
    }

    HRESULT STDMETHODCALLTYPE CreateFence(UINT64 initial_value, D3D12_FENCE_FLAGS, REFIID riid,
                                         void **pp_fence) override
    {
        if (pp_fence == nullptr) {
            return E_POINTER;
        }
        auto *fence = new (std::nothrow) Fence(device_, initial_value);
        if (fence == nullptr) {
            return E_OUTOFMEMORY;
        }
        return create_and_query(fence, riid, pp_fence);
    }

    HRESULT STDMETHODCALLTYPE GetDeviceRemovedReason() override { return S_OK; }

    static const IID kQis[];
    DXD_STUBS_ID3D12Device
};

} // namespace com
} // namespace fe
} // namespace dxd