/* dxdirect D3D12 frontend — COM support translation unit.
 *
 * The one TU that defines INITGUID: the vendored headers' DEFINE_GUID calls
 * become real definitions here (extern declarations everywhere else, see
 * frontend/shim/winshim.h). Also defines the QI tables referenced by the COM
 * classes in dxd_fe/d3d12_com.h. */

#define INITGUID 1

#include <dxd_fe/d3d12_com.h>

namespace dxd {
namespace fe {
namespace com {

const IID RootSignature::kQis[] = {IID_IUnknown, IID_ID3D12RootSignature,
                                   IID_ID3D12DeviceChild, IID_ID3D12Object};

const IID DescriptorHeap::kQis[] = {IID_IUnknown, IID_ID3D12DescriptorHeap,
                                    IID_ID3D12Pageable, IID_ID3D12DeviceChild,
                                    IID_ID3D12Object};

const IID Resource::kQis[] = {IID_IUnknown, IID_ID3D12Resource, IID_ID3D12Pageable,
                              IID_ID3D12DeviceChild, IID_ID3D12Object};

const IID PipelineState::kQis[] = {IID_IUnknown, IID_ID3D12PipelineState};

const IID CommandList::kQis[] = {IID_IUnknown, IID_ID3D12GraphicsCommandList,
                                 IID_ID3D12CommandList};

const IID Allocator::kQis[] = {IID_IUnknown, IID_ID3D12CommandAllocator};

const IID Fence::kQis[] = {IID_IUnknown, IID_ID3D12Fence};

const IID CommandQueue::kQis[] = {IID_IUnknown, IID_ID3D12CommandQueue};

const IID Device::kQis[] = {IID_IUnknown, IID_ID3D12Device};

} // namespace com
} // namespace fe
} // namespace dxd