//! Backend-neutral core for dxdirect.
//!
//! The core owns resource handles, validated command recording and fence
//! timelines. A [`Backend`] implements the actual GPU submission (for example
//! Apple AGX through IOKit or NVIDIA through RM/UVM). Frontends (the C++
//! Direct3D layer, the macOS Vulkan ICD) talk to this layer through the C ABI
//! added in a later milestone.
//!
//! This first cut intentionally contains no GPU code: it fixes the shapes used
//! by the mock-backed tests and will grow the C ABI and backend implementations
//! without changing the frontend-facing model.

pub mod backend;
pub mod command;
pub mod device;
pub mod mock;

pub use backend::{
    Backend, BackendKind, BindingKind, BlendState, BufferDesc, BufferId, BufferUsage, CompareOp,
    CullMode, DepthStencilState, DescriptorBinding, DescriptorSetId, DescriptorSetLayout,
    DescriptorSetLayoutId, DescriptorSlot, FenceId, FenceSignal, FenceWait, FillMode,
    GraphicsPipelineDesc, GraphicsPipelineState, InputClassification, PipelineDesc, PipelineId,
    PipelineKind, PrimitiveTopologyType, RasterizerState, ShaderId, ShaderSource, ShaderStage,
    Submission, TextureDesc, TextureFormat, TextureId, TextureUsage, VertexInputElement,
    VertexInputFormat,
};
pub use command::{
    Barrier, Command, CommandList, IndexFormat, ScissorRect, Viewport, render_target_clear_bytes,
};
pub use device::{Device, Fence, Queue};
pub use mock::MockBackend;

/// Error type shared by the core and backends. It is plain data so it can cross
/// the C ABI unchanged (status code plus static message).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The backend or device does not implement the requested feature.
    Unsupported(&'static str),
    /// The caller passed an invalid argument (zero count, out-of-range, ...).
    InvalidArgument(&'static str),
    /// GPU or host memory allocation failed.
    OutOfMemory,
    /// The GPU device was lost and the context must be recreated.
    DeviceLost,
    /// Backend-specific failure with a diagnostic string.
    Backend(String),
    /// Numeric status returned across the C ABI.
    Status(i32),
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Unsupported(what) => write!(f, "unsupported: {what}"),
            Error::InvalidArgument(what) => write!(f, "invalid argument: {what}"),
            Error::OutOfMemory => f.write_str("out of memory"),
            Error::DeviceLost => f.write_str("device lost"),
            Error::Backend(msg) => write!(f, "backend error: {msg}"),
            Error::Status(code) => write!(f, "backend status {code}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
