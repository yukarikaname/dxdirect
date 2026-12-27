//! Backend contract for dxdirect.

use crate::command::Command;
use crate::{Error, Result};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct BufferId(pub u64);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ShaderId(pub u64);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct PipelineId(pub u64);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct FenceId(pub u64);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct TextureId(pub u64);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct DescriptorSetLayoutId(pub u64);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct DescriptorSetId(pub u64);

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BackendKind {
    Agx,
    NvidiaRm,
    AmdDrm,
    IntelDrm,
    Mock,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct BufferUsage {
    pub copy_src: bool,
    pub copy_dst: bool,
    pub shader_read: bool,
    pub shader_write: bool,
    pub host_visible: bool,
}

impl BufferUsage {
    /// Device-local storage read and written by shaders.
    pub const fn storage() -> Self {
        Self {
            copy_src: true,
            copy_dst: true,
            shader_read: true,
            shader_write: true,
            host_visible: false,
        }
    }

    /// Host-visible readback or upload buffer.
    pub const fn host() -> Self {
        Self {
            copy_src: true,
            copy_dst: true,
            shader_read: false,
            shader_write: false,
            host_visible: true,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BufferDesc {
    pub size: u64,
    pub usage: BufferUsage,
}

impl BufferDesc {
    pub fn new(size: u64, usage: BufferUsage) -> Result<Self> {
        if size == 0 {
            return Err(Error::InvalidArgument("buffer size must be non-zero"));
        }
        Ok(Self { size, usage })
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TextureFormat {
    R8G8B8A8Unorm,
    R32G32B32A32Float,
    D32Float,
}

impl TextureFormat {
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::R8G8B8A8Unorm => 4,
            Self::R32G32B32A32Float => 16,
            Self::D32Float => 4,
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct TextureUsage {
    pub copy_src: bool,
    pub copy_dst: bool,
    pub shader_read: bool,
    pub shader_write: bool,
    pub render_target: bool,
}

impl TextureUsage {
    /// Color attachment: sampled by shaders and writable as a render target.
    pub const fn color() -> Self {
        Self {
            copy_src: true,
            copy_dst: true,
            shader_read: true,
            shader_write: false,
            render_target: true,
        }
    }

    /// Device-local storage texture read and written by shaders.
    pub const fn storage() -> Self {
        Self {
            copy_src: true,
            copy_dst: true,
            shader_read: true,
            shader_write: true,
            render_target: false,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TextureDesc {
    pub width: u32,
    pub height: u32,
    pub format: TextureFormat,
    pub usage: TextureUsage,
}

impl TextureDesc {
    pub fn new(
        width: u32,
        height: u32,
        format: TextureFormat,
        usage: TextureUsage,
    ) -> Result<Self> {
        if width == 0 || height == 0 {
            return Err(Error::InvalidArgument(
                "texture dimensions must be non-zero",
            ));
        }
        Ok(Self {
            width,
            height,
            format,
            usage,
        })
    }

    /// Size of one tightly packed mip level in bytes.
    pub const fn byte_size(&self) -> u64 {
        self.width as u64 * self.height as u64 * self.format.bytes_per_pixel() as u64
    }
}

/// What kind of resource a descriptor slot binds.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BindingKind {
    Buffer,
    Texture,
}

/// One slot of a descriptor set layout (a D3D12 descriptor table / root
/// descriptor range, or a Vulkan descriptor binding).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct DescriptorSlot {
    pub index: u32,
    pub kind: BindingKind,
}

/// The shape of a descriptor set: an ordered list of slots. Layouts are
/// immutable once created; sets are filled against a layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DescriptorSetLayout {
    pub slots: Vec<DescriptorSlot>,
}

impl DescriptorSetLayout {
    pub fn new(slots: Vec<DescriptorSlot>) -> Result<Self> {
        let mut sorted = slots.clone();
        sorted.sort_by_key(|slot| slot.index);
        for pair in sorted.windows(2) {
            if pair[0].index == pair[1].index {
                return Err(Error::InvalidArgument(
                    "duplicate descriptor slot index",
                ));
            }
        }
        Ok(Self { slots })
    }
}

/// One filled binding of a descriptor set.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DescriptorBinding {
    Buffer {
        slot: u32,
        buffer: BufferId,
    },
    Texture {
        slot: u32,
        texture: TextureId,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ShaderStage {
    Vertex,
    Hull,
    Domain,
    Geometry,
    Pixel,
    Compute,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ShaderSource<'a> {
    /// Direct3D bytecode, Shader Model 4/5.
    Dxbc(&'a [u8]),
    /// DirectX Intermediate Language, Shader Model 6.x.
    Dxil(&'a [u8]),
    /// SPIR-V, as submitted by Vulkan or translated from DXBC/DXIL.
    SpirV(&'a [u8]),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PipelineKind {
    Graphics {
        vertex: ShaderId,
        pixel: Option<ShaderId>,
    },
    Compute {
        shader: ShaderId,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PipelineDesc {
    pub kind: PipelineKind,
    /// Descriptor layout the pipeline's shader stages bind against. Every
    /// descriptor set bound while this pipeline is active must have been
    /// created with this layout.
    pub layout: DescriptorSetLayoutId,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FenceWait {
    pub fence: FenceId,
    pub value: u64,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FenceSignal {
    pub fence: FenceId,
    pub value: u64,
}

/// One queue submission: commands recorded on the CPU, optional wait on a
/// timeline value, and an optional fence signal that completes when the GPU is
/// done with the commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Submission<'a> {
    pub commands: &'a [Command],
    pub wait: Option<FenceWait>,
    pub signal: Option<FenceSignal>,
}

/// A physical or virtual GPU backend.
///
/// All methods take `&self`; backends synchronize internal state themselves.
/// `submit` returns once the submission is enqueued, not when it completes.
/// Completion is observed through `poll_fence` / `wait_fence`.
pub trait Backend: Send + Sync {
    fn kind(&self) -> BackendKind;

    fn create_buffer(&self, desc: &BufferDesc) -> Result<BufferId>;
    fn destroy_buffer(&self, id: BufferId) -> Result<()>;

    /// Host write of `data` at `offset` into a buffer. Backends without a host
    /// mapping path can reject this with `Unsupported`.
    fn write_buffer(&self, id: BufferId, offset: u64, data: &[u8]) -> Result<()>;

    /// Host read of `dst.len()` bytes starting at `offset` after the GPU work
    /// that wrote them is complete.
    fn read_buffer(&self, id: BufferId, offset: u64, dst: &mut [u8]) -> Result<()>;

    /// CPU mapping of `len` bytes at `offset` in a host-visible buffer (the
    /// `ID3D12Resource::Map` shape). The returned pointer stays valid until
    /// `unmap_buffer` on the same buffer or until the buffer is destroyed.
    /// Backends without a persistent host mapping reject with `Unsupported`;
    /// callers then fall back to write_buffer/read_buffer.
    fn map_buffer(&self, _id: BufferId, _offset: u64, _len: u64) -> Result<*mut u8> {
        Err(Error::Unsupported("buffer mapping"))
    }

    /// Releases a mapping taken from `map_buffer`. Default: no-op; backends
    /// that stage mappings invalidate the pointer here.
    fn unmap_buffer(&self, _id: BufferId) -> Result<()> {
        Ok(())
    }

    /// GPU virtual address of a buffer (the `ID3D12Resource::
    /// GetGPUVirtualAddress` shape). Real backends return the address in the
    /// device's GPU VA space; the mock synthesizes a deterministic nonzero
    /// address from the id.
    fn buffer_gpu_address(&self, _id: BufferId) -> Result<u64> {
        Err(Error::Unsupported("buffer GPU address"))
    }

    /// GPU virtual address of a texture (same contract as `buffer_gpu_address`).
    fn texture_gpu_address(&self, _id: TextureId) -> Result<u64> {
        Err(Error::Unsupported("texture GPU address"))
    }

    fn create_texture(&self, desc: &TextureDesc) -> Result<TextureId>;
    fn destroy_texture(&self, id: TextureId) -> Result<()>;

    fn create_shader(&self, stage: ShaderStage, source: ShaderSource<'_>) -> Result<ShaderId>;
    fn destroy_shader(&self, id: ShaderId) -> Result<()>;

    fn create_descriptor_set_layout(
        &self,
        layout: &DescriptorSetLayout,
    ) -> Result<DescriptorSetLayoutId>;
    fn destroy_descriptor_set_layout(&self, id: DescriptorSetLayoutId) -> Result<()>;

    /// Create a descriptor set from `layout` filled with `bindings`. Every
    /// binding slot must exist in the layout with a matching kind, and every
    /// referenced resource must exist.
    fn create_descriptor_set(
        &self,
        layout: DescriptorSetLayoutId,
        bindings: &[DescriptorBinding],
    ) -> Result<DescriptorSetId>;
    fn destroy_descriptor_set(&self, id: DescriptorSetId) -> Result<()>;

    fn create_pipeline(&self, desc: &PipelineDesc) -> Result<PipelineId>;
    fn destroy_pipeline(&self, id: PipelineId) -> Result<()>;

    fn create_fence(&self, initial: u64) -> Result<FenceId>;
    fn destroy_fence(&self, id: FenceId) -> Result<()>;

    fn submit(&self, submission: &Submission<'_>) -> Result<()>;

    /// Latest value signalled on the fence (not necessarily waited for).
    fn poll_fence(&self, fence: FenceId) -> Result<u64>;

    /// Block until `value` has been signalled on `fence` or the device is lost.
    fn wait_fence(&self, fence: FenceId, value: u64) -> Result<()>;
}
