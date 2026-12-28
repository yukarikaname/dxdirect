//! In-memory backend used by host unit tests and frontend bring-up tests.
//!
//! Submissions complete synchronously on `submit`, so `poll_fence` reflects the
//! last signalled value and `wait_fence` only succeeds for already-completed
//! values. Buffer copies, pipeline-kind checks and fence values are validated.
//! No GPU work is performed.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::backend::{
    Backend, BackendKind, BindingKind, BufferDesc, BufferId, BufferUsage, DescriptorBinding,
    DescriptorSetId, DescriptorSetLayout, DescriptorSetLayoutId, FenceId, FenceSignal, FenceWait,
    GraphicsPipelineDesc, GraphicsPipelineState, PipelineDesc, PipelineId, PipelineKind, ShaderId,
    ShaderSource, ShaderStage, Submission, TextureDesc, TextureId,
};
use crate::command::{Command, MAX_VIEWPORTS, render_target_clear_bytes};
use crate::{Error, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedSubmission {
    pub commands: Vec<Command>,
    pub wait: Option<FenceWait>,
    pub signal: Option<FenceSignal>,
}

struct MockBuffer {
    data: Vec<u8>,
    usage: BufferUsage,
}

struct MockTexture {
    desc: TextureDesc,
    data: Vec<u8>,
}

struct MockDescriptorSet {
    layout: DescriptorSetLayoutId,
    /// Retained for future introspection/tests; the mock only validates
    /// bindings at creation time.
    #[allow(dead_code)]
    bindings: Vec<DescriptorBinding>,
}

struct MockState {
    buffers: HashMap<BufferId, MockBuffer>,
    textures: HashMap<TextureId, MockTexture>,
    shaders: HashMap<ShaderId, (ShaderStage, Vec<u8>)>,
    layouts: HashMap<DescriptorSetLayoutId, DescriptorSetLayout>,
    sets: HashMap<DescriptorSetId, MockDescriptorSet>,
    pipelines: HashMap<PipelineId, (PipelineKind, DescriptorSetLayoutId)>,
    /// Full lowering state for pipelines created through
    /// `create_graphics_pipeline` (legacy `create_pipeline` pipelines have
    /// only kind + layout).
    graphics_states: HashMap<PipelineId, GraphicsPipelineState>,
    fences: HashMap<FenceId, u64>,
    submissions: Vec<RecordedSubmission>,
    device_lost: bool,
}

/// A [`Backend`] that validates command streams and simulates buffer copies.
pub struct MockBackend {
    state: Mutex<MockState>,
    next_id: AtomicU64,
}

impl Default for MockBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MockBackend {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(MockState {
                buffers: HashMap::new(),
                textures: HashMap::new(),
                shaders: HashMap::new(),
                layouts: HashMap::new(),
                sets: HashMap::new(),
                pipelines: HashMap::new(),
                graphics_states: HashMap::new(),
                fences: HashMap::new(),
                submissions: Vec::new(),
                device_lost: false,
            }),
            next_id: AtomicU64::new(0x100),
        }
    }

    pub fn recorded_submissions(&self) -> Vec<RecordedSubmission> {
        self.state
            .lock()
            .expect("mock state poisoned")
            .submissions
            .clone()
    }

    pub fn lose_device(&self) {
        self.state.lock().expect("mock state poisoned").device_lost = true;
    }

    pub fn buffer_bytes(&self, id: BufferId) -> Option<Vec<u8>> {
        self.state
            .lock()
            .expect("mock state poisoned")
            .buffers
            .get(&id)
            .map(|b| b.data.clone())
    }

    pub fn texture_bytes(&self, id: TextureId) -> Option<Vec<u8>> {
        self.state
            .lock()
            .expect("mock state poisoned")
            .textures
            .get(&id)
            .map(|t| t.data.clone())
    }

    /// Lowering state captured for a graphics pipeline (None for legacy
    /// `create_pipeline` graphics pipelines or compute pipelines).
    pub fn graphics_pipeline_state(&self, id: PipelineId) -> Option<GraphicsPipelineState> {
        self.state
            .lock()
            .expect("mock state poisoned")
            .graphics_states
            .get(&id)
            .cloned()
    }

    fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, MockState>> {
        self.state
            .lock()
            .map_err(|_| Error::Backend("mock state poisoned".into()))
    }
}

/// Synthetic GPU VA for mock resources: a region-B-style base (>= 2^40, the
/// address class real AGX/Metal GPU VAs live in) plus id * 64 KiB.
/// Deterministic and nonzero; meaningful only within one mock device.
const MOCK_GPU_VA_BASE: u64 = 0x100_0000_0000; /* 2^40 — region-B style */
const MOCK_GPU_VA_STRIDE: u64 = 0x1_0000;

fn mock_gpu_va(id: u64) -> u64 {
    MOCK_GPU_VA_BASE + id * MOCK_GPU_VA_STRIDE
}

fn range(buffer: &MockBuffer, offset: u64, size: u64) -> Result<(usize, usize)> {
    let start = usize::try_from(offset).map_err(|_| Error::InvalidArgument("offset too large"))?;
    let len = usize::try_from(size).map_err(|_| Error::InvalidArgument("size too large"))?;
    let end = start
        .checked_add(len)
        .ok_or(Error::InvalidArgument("range overflow"))?;
    if end > buffer.data.len() {
        return Err(Error::InvalidArgument("range out of bounds"));
    }
    Ok((start, end))
}

/// Context tracked while walking a command stream: the most recent pipeline,
/// descriptor set, index buffer and render targets, used to validate layout,
/// draw and output-format consistency.
#[derive(Default, Clone)]
struct StreamContext {
    pipeline: Option<PipelineId>,
    set: Option<DescriptorSetId>,
    index_buffer: bool,
    render_targets: Vec<TextureId>,
}

fn validate_copy_state(
    state: &MockState,
    texture: TextureId,
    buffer: BufferId,
    buffer_offset: u64,
    texture_src: bool,
) -> Result<()> {
    let tex = state
        .textures
        .get(&texture)
        .ok_or(Error::InvalidArgument("copy texture missing"))?;
    let buf = state
        .buffers
        .get(&buffer)
        .ok_or(Error::InvalidArgument("copy buffer missing"))?;
    if texture_src {
        // texture -> buffer
        if !tex.desc.usage.copy_src {
            return Err(Error::InvalidArgument("texture lacks copy_src usage"));
        }
        if !buf.usage.copy_dst {
            return Err(Error::InvalidArgument("buffer lacks copy_dst usage"));
        }
    } else {
        // buffer -> texture
        if !buf.usage.copy_src {
            return Err(Error::InvalidArgument("buffer lacks copy_src usage"));
        }
        if !tex.desc.usage.copy_dst {
            return Err(Error::InvalidArgument("texture lacks copy_dst usage"));
        }
    }
    range(buf, buffer_offset, tex.desc.byte_size())?;
    Ok(())
}

fn validate_command(
    state: &MockState,
    command: &Command,
    ctx: &StreamContext,
) -> Result<()> {
    match command {
        Command::CopyBuffer {
            dst,
            dst_offset,
            src,
            src_offset,
            size,
        } => {
            let dst_buf = state
                .buffers
                .get(dst)
                .ok_or(Error::InvalidArgument("copy destination buffer missing"))?;
            let src_buf = state
                .buffers
                .get(src)
                .ok_or(Error::InvalidArgument("copy source buffer missing"))?;
            range(dst_buf, *dst_offset, *size)?;
            range(src_buf, *src_offset, *size)?;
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
            let dst_buf = state
                .buffers
                .get(dst)
                .ok_or(Error::InvalidArgument("fill destination buffer missing"))?;
            range(dst_buf, *dst_offset, *size)?;
            if !dst_buf.usage.copy_dst {
                return Err(Error::InvalidArgument("buffer lacks copy_dst usage"));
            }
            Ok(())
        }
        Command::CopyBufferToTexture {
            buffer,
            buffer_offset,
            texture,
        } => validate_copy_state(state, *texture, *buffer, *buffer_offset, false),
        Command::CopyTextureToBuffer {
            texture,
            buffer,
            buffer_offset,
        } => validate_copy_state(state, *texture, *buffer, *buffer_offset, true),
        Command::CopyTextureToTexture { dst, src } => {
            let d = state
                .textures
                .get(dst)
                .ok_or(Error::InvalidArgument("copy texture missing"))?;
            let s = state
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
            let bound = state
                .sets
                .get(set)
                .ok_or(Error::InvalidArgument("descriptor set missing"))?;
            if let Some(pipeline) = ctx.pipeline
                && let Some((_, layout)) = state.pipelines.get(&pipeline)
                && bound.layout != *layout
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
            match state.pipelines.get(pipeline) {
                Some((PipelineKind::Compute { .. }, _)) => Ok(()),
                Some(_) => Err(Error::InvalidArgument(
                    "dispatch requires a compute pipeline",
                )),
                None => Err(Error::InvalidArgument("dispatch pipeline missing")),
            }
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
            validate_graphics_draw(state, *pipeline, ctx)?;
            Ok(())
        }
        Command::BindRenderTargets { targets } => {
            for target in targets {
                let tex = state
                    .textures
                    .get(target)
                    .ok_or(Error::InvalidArgument("render target texture missing"))?;
                if !tex.desc.usage.render_target {
                    return Err(Error::InvalidArgument(
                        "texture lacks render_target usage",
                    ));
                }
            }
            Ok(())
        }
        Command::ClearRenderTargetView { target, .. } => {
            let tex = state
                .textures
                .get(target)
                .ok_or(Error::InvalidArgument("clear target texture missing"))?;
            if !tex.desc.usage.render_target {
                return Err(Error::InvalidArgument(
                    "texture lacks render_target usage",
                ));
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
                return Err(Error::InvalidArgument(
                    "vertex buffer slot out of range",
                ));
            }
            if let Some(buffer) = buffer {
                let buf = state
                    .buffers
                    .get(buffer)
                    .ok_or(Error::InvalidArgument("vertex buffer missing"))?;
                if *stride == 0 {
                    return Err(Error::InvalidArgument(
                        "vertex buffer stride is zero",
                    ));
                }
                if *offset >= buf.data.len() as u64 {
                    return Err(Error::InvalidArgument(
                        "vertex buffer offset out of range",
                    ));
                }
            }
            Ok(())
        }
        Command::BindIndexBuffer {
            buffer, offset, ..
        } => {
            if let Some(buffer) = buffer {
                let buf = state
                    .buffers
                    .get(buffer)
                    .ok_or(Error::InvalidArgument("index buffer missing"))?;
                if *offset >= buf.data.len() as u64 {
                    return Err(Error::InvalidArgument(
                        "index buffer offset out of range",
                    ));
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
            validate_graphics_draw(state, *pipeline, ctx)?;
            Ok(())
        }
        Command::SetPrimitiveTopology { topology } => {
            if *topology == 0 {
                return Err(Error::InvalidArgument("primitive topology is zero"));
            }
            Ok(())
        }
        Command::SetViewports { viewports } => {
            if viewports.len() > MAX_VIEWPORTS {
                return Err(Error::InvalidArgument("too many viewports"));
            }
            for viewport in viewports {
                viewport.validate()?;
            }
            Ok(())
        }
        Command::SetScissorRects { rects } => {
            if rects.len() > MAX_VIEWPORTS {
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

/// Shared draw validation: graphics pipeline exists, and any bound descriptor
/// set matches the drawing pipeline's layout.
fn validate_graphics_draw(
    state: &MockState,
    pipeline: PipelineId,
    ctx: &StreamContext,
) -> Result<()> {
    let (kind, layout) = state
        .pipelines
        .get(&pipeline)
        .ok_or(Error::InvalidArgument("draw pipeline missing"))?;
    match kind {
        PipelineKind::Graphics { .. } => {}
        _ => {
            return Err(Error::InvalidArgument(
                "draw requires a graphics pipeline",
            ));
        }
    }
    if let Some(set) = ctx.set {
        let bound = state
            .sets
            .get(&set)
            .ok_or(Error::InvalidArgument("descriptor set missing"))?;
        if bound.layout != *layout {
            return Err(Error::InvalidArgument(
                "descriptor set layout does not match the drawing pipeline",
            ));
        }
    }
    // Pipelines created with full lowering state pin the output formats:
    // every bound render target must match the pipeline's RTV formats.
    if let Some(graphics) = state.graphics_states.get(&pipeline) {
        if ctx.render_targets.len() != graphics.render_target_formats.len() {
            return Err(Error::InvalidArgument(
                "bound render target count does not match the graphics pipeline",
            ));
        }
        for (index, target) in ctx.render_targets.iter().enumerate() {
            let tex = state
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

impl Backend for MockBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Mock
    }

    fn create_buffer(&self, desc: &BufferDesc) -> Result<BufferId> {
        let len = usize::try_from(desc.size).map_err(|_| Error::OutOfMemory)?;
        let mut state = self.lock()?;
        if state.device_lost {
            return Err(Error::DeviceLost);
        }
        let id = BufferId(self.alloc_id());
        state.buffers.insert(
            id,
            MockBuffer {
                data: vec![0u8; len],
                usage: desc.usage,
            },
        );
        Ok(id)
    }

    fn destroy_buffer(&self, id: BufferId) -> Result<()> {
        let mut state = self.lock()?;
        state
            .buffers
            .remove(&id)
            .map(|_| ())
            .ok_or(Error::InvalidArgument("unknown buffer"))
    }

    fn write_buffer(&self, id: BufferId, offset: u64, data: &[u8]) -> Result<()> {
        let mut state = self.lock()?;
        let buffer = state
            .buffers
            .get_mut(&id)
            .ok_or(Error::InvalidArgument("unknown buffer"))?;
        if !buffer.usage.host_visible {
            return Err(Error::InvalidArgument("buffer is not host visible"));
        }
        let (start, end) = range(buffer, offset, data.len() as u64)?;
        buffer.data[start..end].copy_from_slice(data);
        Ok(())
    }

    fn read_buffer(&self, id: BufferId, offset: u64, dst: &mut [u8]) -> Result<()> {
        let state = self.lock()?;
        let buffer = state
            .buffers
            .get(&id)
            .ok_or(Error::InvalidArgument("unknown buffer"))?;
        if !buffer.usage.host_visible {
            return Err(Error::InvalidArgument("buffer is not host visible"));
        }
        let (start, end) = range(buffer, offset, dst.len() as u64)?;
        dst.copy_from_slice(&buffer.data[start..end]);
        Ok(())
    }

    fn map_buffer(&self, id: BufferId, offset: u64, len: u64) -> Result<*mut u8> {
        let state = self.lock()?;
        let buffer = state
            .buffers
            .get(&id)
            .ok_or(Error::InvalidArgument("unknown buffer"))?;
        if !buffer.usage.host_visible {
            return Err(Error::InvalidArgument("buffer is not host visible"));
        }
        let (start, _end) = range(buffer, offset, len)?;
        // Mock buffers own a Vec that is never resized after creation, so the
        // pointer stays valid until destroy_buffer (unmap is a no-op here).
        let ptr = unsafe { buffer.data.as_ptr().add(start) as *mut u8 };
        Ok(ptr)
    }

    fn buffer_gpu_address(&self, id: BufferId) -> Result<u64> {
        let state = self.lock()?;
        if !state.buffers.contains_key(&id) {
            return Err(Error::InvalidArgument("unknown buffer"));
        }
        Ok(mock_gpu_va(id.0))
    }

    fn texture_gpu_address(&self, id: TextureId) -> Result<u64> {
        let state = self.lock()?;
        if !state.textures.contains_key(&id) {
            return Err(Error::InvalidArgument("unknown texture"));
        }
        Ok(mock_gpu_va(id.0))
    }

    fn create_shader(&self, stage: ShaderStage, source: ShaderSource<'_>) -> Result<ShaderId> {
        let bytes = match source {
            ShaderSource::Dxbc(b) | ShaderSource::Dxil(b) | ShaderSource::SpirV(b) => b,
        };
        if bytes.is_empty() {
            return Err(Error::InvalidArgument("shader bytecode is empty"));
        }
        let mut state = self.lock()?;
        if state.device_lost {
            return Err(Error::DeviceLost);
        }
        let id = ShaderId(self.alloc_id());
        state.shaders.insert(id, (stage, bytes.to_vec()));
        Ok(id)
    }

    fn destroy_shader(&self, id: ShaderId) -> Result<()> {
        let mut state = self.lock()?;
        state
            .shaders
            .remove(&id)
            .map(|_| ())
            .ok_or(Error::InvalidArgument("unknown shader"))
    }

    fn create_texture(&self, desc: &TextureDesc) -> Result<TextureId> {
        let len = usize::try_from(desc.byte_size()).map_err(|_| Error::OutOfMemory)?;
        let mut state = self.lock()?;
        if state.device_lost {
            return Err(Error::DeviceLost);
        }
        let id = TextureId(self.alloc_id());
        state.textures.insert(
            id,
            MockTexture {
                desc: *desc,
                data: vec![0u8; len],
            },
        );
        Ok(id)
    }

    fn destroy_texture(&self, id: TextureId) -> Result<()> {
        let mut state = self.lock()?;
        state
            .textures
            .remove(&id)
            .map(|_| ())
            .ok_or(Error::InvalidArgument("unknown texture"))
    }

    fn create_descriptor_set_layout(
        &self,
        layout: &DescriptorSetLayout,
    ) -> Result<DescriptorSetLayoutId> {
        let mut state = self.lock()?;
        if state.device_lost {
            return Err(Error::DeviceLost);
        }
        // Re-validate slot uniqueness even though DescriptorSetLayout::new
        // already checks it, so backends cannot be bypassed.
        let mut sorted = layout.slots.clone();
        sorted.sort_by_key(|slot| slot.index);
        for pair in sorted.windows(2) {
            if pair[0].index == pair[1].index {
                return Err(Error::InvalidArgument(
                    "duplicate descriptor slot index",
                ));
            }
        }
        let id = DescriptorSetLayoutId(self.alloc_id());
        state.layouts.insert(id, layout.clone());
        Ok(id)
    }

    fn destroy_descriptor_set_layout(&self, id: DescriptorSetLayoutId) -> Result<()> {
        let mut state = self.lock()?;
        state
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
        let mut state = self.lock()?;
        if state.device_lost {
            return Err(Error::DeviceLost);
        }
        let shape = state
            .layouts
            .get(&layout)
            .ok_or(Error::InvalidArgument("descriptor set layout missing"))?;
        for binding in bindings {
            let (slot, kind, exists) = match binding {
                DescriptorBinding::Buffer { slot, buffer } => {
                    (*slot, BindingKind::Buffer, state.buffers.contains_key(buffer))
                }
                DescriptorBinding::Texture { slot, texture } => {
                    (*slot, BindingKind::Texture, state.textures.contains_key(texture))
                }
            };
            let declared = shape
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
        state.sets.insert(
            id,
            MockDescriptorSet {
                layout,
                bindings: bindings.to_vec(),
            },
        );
        Ok(id)
    }

    fn destroy_descriptor_set(&self, id: DescriptorSetId) -> Result<()> {
        let mut state = self.lock()?;
        state
            .sets
            .remove(&id)
            .map(|_| ())
            .ok_or(Error::InvalidArgument("unknown descriptor set"))
    }

    fn create_pipeline(&self, desc: &PipelineDesc) -> Result<PipelineId> {
        let mut state = self.lock()?;
        if state.device_lost {
            return Err(Error::DeviceLost);
        }
        if !state.layouts.contains_key(&desc.layout) {
            return Err(Error::InvalidArgument(
                "pipeline descriptor layout missing",
            ));
        }
        match desc.kind {
            PipelineKind::Graphics { vertex, pixel } => {
                let (stage, _) = state
                    .shaders
                    .get(&vertex)
                    .ok_or(Error::InvalidArgument("vertex shader missing"))?;
                if *stage != ShaderStage::Vertex {
                    return Err(Error::InvalidArgument("graphics vertex stage mismatch"));
                }
                if let Some(pixel) = pixel {
                    let (stage, _) = state
                        .shaders
                        .get(&pixel)
                        .ok_or(Error::InvalidArgument("pixel shader missing"))?;
                    if *stage != ShaderStage::Pixel {
                        return Err(Error::InvalidArgument("graphics pixel stage mismatch"));
                    }
                }
            }
            PipelineKind::Compute { shader } => {
                let (stage, _) = state
                    .shaders
                    .get(&shader)
                    .ok_or(Error::InvalidArgument("compute shader missing"))?;
                if *stage != ShaderStage::Compute {
                    return Err(Error::InvalidArgument("compute stage mismatch"));
                }
            }
        }
        let id = PipelineId(self.alloc_id());
        state.pipelines.insert(id, (desc.kind, desc.layout));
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
        let id = self.create_pipeline(&desc.base)?;
        self.lock()?.graphics_states.insert(id, desc.state.clone());
        Ok(id)
    }

    fn destroy_pipeline(&self, id: PipelineId) -> Result<()> {
        let mut state = self.lock()?;
        state.graphics_states.remove(&id);
        state
            .pipelines
            .remove(&id)
            .map(|_| ())
            .ok_or(Error::InvalidArgument("unknown pipeline"))
    }

    fn create_fence(&self, initial: u64) -> Result<FenceId> {
        let mut state = self.lock()?;
        let id = FenceId(self.alloc_id());
        state.fences.insert(id, initial);
        Ok(id)
    }

    fn destroy_fence(&self, id: FenceId) -> Result<()> {
        let mut state = self.lock()?;
        state
            .fences
            .remove(&id)
            .map(|_| ())
            .ok_or(Error::InvalidArgument("unknown fence"))
    }

    fn submit(&self, submission: &Submission<'_>) -> Result<()> {
        let mut state = self.lock()?;
        if state.device_lost {
            return Err(Error::DeviceLost);
        }
        if let Some(wait) = submission.wait {
            let current = state
                .fences
                .get(&wait.fence)
                .ok_or(Error::InvalidArgument("wait fence missing"))?;
            if *current < wait.value {
                return Err(Error::Backend("mock wait would block".into()));
            }
        }
        if let Some(signal) = submission.signal {
            let current = state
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
            match command {
                Command::Draw { pipeline, .. }
                | Command::Dispatch { pipeline, .. }
                | Command::DrawIndexed { pipeline, .. } => {
                    ctx.pipeline = Some(*pipeline);
                }
                Command::BindDescriptorSet { set } => {
                    ctx.set = Some(*set);
                }
                Command::BindIndexBuffer { buffer, .. } => {
                    ctx.index_buffer = buffer.is_some();
                }
                Command::BindRenderTargets { targets } => {
                    ctx.render_targets = targets.clone();
                }
                _ => {}
            }
            validate_command(&state, command, &ctx)?;
        }
        // Apply copies; dispatch/draw/binds are validation-only in the mock.
        for command in submission.commands {
            match command {
                Command::CopyBuffer {
                    dst,
                    dst_offset,
                    src,
                    src_offset,
                    size,
                } => {
                    let (dst_start, dst_end) = {
                        let b = state.buffers.get(dst).expect("validated");
                        range(b, *dst_offset, *size)?
                    };
                    let src_bytes = {
                        let b = state.buffers.get(src).expect("validated");
                        let (s, e) = range(b, *src_offset, *size)?;
                        b.data[s..e].to_vec()
                    };
                    let b = state.buffers.get_mut(dst).expect("validated");
                    b.data[dst_start..dst_end].copy_from_slice(&src_bytes);
                }
                Command::FillBuffer {
                    dst,
                    dst_offset,
                    pattern,
                    size,
                } => {
                    let (dst_start, dst_end) = {
                        let b = state.buffers.get(dst).expect("validated");
                        range(b, *dst_offset, *size)?
                    };
                    let b = state.buffers.get_mut(dst).expect("validated");
                    let pat = pattern.to_le_bytes();
                    for (i, slot) in b.data[dst_start..dst_end]
                        .iter_mut()
                        .enumerate()
                    {
                        *slot = pat[i % 4];
                    }
                }
                Command::CopyBufferToTexture {
                    buffer,
                    buffer_offset,
                    texture,
                } => {
                    let tex = state.textures.get(texture).expect("validated");
                    let size = tex.desc.byte_size() as usize;
                    let bytes = {
                        let b = state.buffers.get(buffer).expect("validated");
                        let (s, e) = range(b, *buffer_offset, size as u64)?;
                        b.data[s..e].to_vec()
                    };
                    let t = state.textures.get_mut(texture).expect("validated");
                    t.data.copy_from_slice(&bytes);
                }
                Command::CopyTextureToBuffer {
                    texture,
                    buffer,
                    buffer_offset,
                } => {
                    let tex = state.textures.get(texture).expect("validated");
                    let size = tex.desc.byte_size() as usize;
                    let bytes = tex.data[..size].to_vec();
                    let b = state.buffers.get_mut(buffer).expect("validated");
                    let (s, e) = range(b, *buffer_offset, size as u64)?;
                    b.data[s..e].copy_from_slice(&bytes);
                }
                Command::CopyTextureToTexture { dst, src } => {
                    let s = state.textures.get(src).expect("validated");
                    let bytes = s.data.clone();
                    let d = state.textures.get_mut(dst).expect("validated");
                    d.data.copy_from_slice(&bytes);
                }
                Command::ClearRenderTargetView { target, color } => {
                    let desc = state.textures.get(target).expect("validated").desc;
                    let bytes = render_target_clear_bytes(&desc, *color);
                    let t = state.textures.get_mut(target).expect("validated");
                    t.data.copy_from_slice(&bytes);
                }
                _ => {}
            }
        }
        if let Some(signal) = submission.signal
            && let Some(current) = state.fences.get_mut(&signal.fence)
        {
            *current = signal.value;
        }
        state.submissions.push(RecordedSubmission {
            commands: submission.commands.to_vec(),
            wait: submission.wait,
            signal: submission.signal,
        });
        Ok(())
    }

    fn poll_fence(&self, fence: FenceId) -> Result<u64> {
        let state = self.lock()?;
        state
            .fences
            .get(&fence)
            .copied()
            .ok_or(Error::InvalidArgument("unknown fence"))
    }

    fn wait_fence(&self, fence: FenceId, value: u64) -> Result<()> {
        let state = self.lock()?;
        let current = state
            .fences
            .get(&fence)
            .ok_or(Error::InvalidArgument("unknown fence"))?;
        if *current >= value {
            Ok(())
        } else {
            Err(Error::Backend(
                "mock cannot block on an incomplete fence".into(),
            ))
        }
    }
}
