//! dxd-core [`Backend`] over the Linux vendor layer ([`VendorDevice`]).
//!
//! This is the glue between the D3D12 frontend (dxd-core commands and
//! dxd-ffi) and a vendor's kernel interface. It owns the dxd resource
//! tables (buffers, textures, shaders, descriptor sets, pipelines,
//! fences), validates and executes command streams, and talks to the
//! vendor only through [`VendorDevice`]:
//!
//!   * resource memory comes from `alloc_gpu` / `free_gpu`;
//!   * host-visible buffers and linear textures read/write through the
//!     CPU mapping the vendor returns (`map_cpu` is called on demand);
//!   * compute dispatches compile the shader through [`ProgramCompiler`]
//!     (dxil-spirv -> NIR -> vendor ISA), load it with `load_program`,
//!     submit `DispatchArgs` with `submit_compute` and wait with `wait`.
//!
//! Copies, fills and render-target clears run on the CPU side of the
//! vendor memory for now (the same approach the AGX backend uses for
//! host-visible BOs); vendor packet lowering for them is a follow-up.
//! Graphics draws are fully validated (pipeline kind, descriptor layout,
//! render-target count/formats) and left as no-ops until the vendor
//! graphics packet path lands.
//!
//! Kernarg convention for the first compute path: the bound descriptor
//! set's bindings are ordered by slot index, and each binding contributes
//! the resource's 64-bit GPU virtual address (little-endian) to
//! `DispatchArgs::kernargs` and its allocation to `DispatchArgs::buffers`
//! in the same order. The compiled program's `meta` supplies the
//! workgroup size through `local_size_x` / `local_size_y` / `local_size_z`
//! (default 1 each).

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use dxd_core::{
    Backend, BackendKind, BindingKind, BufferDesc, BufferId, BufferUsage, Command,
    DescriptorBinding, DescriptorSetId, DescriptorSetLayout, DescriptorSetLayoutId, Error, FenceId,
    GraphicsPipelineDesc, GraphicsPipelineState, PipelineDesc, PipelineId, PipelineKind, Result,
    ShaderId, ShaderSource, ShaderStage, Submission, TextureDesc, TextureId,
    render_target_clear_bytes,
};

use crate::vendor::{CompiledProgram, DispatchArgs, GpuMem, VendorDevice, VendorError, VendorKind};

/// How long a synchronous dispatch waits for the vendor completion before
/// reporting a timeout. Vendor `wait` is expected to block (and must not
/// busy-poll a UVM signal slot from the CPU — see `nvidia::m1l`).
pub const DISPATCH_TIMEOUT: Duration = Duration::from_secs(30);

/// Workgroup-size metadata keys read from `CompiledProgram::meta`.
pub const LOCAL_SIZE_KEYS: [&str; 3] = ["local_size_x", "local_size_y", "local_size_z"];

/// Shader compiler seam: turns shader bytecode into a vendor program for
/// the opened device. The vendor compiler chains (ACO for AMD, brw CS for
/// Intel, NAK for NVIDIA) implement this on the first-run path; until one
/// is wired, compute dispatches return `Unsupported`.
pub trait ProgramCompiler: Send {
    fn compile(
        &mut self,
        vendor: VendorKind,
        stage: ShaderStage,
        source: ShaderSource<'_>,
    ) -> crate::vendor::Result<CompiledProgram>;
}

impl From<VendorError> for Error {
    fn from(error: VendorError) -> Self {
        match error {
            VendorError::Unsupported(what) => Error::Unsupported(what),
            VendorError::Io(what, errno) => Error::Backend(format!("{what}: errno {errno}")),
            VendorError::Hardware(what, code) => {
                Error::Backend(format!("{what}: kernel error {code}"))
            }
            VendorError::Timeout => Error::Backend("vendor wait timed out".to_string()),
            VendorError::Internal(what) => Error::Backend(format!("internal: {what}")),
            VendorError::InvalidArgument(what) => Error::InvalidArgument(what),
        }
    }
}

fn vendor<T>(result: crate::vendor::Result<T>) -> Result<T> {
    result.map_err(Error::from)
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum SourceKind {
    Dxbc,
    Dxil,
    SpirV,
}

struct ShaderEntry {
    stage: ShaderStage,
    kind: SourceKind,
    bytes: Vec<u8>,
}

impl ShaderEntry {
    fn source(&self) -> ShaderSource<'_> {
        match self.kind {
            SourceKind::Dxbc => ShaderSource::Dxbc(&self.bytes),
            SourceKind::Dxil => ShaderSource::Dxil(&self.bytes),
            SourceKind::SpirV => ShaderSource::SpirV(&self.bytes),
        }
    }
}

struct BufferEntry {
    mem: GpuMem,
    logical_size: u64,
    usage: BufferUsage,
    /// True when this backend called `map_cpu` (so `unmap_cpu` is paired on
    /// destroy); a vendor may also return a ready CPU pointer from
    /// `alloc_gpu`, in which case no unmap is needed.
    mapped_by_backend: bool,
}

struct TextureEntry {
    mem: GpuMem,
    desc: TextureDesc,
    mapped_by_backend: bool,
}

struct SetEntry {
    layout: DescriptorSetLayoutId,
    bindings: Vec<DescriptorBinding>,
}

struct PipelineEntry {
    kind: PipelineKind,
    layout: DescriptorSetLayoutId,
}

struct LoadedProgram {
    handle: u64,
    workgroup: [u32; 3],
}

struct Inner {
    device: Box<dyn VendorDevice>,
    compiler: Option<Box<dyn ProgramCompiler>>,
    vendor: VendorKind,
    buffers: HashMap<BufferId, BufferEntry>,
    textures: HashMap<TextureId, TextureEntry>,
    shaders: HashMap<ShaderId, ShaderEntry>,
    layouts: HashMap<DescriptorSetLayoutId, DescriptorSetLayout>,
    sets: HashMap<DescriptorSetId, SetEntry>,
    pipelines: HashMap<PipelineId, PipelineEntry>,
    graphics_states: HashMap<PipelineId, GraphicsPipelineState>,
    programs: HashMap<ShaderId, LoadedProgram>,
    fences: HashMap<FenceId, u64>,
}

/// A [`Backend`] driving one Linux vendor device.
pub struct LinuxBackend {
    kind: BackendKind,
    inner: Mutex<Inner>,
    next_id: AtomicU64,
}

impl LinuxBackend {
    /// Wrap a vendor device with no shader compiler wired (compute
    /// dispatch reports `Unsupported` until a compiler is attached).
    pub fn new(device: Box<dyn VendorDevice>) -> Self {
        Self::with_optional_compiler(device, None)
    }

    /// Wrap a vendor device and a compiler for its ISA chain.
    pub fn with_compiler(
        device: Box<dyn VendorDevice>,
        compiler: Box<dyn ProgramCompiler>,
    ) -> Self {
        Self::with_optional_compiler(device, Some(compiler))
    }

    fn with_optional_compiler(
        device: Box<dyn VendorDevice>,
        compiler: Option<Box<dyn ProgramCompiler>>,
    ) -> Self {
        let vendor = device.vendor();
        let kind = vendor_backend_kind(vendor);
        Self {
            kind,
            inner: Mutex::new(Inner {
                device,
                compiler,
                vendor,
                buffers: HashMap::new(),
                textures: HashMap::new(),
                shaders: HashMap::new(),
                layouts: HashMap::new(),
                sets: HashMap::new(),
                pipelines: HashMap::new(),
                graphics_states: HashMap::new(),
                programs: HashMap::new(),
                fences: HashMap::new(),
            }),
            next_id: AtomicU64::new(0x100),
        }
    }

    fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Inner>> {
        self.inner
            .lock()
            .map_err(|_| Error::Backend("linux backend state poisoned".into()))
    }
}

fn vendor_backend_kind(vendor: VendorKind) -> BackendKind {
    match vendor {
        VendorKind::Nvidia => BackendKind::NvidiaRm,
        VendorKind::Amd => BackendKind::AmdDrm,
        VendorKind::Intel => BackendKind::IntelDrm,
        VendorKind::Qualcomm => BackendKind::MsmDrm,
        VendorKind::Adreno => BackendKind::AdrenoKgsl,
        VendorKind::Mali => BackendKind::MaliKbase,
        VendorKind::PowerVr => BackendKind::PowerVr,
    }
}

/// Validate `[offset, offset + size)` against a logical allocation size.
fn checked_range(offset: u64, size: u64, limit: u64) -> Result<(usize, usize)> {
    let start = usize::try_from(offset).map_err(|_| Error::InvalidArgument("offset too large"))?;
    let len = usize::try_from(size).map_err(|_| Error::InvalidArgument("size too large"))?;
    let end = start
        .checked_add(len)
        .ok_or(Error::InvalidArgument("range overflow"))?;
    if end as u64 > limit {
        return Err(Error::InvalidArgument("range out of bounds"));
    }
    Ok((start, end))
}

/// Return a CPU pointer for `mem`, calling `map_cpu` the first time.
fn ensure_mapped(
    device: &mut dyn VendorDevice,
    mem: &mut GpuMem,
    mapped_by_backend: &mut bool,
) -> Result<*mut u8> {
    if mem.cpu_ptr.is_none() {
        device.map_cpu(mem).map_err(Error::from)?;
        *mapped_by_backend = true;
    }
    mem.cpu_ptr
        .ok_or_else(|| Error::Backend("vendor map returned no CPU pointer".into()))
}

fn read_mem(
    device: &mut dyn VendorDevice,
    mem: &mut GpuMem,
    mapped_by_backend: &mut bool,
    logical_size: u64,
    offset: u64,
    len: u64,
) -> Result<Vec<u8>> {
    let (start, end) = checked_range(offset, len, logical_size)?;
    let ptr = ensure_mapped(device, mem, mapped_by_backend)?;
    let mut out = vec![0u8; end - start];
    if !out.is_empty() {
        // SAFETY: `ensure_mapped` returned a live mapping of at least
        // `logical_size` bytes and `start..end` is inside it.
        unsafe { std::ptr::copy_nonoverlapping(ptr.add(start), out.as_mut_ptr(), out.len()) };
    }
    Ok(out)
}

fn write_mem(
    device: &mut dyn VendorDevice,
    mem: &mut GpuMem,
    mapped_by_backend: &mut bool,
    logical_size: u64,
    offset: u64,
    data: &[u8],
) -> Result<()> {
    let (start, end) = checked_range(offset, data.len() as u64, logical_size)?;
    debug_assert_eq!(end - start, data.len());
    let ptr = ensure_mapped(device, mem, mapped_by_backend)?;
    if !data.is_empty() {
        // SAFETY: same contract as `read_mem`.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.add(start), data.len()) };
    }
    Ok(())
}

/// Context tracked while walking a command stream.
#[derive(Default, Clone)]
struct StreamContext {
    pipeline: Option<PipelineId>,
    set: Option<DescriptorSetId>,
    index_buffer: bool,
    render_targets: Vec<TextureId>,
    viewport_count: usize,
    scissor_count: usize,
}

fn update_context(command: &Command, ctx: &mut StreamContext) {
    match command {
        Command::Draw { pipeline, .. }
        | Command::Dispatch { pipeline, .. }
        | Command::DrawIndexed { pipeline, .. } => ctx.pipeline = Some(*pipeline),
        Command::BindDescriptorSet { set } => ctx.set = Some(*set),
        Command::BindIndexBuffer { buffer, .. } => ctx.index_buffer = buffer.is_some(),
        Command::BindRenderTargets { targets } => ctx.render_targets = targets.clone(),
        Command::SetViewports { viewports } => ctx.viewport_count = viewports.len(),
        Command::SetScissorRects { rects } => ctx.scissor_count = rects.len(),
        _ => {}
    }
}

fn validate_copy_state(
    inner: &Inner,
    texture: TextureId,
    buffer: BufferId,
    buffer_offset: u64,
    texture_src: bool,
) -> Result<()> {
    let tex = inner
        .textures
        .get(&texture)
        .ok_or(Error::InvalidArgument("copy texture missing"))?;
    let buf = inner
        .buffers
        .get(&buffer)
        .ok_or(Error::InvalidArgument("copy buffer missing"))?;
    if texture_src {
        if !tex.desc.usage.copy_src {
            return Err(Error::InvalidArgument("texture lacks copy_src usage"));
        }
        if !buf.usage.copy_dst {
            return Err(Error::InvalidArgument("buffer lacks copy_dst usage"));
        }
    } else {
        if !buf.usage.copy_src {
            return Err(Error::InvalidArgument("buffer lacks copy_src usage"));
        }
        if !tex.desc.usage.copy_dst {
            return Err(Error::InvalidArgument("texture lacks copy_dst usage"));
        }
    }
    checked_range(buffer_offset, tex.desc.byte_size(), buf.logical_size)?;
    Ok(())
}

fn validate_graphics_draw(inner: &Inner, pipeline: PipelineId, ctx: &StreamContext) -> Result<()> {
    let entry = inner
        .pipelines
        .get(&pipeline)
        .ok_or(Error::InvalidArgument("draw pipeline missing"))?;
    match entry.kind {
        PipelineKind::Graphics { .. } => {}
        _ => {
            return Err(Error::InvalidArgument("draw requires a graphics pipeline"));
        }
    }
    if let Some(set) = ctx.set {
        let bound = inner
            .sets
            .get(&set)
            .ok_or(Error::InvalidArgument("descriptor set missing"))?;
        if bound.layout != entry.layout {
            return Err(Error::InvalidArgument(
                "descriptor set layout does not match the drawing pipeline",
            ));
        }
    }
    // Pipelines created with full lowering state pin the output formats:
    // every bound render target must match the pipeline's RTV formats.
    if let Some(graphics) = inner.graphics_states.get(&pipeline) {
        if ctx.render_targets.len() != graphics.render_target_formats.len() {
            return Err(Error::InvalidArgument(
                "bound render target count does not match the graphics pipeline",
            ));
        }
        for (index, target) in ctx.render_targets.iter().enumerate() {
            let tex = inner
                .textures
                .get(target)
                .ok_or(Error::InvalidArgument("render target texture missing"))?;
            if tex.desc.format != graphics.render_target_formats[index] {
                return Err(Error::InvalidArgument(
                    "bound render target format does not match the graphics pipeline",
                ));
            }
        }
    }
    Ok(())
}

fn validate_command(inner: &Inner, command: &Command, ctx: &StreamContext) -> Result<()> {
    match command {
        Command::CopyBuffer {
            dst,
            dst_offset,
            src,
            src_offset,
            size,
        } => {
            let dst_buf = inner
                .buffers
                .get(dst)
                .ok_or(Error::InvalidArgument("copy destination buffer missing"))?;
            let src_buf = inner
                .buffers
                .get(src)
                .ok_or(Error::InvalidArgument("copy source buffer missing"))?;
            checked_range(*dst_offset, *size, dst_buf.logical_size)?;
            checked_range(*src_offset, *size, src_buf.logical_size)?;
            if !dst_buf.usage.copy_dst {
                return Err(Error::InvalidArgument("buffer lacks copy_dst usage"));
            }
            if !src_buf.usage.copy_src {
                return Err(Error::InvalidArgument("buffer lacks copy_src usage"));
            }
            Ok(())
        }
        Command::FillBuffer {
            dst,
            dst_offset,
            size,
            ..
        } => {
            let dst_buf = inner
                .buffers
                .get(dst)
                .ok_or(Error::InvalidArgument("fill destination buffer missing"))?;
            checked_range(*dst_offset, *size, dst_buf.logical_size)?;
            if !dst_buf.usage.copy_dst {
                return Err(Error::InvalidArgument("buffer lacks copy_dst usage"));
            }
            Ok(())
        }
        Command::CopyBufferToTexture {
            buffer,
            buffer_offset,
            texture,
        } => validate_copy_state(inner, *texture, *buffer, *buffer_offset, false),
        Command::CopyTextureToBuffer {
            texture,
            buffer,
            buffer_offset,
        } => validate_copy_state(inner, *texture, *buffer, *buffer_offset, true),
        Command::CopyTextureToTexture { dst, src } => {
            let d = inner
                .textures
                .get(dst)
                .ok_or(Error::InvalidArgument("copy texture missing"))?;
            let s = inner
                .textures
                .get(src)
                .ok_or(Error::InvalidArgument("copy texture missing"))?;
            if d.desc.byte_size() != s.desc.byte_size() {
                return Err(Error::InvalidArgument("texture sizes differ"));
            }
            if !s.desc.usage.copy_src {
                return Err(Error::InvalidArgument("texture lacks copy_src usage"));
            }
            if !d.desc.usage.copy_dst {
                return Err(Error::InvalidArgument("texture lacks copy_dst usage"));
            }
            Ok(())
        }
        Command::BindDescriptorSet { set } => {
            let bound = inner
                .sets
                .get(set)
                .ok_or(Error::InvalidArgument("descriptor set missing"))?;
            if let Some(pipeline) = ctx.pipeline
                && let Some(entry) = inner.pipelines.get(&pipeline)
                && bound.layout != entry.layout
            {
                return Err(Error::InvalidArgument(
                    "descriptor set layout does not match the bound pipeline",
                ));
            }
            Ok(())
        }
        Command::Dispatch { pipeline, groups } => {
            if groups.contains(&0) {
                return Err(Error::InvalidArgument("dispatch group is zero"));
            }
            let entry = inner
                .pipelines
                .get(pipeline)
                .ok_or(Error::InvalidArgument("dispatch pipeline missing"))?;
            match entry.kind {
                PipelineKind::Compute { .. } => {}
                PipelineKind::Graphics { .. } => {
                    return Err(Error::InvalidArgument(
                        "dispatch requires a compute pipeline",
                    ));
                }
            }
            if let Some(set) = ctx.set {
                let bound = inner
                    .sets
                    .get(&set)
                    .ok_or(Error::InvalidArgument("descriptor set missing"))?;
                if bound.layout != entry.layout {
                    return Err(Error::InvalidArgument(
                        "descriptor set layout does not match the dispatch pipeline",
                    ));
                }
            }
            Ok(())
        }
        Command::Draw {
            pipeline,
            vertex_count,
            instance_count,
            ..
        } => {
            if *vertex_count == 0 || *instance_count == 0 {
                return Err(Error::InvalidArgument("draw count is zero"));
            }
            validate_graphics_draw(inner, *pipeline, ctx)
        }
        Command::BindRenderTargets { targets } => {
            for target in targets {
                let tex = inner
                    .textures
                    .get(target)
                    .ok_or(Error::InvalidArgument("render target texture missing"))?;
                if !tex.desc.usage.render_target {
                    return Err(Error::InvalidArgument("texture lacks render_target usage"));
                }
            }
            Ok(())
        }
        Command::ClearRenderTargetView { target, .. } => {
            let tex = inner
                .textures
                .get(target)
                .ok_or(Error::InvalidArgument("clear target texture missing"))?;
            if !tex.desc.usage.render_target {
                return Err(Error::InvalidArgument("texture lacks render_target usage"));
            }
            Ok(())
        }
        Command::BindVertexBuffer {
            slot,
            buffer,
            offset,
            stride,
        } => {
            if *slot > 31 {
                return Err(Error::InvalidArgument("vertex buffer slot out of range"));
            }
            if let Some(buffer) = buffer {
                let buf = inner
                    .buffers
                    .get(buffer)
                    .ok_or(Error::InvalidArgument("vertex buffer missing"))?;
                if *stride == 0 {
                    return Err(Error::InvalidArgument("vertex buffer stride is zero"));
                }
                if *offset >= buf.logical_size {
                    return Err(Error::InvalidArgument("vertex buffer offset out of range"));
                }
            }
            Ok(())
        }
        Command::BindIndexBuffer { buffer, offset, .. } => {
            if let Some(buffer) = buffer {
                let buf = inner
                    .buffers
                    .get(buffer)
                    .ok_or(Error::InvalidArgument("index buffer missing"))?;
                if *offset >= buf.logical_size {
                    return Err(Error::InvalidArgument("index buffer offset out of range"));
                }
            }
            Ok(())
        }
        Command::DrawIndexed {
            pipeline,
            index_count,
            instance_count,
            ..
        } => {
            if *index_count == 0 || *instance_count == 0 {
                return Err(Error::InvalidArgument("draw count is zero"));
            }
            if !ctx.index_buffer {
                return Err(Error::InvalidArgument(
                    "draw indexed requires a bound index buffer",
                ));
            }
            validate_graphics_draw(inner, *pipeline, ctx)
        }
        Command::SetPrimitiveTopology { topology } => {
            if *topology == 0 {
                return Err(Error::InvalidArgument("primitive topology is zero"));
            }
            Ok(())
        }
        Command::SetViewports { viewports } => {
            if viewports.len() > dxd_core::command::MAX_VIEWPORTS {
                return Err(Error::InvalidArgument("too many viewports"));
            }
            for viewport in viewports {
                viewport.validate()?;
            }
            Ok(())
        }
        Command::SetScissorRects { rects } => {
            if rects.len() > dxd_core::command::MAX_VIEWPORTS {
                return Err(Error::InvalidArgument("too many scissor rects"));
            }
            for rect in rects {
                rect.validate()?;
            }
            Ok(())
        }
        Command::Barrier(_) => Ok(()),
    }
}

fn binding_slot(binding: &DescriptorBinding) -> u32 {
    match binding {
        DescriptorBinding::Buffer { slot, .. } | DescriptorBinding::Texture { slot, .. } => *slot,
    }
}

/// Compile (once) and load the compute shader of `pipeline`, returning the
/// loaded program metadata needed for the dispatch.
fn loaded_program(inner: &mut Inner, shader: ShaderId) -> Result<LoadedProgram> {
    if let Some(loaded) = inner.programs.get(&shader) {
        return Ok(LoadedProgram {
            handle: loaded.handle,
            workgroup: loaded.workgroup,
        });
    }
    let vendor_kind = inner.vendor;
    let program = {
        let entry = inner
            .shaders
            .get(&shader)
            .ok_or(Error::InvalidArgument("compute shader missing"))?;
        let compiler = inner.compiler.as_mut().ok_or(Error::Unsupported(
            "Linux compute dispatch requires a shader compiler (no ISA chain wired for this vendor yet)",
        ))?;
        vendor(compiler.compile(vendor_kind, entry.stage, entry.source()))?
    };
    let mut workgroup = [1u32; 3];
    for (slot, key) in workgroup.iter_mut().zip(LOCAL_SIZE_KEYS) {
        let value = program.meta.get(key).copied().unwrap_or(1);
        let value = u32::try_from(value)
            .map_err(|_| Error::Backend("compiled local_size does not fit u32".into()))?;
        if value == 0 {
            return Err(Error::Backend(
                "compiled program local_size must be non-zero".into(),
            ));
        }
        *slot = value;
    }
    let handle = vendor(inner.device.load_program(&program))?;
    let loaded = LoadedProgram { handle, workgroup };
    inner.programs.insert(shader, loaded);
    Ok(LoadedProgram {
        handle: inner.programs[&shader].handle,
        workgroup: inner.programs[&shader].workgroup,
    })
}

fn execute_dispatch(
    inner: &mut Inner,
    pipeline: PipelineId,
    groups: [u32; 3],
    ctx: &StreamContext,
) -> Result<()> {
    let shader = {
        let entry = inner
            .pipelines
            .get(&pipeline)
            .ok_or(Error::InvalidArgument("dispatch pipeline missing"))?;
        match entry.kind {
            PipelineKind::Compute { shader } => shader,
            PipelineKind::Graphics { .. } => {
                return Err(Error::InvalidArgument(
                    "dispatch requires a compute pipeline",
                ));
            }
        }
    };
    let loaded = loaded_program(inner, shader)?;
    let mut kernargs = Vec::new();
    let mut buffers = Vec::new();
    if let Some(set_id) = ctx.set {
        let mut bindings = inner
            .sets
            .get(&set_id)
            .ok_or(Error::InvalidArgument("descriptor set missing"))?
            .bindings
            .clone();
        bindings.sort_by_key(binding_slot);
        for binding in bindings {
            let mem = match binding {
                DescriptorBinding::Buffer { buffer, .. } => {
                    inner
                        .buffers
                        .get(&buffer)
                        .ok_or(Error::InvalidArgument("descriptor binding buffer missing"))?
                        .mem
                }
                DescriptorBinding::Texture { texture, .. } => {
                    inner
                        .textures
                        .get(&texture)
                        .ok_or(Error::InvalidArgument("descriptor binding texture missing"))?
                        .mem
                }
            };
            if mem.gpu_va == 0 {
                return Err(Error::Unsupported(
                    "dispatch resource has no GPU virtual address",
                ));
            }
            kernargs.extend_from_slice(&mem.gpu_va.to_le_bytes());
            buffers.push(mem);
        }
    }
    let args = DispatchArgs {
        grid: groups,
        workgroup: loaded.workgroup,
        kernargs,
        buffers,
        completion: None,
    };
    let submission = vendor(inner.device.submit_compute(loaded.handle, &args))?;
    vendor(inner.device.wait(&submission, DISPATCH_TIMEOUT))
}

fn execute_command(inner: &mut Inner, command: &Command, ctx: &StreamContext) -> Result<()> {
    match command {
        Command::CopyBuffer {
            dst,
            dst_offset,
            src,
            src_offset,
            size,
        } => {
            let Inner {
                device, buffers, ..
            } = inner;
            let bytes = {
                let src_buf = buffers
                    .get_mut(src)
                    .ok_or(Error::InvalidArgument("copy source buffer missing"))?;
                read_mem(
                    &mut **device,
                    &mut src_buf.mem,
                    &mut src_buf.mapped_by_backend,
                    src_buf.logical_size,
                    *src_offset,
                    *size,
                )?
            };
            let dst_buf = buffers
                .get_mut(dst)
                .ok_or(Error::InvalidArgument("copy destination buffer missing"))?;
            write_mem(
                &mut **device,
                &mut dst_buf.mem,
                &mut dst_buf.mapped_by_backend,
                dst_buf.logical_size,
                *dst_offset,
                &bytes,
            )
        }
        Command::FillBuffer {
            dst,
            dst_offset,
            pattern,
            size,
        } => {
            let Inner {
                device, buffers, ..
            } = inner;
            let len =
                usize::try_from(*size).map_err(|_| Error::InvalidArgument("size too large"))?;
            let pat = pattern.to_le_bytes();
            let bytes: Vec<u8> = (0..len).map(|i| pat[i % 4]).collect();
            let dst_buf = buffers
                .get_mut(dst)
                .ok_or(Error::InvalidArgument("fill destination buffer missing"))?;
            write_mem(
                &mut **device,
                &mut dst_buf.mem,
                &mut dst_buf.mapped_by_backend,
                dst_buf.logical_size,
                *dst_offset,
                &bytes,
            )
        }
        Command::CopyBufferToTexture {
            buffer,
            buffer_offset,
            texture,
        } => {
            let Inner {
                device,
                buffers,
                textures,
                ..
            } = inner;
            let (bytes, tex_size) = {
                let tex = textures
                    .get(texture)
                    .ok_or(Error::InvalidArgument("copy texture missing"))?;
                let size = tex.desc.byte_size();
                let buf = buffers
                    .get_mut(buffer)
                    .ok_or(Error::InvalidArgument("copy buffer missing"))?;
                let bytes = read_mem(
                    &mut **device,
                    &mut buf.mem,
                    &mut buf.mapped_by_backend,
                    buf.logical_size,
                    *buffer_offset,
                    size,
                )?;
                (bytes, size)
            };
            let tex = textures
                .get_mut(texture)
                .ok_or(Error::InvalidArgument("copy texture missing"))?;
            write_mem(
                &mut **device,
                &mut tex.mem,
                &mut tex.mapped_by_backend,
                tex_size,
                0,
                &bytes,
            )
        }
        Command::CopyTextureToBuffer {
            texture,
            buffer,
            buffer_offset,
        } => {
            let Inner {
                device,
                buffers,
                textures,
                ..
            } = inner;
            let bytes = {
                let tex = textures
                    .get_mut(texture)
                    .ok_or(Error::InvalidArgument("copy texture missing"))?;
                let size = tex.desc.byte_size();
                read_mem(
                    &mut **device,
                    &mut tex.mem,
                    &mut tex.mapped_by_backend,
                    size,
                    0,
                    size,
                )?
            };
            let buf = buffers
                .get_mut(buffer)
                .ok_or(Error::InvalidArgument("copy buffer missing"))?;
            write_mem(
                &mut **device,
                &mut buf.mem,
                &mut buf.mapped_by_backend,
                buf.logical_size,
                *buffer_offset,
                &bytes,
            )
        }
        Command::CopyTextureToTexture { dst, src } => {
            let Inner {
                device, textures, ..
            } = inner;
            let bytes = {
                let tex = textures
                    .get_mut(src)
                    .ok_or(Error::InvalidArgument("copy texture missing"))?;
                let size = tex.desc.byte_size();
                read_mem(
                    &mut **device,
                    &mut tex.mem,
                    &mut tex.mapped_by_backend,
                    size,
                    0,
                    size,
                )?
            };
            let tex = textures
                .get_mut(dst)
                .ok_or(Error::InvalidArgument("copy texture missing"))?;
            let size = tex.desc.byte_size();
            write_mem(
                &mut **device,
                &mut tex.mem,
                &mut tex.mapped_by_backend,
                size,
                0,
                &bytes,
            )
        }
        Command::ClearRenderTargetView { target, color } => {
            let Inner {
                device, textures, ..
            } = inner;
            let tex = textures
                .get_mut(target)
                .ok_or(Error::InvalidArgument("clear target texture missing"))?;
            let desc = tex.desc;
            let size = desc.byte_size();
            let bytes = render_target_clear_bytes(&desc, *color);
            write_mem(
                &mut **device,
                &mut tex.mem,
                &mut tex.mapped_by_backend,
                size,
                0,
                &bytes,
            )
        }
        Command::Dispatch { pipeline, groups } => execute_dispatch(inner, *pipeline, *groups, ctx),
        // Graphics draws are validated in `validate_command` and remain
        // no-ops until vendor graphics packet lowering lands.
        Command::Draw { .. } | Command::DrawIndexed { .. } => Ok(()),
        _ => Ok(()),
    }
}

impl Backend for LinuxBackend {
    fn kind(&self) -> BackendKind {
        self.kind
    }

    fn create_buffer(&self, desc: &BufferDesc) -> Result<BufferId> {
        if desc.size == 0 {
            return Err(Error::InvalidArgument("buffer size must be non-zero"));
        }
        let mut inner = self.lock()?;
        let mem = vendor(inner.device.alloc_gpu(desc.size))?;
        if mem.size < desc.size {
            return Err(Error::Backend(
                "vendor allocation is smaller than requested".into(),
            ));
        }
        let id = BufferId(self.alloc_id());
        inner.buffers.insert(
            id,
            BufferEntry {
                mem,
                logical_size: desc.size,
                usage: desc.usage,
                mapped_by_backend: false,
            },
        );
        Ok(id)
    }

    fn destroy_buffer(&self, id: BufferId) -> Result<()> {
        let mut inner = self.lock()?;
        {
            let Inner {
                device, buffers, ..
            } = &mut *inner;
            let entry = buffers
                .get_mut(&id)
                .ok_or(Error::InvalidArgument("unknown buffer"))?;
            if entry.mapped_by_backend {
                let _ = device.unmap_cpu(&mut entry.mem);
                entry.mapped_by_backend = false;
            }
            vendor(device.free_gpu(&entry.mem))?;
        }
        inner.buffers.remove(&id);
        Ok(())
    }

    fn write_buffer(&self, id: BufferId, offset: u64, data: &[u8]) -> Result<()> {
        let mut inner = self.lock()?;
        let Inner {
            device, buffers, ..
        } = &mut *inner;
        let buf = buffers
            .get_mut(&id)
            .ok_or(Error::InvalidArgument("unknown buffer"))?;
        if !buf.usage.host_visible {
            return Err(Error::InvalidArgument("buffer is not host visible"));
        }
        write_mem(
            &mut **device,
            &mut buf.mem,
            &mut buf.mapped_by_backend,
            buf.logical_size,
            offset,
            data,
        )
    }

    fn read_buffer(&self, id: BufferId, offset: u64, dst: &mut [u8]) -> Result<()> {
        let mut inner = self.lock()?;
        let Inner {
            device, buffers, ..
        } = &mut *inner;
        let buf = buffers
            .get_mut(&id)
            .ok_or(Error::InvalidArgument("unknown buffer"))?;
        if !buf.usage.host_visible {
            return Err(Error::InvalidArgument("buffer is not host visible"));
        }
        let bytes = read_mem(
            &mut **device,
            &mut buf.mem,
            &mut buf.mapped_by_backend,
            buf.logical_size,
            offset,
            dst.len() as u64,
        )?;
        dst.copy_from_slice(&bytes);
        Ok(())
    }

    fn map_buffer(&self, id: BufferId, offset: u64, len: u64) -> Result<*mut u8> {
        let mut inner = self.lock()?;
        let Inner {
            device, buffers, ..
        } = &mut *inner;
        let buf = buffers
            .get_mut(&id)
            .ok_or(Error::InvalidArgument("unknown buffer"))?;
        if !buf.usage.host_visible {
            return Err(Error::InvalidArgument("buffer is not host visible"));
        }
        let (start, _end) = checked_range(offset, len, buf.logical_size)?;
        let ptr = ensure_mapped(&mut **device, &mut buf.mem, &mut buf.mapped_by_backend)?;
        // SAFETY: `ptr` maps at least `logical_size` bytes; `start` is inside.
        Ok(unsafe { ptr.add(start) })
    }

    fn buffer_gpu_address(&self, id: BufferId) -> Result<u64> {
        let inner = self.lock()?;
        let buf = inner
            .buffers
            .get(&id)
            .ok_or(Error::InvalidArgument("unknown buffer"))?;
        if buf.mem.gpu_va == 0 {
            return Err(Error::Unsupported(
                "vendor allocation has no GPU virtual address",
            ));
        }
        Ok(buf.mem.gpu_va)
    }

    fn texture_gpu_address(&self, id: TextureId) -> Result<u64> {
        let inner = self.lock()?;
        let tex = inner
            .textures
            .get(&id)
            .ok_or(Error::InvalidArgument("unknown texture"))?;
        if tex.mem.gpu_va == 0 {
            return Err(Error::Unsupported(
                "vendor allocation has no GPU virtual address",
            ));
        }
        Ok(tex.mem.gpu_va)
    }

    fn create_shader(&self, stage: ShaderStage, source: ShaderSource<'_>) -> Result<ShaderId> {
        let (kind, bytes) = match source {
            ShaderSource::Dxbc(b) => (SourceKind::Dxbc, b),
            ShaderSource::Dxil(b) => (SourceKind::Dxil, b),
            ShaderSource::SpirV(b) => (SourceKind::SpirV, b),
        };
        if bytes.is_empty() {
            return Err(Error::InvalidArgument("shader bytecode is empty"));
        }
        let mut inner = self.lock()?;
        let id = ShaderId(self.alloc_id());
        inner.shaders.insert(
            id,
            ShaderEntry {
                stage,
                kind,
                bytes: bytes.to_vec(),
            },
        );
        Ok(id)
    }

    fn destroy_shader(&self, id: ShaderId) -> Result<()> {
        let mut inner = self.lock()?;
        inner
            .shaders
            .remove(&id)
            .map(|_| ())
            .ok_or(Error::InvalidArgument("unknown shader"))
    }

    fn create_texture(&self, desc: &TextureDesc) -> Result<TextureId> {
        let mut inner = self.lock()?;
        let mem = vendor(inner.device.alloc_gpu(desc.byte_size()))?;
        if mem.size < desc.byte_size() {
            return Err(Error::Backend(
                "vendor allocation is smaller than requested".into(),
            ));
        }
        let id = TextureId(self.alloc_id());
        inner.textures.insert(
            id,
            TextureEntry {
                mem,
                desc: *desc,
                mapped_by_backend: false,
            },
        );
        Ok(id)
    }

    fn destroy_texture(&self, id: TextureId) -> Result<()> {
        let mut inner = self.lock()?;
        {
            let Inner {
                device, textures, ..
            } = &mut *inner;
            let entry = textures
                .get_mut(&id)
                .ok_or(Error::InvalidArgument("unknown texture"))?;
            if entry.mapped_by_backend {
                let _ = device.unmap_cpu(&mut entry.mem);
                entry.mapped_by_backend = false;
            }
            vendor(device.free_gpu(&entry.mem))?;
        }
        inner.textures.remove(&id);
        Ok(())
    }

    fn create_descriptor_set_layout(
        &self,
        layout: &DescriptorSetLayout,
    ) -> Result<DescriptorSetLayoutId> {
        let mut sorted = layout.slots.clone();
        sorted.sort_by_key(|slot| slot.index);
        for pair in sorted.windows(2) {
            if pair[0].index == pair[1].index {
                return Err(Error::InvalidArgument("duplicate descriptor slot index"));
            }
        }
        let mut inner = self.lock()?;
        let id = DescriptorSetLayoutId(self.alloc_id());
        inner.layouts.insert(id, layout.clone());
        Ok(id)
    }

    fn destroy_descriptor_set_layout(&self, id: DescriptorSetLayoutId) -> Result<()> {
        let mut inner = self.lock()?;
        inner
            .layouts
            .remove(&id)
            .map(|_| ())
            .ok_or(Error::InvalidArgument("unknown descriptor set layout"))
    }

    fn create_descriptor_set(
        &self,
        layout: DescriptorSetLayoutId,
        bindings: &[DescriptorBinding],
    ) -> Result<DescriptorSetId> {
        let mut inner = self.lock()?;
        let shape = inner
            .layouts
            .get(&layout)
            .ok_or(Error::InvalidArgument("descriptor set layout missing"))?
            .clone();
        for binding in bindings {
            let (slot, kind, exists) = match binding {
                DescriptorBinding::Buffer { slot, buffer } => (
                    *slot,
                    BindingKind::Buffer,
                    inner.buffers.contains_key(buffer),
                ),
                DescriptorBinding::Texture { slot, texture } => (
                    *slot,
                    BindingKind::Texture,
                    inner.textures.contains_key(texture),
                ),
            };
            let declared =
                shape
                    .slots
                    .iter()
                    .find(|s| s.index == slot)
                    .ok_or(Error::InvalidArgument(
                        "descriptor binding slot is not in the layout",
                    ))?;
            if declared.kind != kind {
                return Err(Error::InvalidArgument(
                    "descriptor binding kind does not match the layout slot",
                ));
            }
            if !exists {
                return Err(Error::InvalidArgument(
                    "descriptor binding references a missing resource",
                ));
            }
        }
        let id = DescriptorSetId(self.alloc_id());
        inner.sets.insert(
            id,
            SetEntry {
                layout,
                bindings: bindings.to_vec(),
            },
        );
        Ok(id)
    }

    fn destroy_descriptor_set(&self, id: DescriptorSetId) -> Result<()> {
        let mut inner = self.lock()?;
        inner
            .sets
            .remove(&id)
            .map(|_| ())
            .ok_or(Error::InvalidArgument("unknown descriptor set"))
    }

    fn create_pipeline(&self, desc: &PipelineDesc) -> Result<PipelineId> {
        let mut inner = self.lock()?;
        if !inner.layouts.contains_key(&desc.layout) {
            return Err(Error::InvalidArgument("pipeline descriptor layout missing"));
        }
        match desc.kind {
            PipelineKind::Graphics { vertex, pixel } => {
                let entry = inner
                    .shaders
                    .get(&vertex)
                    .ok_or(Error::InvalidArgument("vertex shader missing"))?;
                if entry.stage != ShaderStage::Vertex {
                    return Err(Error::InvalidArgument("graphics vertex stage mismatch"));
                }
                if let Some(pixel) = pixel {
                    let entry = inner
                        .shaders
                        .get(&pixel)
                        .ok_or(Error::InvalidArgument("pixel shader missing"))?;
                    if entry.stage != ShaderStage::Pixel {
                        return Err(Error::InvalidArgument("graphics pixel stage mismatch"));
                    }
                }
            }
            PipelineKind::Compute { shader } => {
                let entry = inner
                    .shaders
                    .get(&shader)
                    .ok_or(Error::InvalidArgument("compute shader missing"))?;
                if entry.stage != ShaderStage::Compute {
                    return Err(Error::InvalidArgument("compute stage mismatch"));
                }
            }
        }
        let id = PipelineId(self.alloc_id());
        inner.pipelines.insert(
            id,
            PipelineEntry {
                kind: desc.kind,
                layout: desc.layout,
            },
        );
        Ok(id)
    }

    fn create_graphics_pipeline(&self, desc: &GraphicsPipelineDesc) -> Result<PipelineId> {
        desc.state.validate()?;
        match desc.base.kind {
            PipelineKind::Graphics { .. } => {}
            _ => {
                return Err(Error::InvalidArgument(
                    "graphics pipeline requires a graphics pipeline kind",
                ));
            }
        }
        let mut inner = self.lock()?;
        if !inner.layouts.contains_key(&desc.base.layout) {
            return Err(Error::InvalidArgument("pipeline descriptor layout missing"));
        }
        if let PipelineKind::Graphics { vertex, pixel } = desc.base.kind {
            let entry = inner
                .shaders
                .get(&vertex)
                .ok_or(Error::InvalidArgument("vertex shader missing"))?;
            if entry.stage != ShaderStage::Vertex {
                return Err(Error::InvalidArgument("graphics vertex stage mismatch"));
            }
            if let Some(pixel) = pixel {
                let entry = inner
                    .shaders
                    .get(&pixel)
                    .ok_or(Error::InvalidArgument("pixel shader missing"))?;
                if entry.stage != ShaderStage::Pixel {
                    return Err(Error::InvalidArgument("graphics pixel stage mismatch"));
                }
            }
        }
        let id = PipelineId(self.alloc_id());
        inner.pipelines.insert(
            id,
            PipelineEntry {
                kind: desc.base.kind,
                layout: desc.base.layout,
            },
        );
        inner.graphics_states.insert(id, desc.state.clone());
        Ok(id)
    }

    fn destroy_pipeline(&self, id: PipelineId) -> Result<()> {
        let mut inner = self.lock()?;
        inner.graphics_states.remove(&id);
        inner
            .pipelines
            .remove(&id)
            .map(|_| ())
            .ok_or(Error::InvalidArgument("unknown pipeline"))
    }

    fn create_fence(&self, initial: u64) -> Result<FenceId> {
        let mut inner = self.lock()?;
        let id = FenceId(self.alloc_id());
        inner.fences.insert(id, initial);
        Ok(id)
    }

    fn destroy_fence(&self, id: FenceId) -> Result<()> {
        let mut inner = self.lock()?;
        inner
            .fences
            .remove(&id)
            .map(|_| ())
            .ok_or(Error::InvalidArgument("unknown fence"))
    }

    fn submit(&self, submission: &Submission<'_>) -> Result<()> {
        let mut inner = self.lock()?;
        if let Some(wait) = submission.wait {
            let current = inner
                .fences
                .get(&wait.fence)
                .ok_or(Error::InvalidArgument("wait fence missing"))?;
            if *current < wait.value {
                return Err(Error::Backend(
                    "linux wait would block on an incomplete fence".into(),
                ));
            }
        }
        if let Some(signal) = submission.signal {
            let current = inner
                .fences
                .get(&signal.fence)
                .ok_or(Error::InvalidArgument("signal fence missing"))?;
            if signal.value <= *current {
                return Err(Error::InvalidArgument(
                    "signal value must exceed the fence's current value",
                ));
            }
        }
        let mut ctx = StreamContext::default();
        for command in submission.commands {
            update_context(command, &mut ctx);
            validate_command(&inner, command, &ctx)?;
        }
        let mut ctx = StreamContext::default();
        for command in submission.commands {
            update_context(command, &mut ctx);
            execute_command(&mut inner, command, &ctx)?;
        }
        if let Some(signal) = submission.signal
            && let Some(current) = inner.fences.get_mut(&signal.fence)
        {
            *current = signal.value;
        }
        Ok(())
    }

    fn poll_fence(&self, fence: FenceId) -> Result<u64> {
        let inner = self.lock()?;
        inner
            .fences
            .get(&fence)
            .copied()
            .ok_or(Error::InvalidArgument("unknown fence"))
    }

    fn wait_fence(&self, fence: FenceId, value: u64) -> Result<()> {
        let inner = self.lock()?;
        let current = inner
            .fences
            .get(&fence)
            .ok_or(Error::InvalidArgument("unknown fence"))?;
        if *current >= value {
            Ok(())
        } else {
            Err(Error::Backend(
                "linux backend cannot block on an incomplete fence".into(),
            ))
        }
    }
}
