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
    /// Qualcomm Adreno through the upstream MSM DRM render node
    /// (`/dev/dri/renderD*`, freedreno/Turnip kernel ABI).
    MsmDrm,
    /// Qualcomm Adreno through the Android KGSL device (`/dev/kgsl-3d0`).
    AdrenoKgsl,
    /// ARM Mali through the kbase device (`/dev/mali0`, CSF or JM).
    MaliKbase,
    /// PowerVR through the mainline `drm/imagination` render node.
    PowerVr,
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

/// Vertex attribute formats the graphics pipeline models. This is the
/// frontend-neutral subset of DXGI_FORMAT used by input layouts; backends
/// lower it to their own fetch descriptors.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VertexInputFormat {
    Float32x2,
    Float32x3,
    Float32x4,
    Uint32x1,
    Uint32x2,
    Uint32x3,
    Uint32x4,
    Sint32x1,
    Sint32x2,
    Sint32x3,
    Sint32x4,
    Unorm8x4,
    Snorm8x4,
    Unorm16x2,
    Unorm16x4,
    Float16x2,
    Float16x4,
}

impl VertexInputFormat {
    pub const fn byte_size(self) -> u32 {
        match self {
            Self::Float32x2
            | Self::Uint32x2
            | Self::Sint32x2
            | Self::Unorm16x2
            | Self::Float16x2 => 8,
            Self::Float32x3 | Self::Uint32x3 | Self::Sint32x3 => 12,
            Self::Float32x4
            | Self::Uint32x4
            | Self::Sint32x4
            | Self::Unorm8x4
            | Self::Snorm8x4
            | Self::Unorm16x4
            | Self::Float16x4 => 16,
            Self::Uint32x1 | Self::Sint32x1 => 4,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum InputClassification {
    PerVertex,
    PerInstance,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct VertexInputElement {
    pub slot: u32,
    pub offset: u32,
    pub format: VertexInputFormat,
    pub classification: InputClassification,
    /// Instance step rate for `PerInstance` elements (D3D12
    /// `InstanceDataStepRate`); must be 0 for per-vertex data.
    pub instance_step_rate: u32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PrimitiveTopologyType {
    Point,
    Line,
    Triangle,
    Patch,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FillMode {
    Wireframe,
    Solid,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CullMode {
    None,
    Front,
    Back,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CompareOp {
    Never,
    Less,
    Equal,
    LessEqual,
    Greater,
    NotEqual,
    GreaterEqual,
    Always,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct RasterizerState {
    pub fill_mode: FillMode,
    pub cull_mode: CullMode,
    pub front_ccw: bool,
    pub depth_clip: bool,
}

impl Default for RasterizerState {
    fn default() -> Self {
        Self {
            fill_mode: FillMode::Solid,
            cull_mode: CullMode::None,
            front_ccw: false,
            depth_clip: true,
        }
    }
}

/// Blend state subset carried for lowering. Per-target blend factors/ops and
/// logic ops are not modeled yet; the common color-write-mask path is.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BlendState {
    pub alpha_to_coverage: bool,
    /// Bit `i` selects blending for render target `i`.
    pub blend_enable_mask: u32,
    /// RGBA write masks (low 4 bits each) for up to 8 render targets.
    pub write_mask: [u8; 8],
}

impl Default for BlendState {
    fn default() -> Self {
        Self {
            alpha_to_coverage: false,
            blend_enable_mask: 0,
            write_mask: [0xF; 8],
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct DepthStencilState {
    pub depth_enable: bool,
    pub depth_write: bool,
    pub depth_compare: CompareOp,
}

impl Default for DepthStencilState {
    fn default() -> Self {
        Self {
            depth_enable: false,
            depth_write: false,
            depth_compare: CompareOp::Less,
        }
    }
}

/// The state a real graphics backend needs in addition to the shaders and
/// descriptor layout: output formats, input layout, topology and fixed-function
/// state. Compute pipelines leave this at `Default`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphicsPipelineState {
    pub topology_type: PrimitiveTopologyType,
    pub sample_count: u32,
    pub input_layout: Vec<VertexInputElement>,
    pub rasterizer: RasterizerState,
    pub blend: BlendState,
    pub depth_stencil: DepthStencilState,
    pub render_target_formats: Vec<TextureFormat>,
    pub depth_format: Option<TextureFormat>,
}

impl Default for GraphicsPipelineState {
    fn default() -> Self {
        Self {
            topology_type: PrimitiveTopologyType::Triangle,
            sample_count: 1,
            input_layout: Vec::new(),
            rasterizer: RasterizerState::default(),
            blend: BlendState::default(),
            depth_stencil: DepthStencilState::default(),
            render_target_formats: Vec::new(),
            depth_format: None,
        }
    }
}

impl GraphicsPipelineState {
    pub const MAX_RENDER_TARGETS: usize = 8;
    pub const MAX_VERTEX_ELEMENTS: usize = 32;

    /// Structural validation shared by `Device` and every backend.
    pub fn validate(&self) -> Result<()> {
        if !matches!(self.sample_count, 1 | 2 | 4 | 8 | 16) {
            return Err(Error::InvalidArgument(
                "sample count must be 1, 2, 4, 8, or 16",
            ));
        }
        if self.input_layout.len() > Self::MAX_VERTEX_ELEMENTS {
            return Err(Error::InvalidArgument("too many vertex input elements"));
        }
        for element in &self.input_layout {
            if element.slot > 31 {
                return Err(Error::InvalidArgument("vertex input slot out of range"));
            }
            match element.classification {
                InputClassification::PerVertex if element.instance_step_rate != 0 => {
                    return Err(Error::InvalidArgument(
                        "per-vertex input element must have zero instance step rate",
                    ));
                }
                InputClassification::PerInstance if element.instance_step_rate > 0xFFF => {
                    return Err(Error::InvalidArgument("instance step rate out of range"));
                }
                _ => {}
            }
        }
        if self.render_target_formats.len() > Self::MAX_RENDER_TARGETS {
            return Err(Error::InvalidArgument("too many render target formats"));
        }
        if self
            .render_target_formats
            .iter()
            .any(|f| *f == TextureFormat::D32Float)
        {
            return Err(Error::InvalidArgument(
                "color render target cannot use a depth format",
            ));
        }
        if matches!(self.depth_format, Some(f) if f != TextureFormat::D32Float) {
            return Err(Error::InvalidArgument(
                "depth attachment requires a depth texture format",
            ));
        }
        if self.depth_stencil.depth_enable && self.depth_format.is_none() {
            return Err(Error::InvalidArgument(
                "depth testing enabled without a depth format",
            ));
        }
        let target_bits = if self.render_target_formats.len() >= 32 {
            u32::MAX
        } else {
            (1u32 << self.render_target_formats.len()) - 1
        };
        if self.blend.blend_enable_mask & !target_bits != 0 {
            return Err(Error::InvalidArgument(
                "blend enable mask references a missing render target",
            ));
        }
        if self.blend.write_mask.iter().any(|m| m & !0xF != 0) {
            return Err(Error::InvalidArgument(
                "render target write mask exceeds RGBA bits",
            ));
        }
        Ok(())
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
                return Err(Error::InvalidArgument("duplicate descriptor slot index"));
            }
        }
        Ok(Self { slots })
    }
}

/// One filled binding of a descriptor set.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DescriptorBinding {
    Buffer { slot: u32, buffer: BufferId },
    Texture { slot: u32, texture: TextureId },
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

/// Full graphics pipeline description (ABI v3.4): the base pipeline plus the
/// fixed-function/output state a hardware graphics backend lowers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphicsPipelineDesc {
    pub base: PipelineDesc,
    pub state: GraphicsPipelineState,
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

    /// Create a graphics pipeline carrying the full lowering state. Backends
    /// that have not lowered the extra state yet fall back to the base
    /// pipeline; their `create_pipeline` still validates the shader stages.
    fn create_graphics_pipeline(&self, desc: &GraphicsPipelineDesc) -> Result<PipelineId> {
        self.create_pipeline(&desc.base)
    }

    fn destroy_pipeline(&self, id: PipelineId) -> Result<()>;

    fn create_fence(&self, initial: u64) -> Result<FenceId>;
    fn destroy_fence(&self, id: FenceId) -> Result<()>;

    fn submit(&self, submission: &Submission<'_>) -> Result<()>;

    /// Latest value signalled on the fence (not necessarily waited for).
    fn poll_fence(&self, fence: FenceId) -> Result<u64>;

    /// Block until `value` has been signalled on `fence` or the device is lost.
    fn wait_fence(&self, fence: FenceId, value: u64) -> Result<()>;
}
