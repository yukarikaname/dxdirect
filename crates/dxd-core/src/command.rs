//! Validated command recording.

use crate::backend::{BufferId, DescriptorSetId, PipelineId, TextureFormat, TextureId, TextureDesc};
use crate::{Error, Result};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Barrier {
    /// Wait for all earlier GPU work to finish before later work starts.
    All,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum IndexFormat {
    U16,
    U32,
}

/// Max viewports and scissor rects per command list (D3D12 limit).
pub const MAX_VIEWPORTS: usize = 16;

/// A D3D12 viewport with float components stored as bit patterns so
/// `Command` remains `Eq` (matching the render-target clear color approach).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Viewport {
    x_bits: u32,
    y_bits: u32,
    width_bits: u32,
    height_bits: u32,
    min_depth_bits: u32,
    max_depth_bits: u32,
}

impl Viewport {
    pub fn new(
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        min_depth: f32,
        max_depth: f32,
    ) -> Result<Self> {
        let viewport = Self {
            x_bits: x.to_bits(),
            y_bits: y.to_bits(),
            width_bits: width.to_bits(),
            height_bits: height.to_bits(),
            min_depth_bits: min_depth.to_bits(),
            max_depth_bits: max_depth.to_bits(),
        };
        viewport.validate()?;
        Ok(viewport)
    }

    pub fn validate(&self) -> Result<()> {
        let values = [
            self.x(),
            self.y(),
            self.width(),
            self.height(),
            self.min_depth(),
            self.max_depth(),
        ];
        if values.iter().any(|v| !v.is_finite()) {
            return Err(Error::InvalidArgument(
                "viewport components must be finite",
            ));
        }
        if self.width() < 0.0 || self.height() < 0.0 {
            return Err(Error::InvalidArgument(
                "viewport dimensions must be non-negative",
            ));
        }
        if self.min_depth() < 0.0
            || self.max_depth() > 1.0
            || self.min_depth() > self.max_depth()
        {
            return Err(Error::InvalidArgument(
                "viewport depth range must satisfy 0 <= min <= max <= 1",
            ));
        }
        Ok(())
    }

    pub fn x(&self) -> f32 {
        f32::from_bits(self.x_bits)
    }
    pub fn y(&self) -> f32 {
        f32::from_bits(self.y_bits)
    }
    pub fn width(&self) -> f32 {
        f32::from_bits(self.width_bits)
    }
    pub fn height(&self) -> f32 {
        f32::from_bits(self.height_bits)
    }
    pub fn min_depth(&self) -> f32 {
        f32::from_bits(self.min_depth_bits)
    }
    pub fn max_depth(&self) -> f32 {
        f32::from_bits(self.max_depth_bits)
    }
}

/// A scissor rectangle (left/top inclusive, right/bottom exclusive).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ScissorRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ScissorRect {
    pub fn new(left: i32, top: i32, right: i32, bottom: i32) -> Result<Self> {
        let rect = Self {
            left,
            top,
            right,
            bottom,
        };
        rect.validate()?;
        Ok(rect)
    }

    pub fn validate(&self) -> Result<()> {
        if self.right < self.left || self.bottom < self.top {
            return Err(Error::InvalidArgument("scissor rect is inverted"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    CopyBuffer {
        dst: BufferId,
        dst_offset: u64,
        src: BufferId,
        src_offset: u64,
        size: u64,
    },
    /// Fill `size` bytes at `dst_offset` with the 4-byte little-endian
    /// `pattern` repeated (D3D12 UBUMove-style semantics).
    FillBuffer {
        dst: BufferId,
        dst_offset: u64,
        pattern: u32,
        size: u64,
    },
    /// Copy `width*height*bpp` bytes from a buffer region into a texture's
    /// tightly packed level 0 (texture usage must allow `copy_dst`).
    CopyBufferToTexture {
        buffer: BufferId,
        buffer_offset: u64,
        texture: TextureId,
    },
    /// Copy a texture's tightly packed level 0 into a buffer region
    /// (texture usage must allow `copy_src`).
    CopyTextureToBuffer {
        texture: TextureId,
        buffer: BufferId,
        buffer_offset: u64,
    },
    /// Copy a texture's whole level-0 storage into another texture's
    /// (equal `byte_size`; both usage flags per direction — the
    /// D3D12 CopyResource/texture-region shape on linear storage).
    CopyTextureToTexture {
        dst: TextureId,
        src: TextureId,
    },
    /// Bind a descriptor set for subsequent draws/dispatches. The set's layout
    /// must match the layout of the currently bound pipeline.
    BindDescriptorSet {
        set: DescriptorSetId,
    },
    Dispatch {
        pipeline: PipelineId,
        groups: [u32; 3],
    },
    Draw {
        pipeline: PipelineId,
        vertex_count: u32,
        instance_count: u32,
        first_vertex: u32,
        first_instance: u32,
    },
    /// Bind render targets for subsequent draws (empty unbinds all).
    BindRenderTargets {
        targets: Vec<TextureId>,
    },
    /// Clear a render-target texture to an RGBA color (components are
    /// IEEE-754 f32 bit patterns; target must have render_target usage).
    ClearRenderTargetView {
        target: TextureId,
        color: [u32; 4],
    },
    /// Bind (`Some`) or unbind (`None`) a vertex buffer at input slot `slot`.
    BindVertexBuffer {
        slot: u32,
        buffer: Option<BufferId>,
        offset: u64,
        stride: u32,
    },
    /// Bind (`Some`) or unbind (`None`) the index buffer.
    BindIndexBuffer {
        buffer: Option<BufferId>,
        offset: u64,
        format: IndexFormat,
    },
    /// Indexed draw using the bound index buffer and vertex buffers.
    DrawIndexed {
        pipeline: PipelineId,
        index_count: u32,
        instance_count: u32,
        first_index: u32,
        base_vertex: i32,
        first_instance: u32,
    },
    /// Input-assembler primitive topology (D3D_PRIMITIVE_TOPOLOGY value).
    SetPrimitiveTopology {
        topology: u32,
    },
    /// Rasterizer viewports (empty disables the viewport transform).
    SetViewports {
        viewports: Vec<Viewport>,
    },
    /// Scissor rectangles (empty disables scissoring).
    SetScissorRects {
        rects: Vec<ScissorRect>,
    },
    Barrier(Barrier),
}

/// A single command list being recorded. It is closed by [`CommandList::finish`],
/// which returns the validated command stream for submission.
#[derive(Debug, Default)]
pub struct CommandList {
    commands: Vec<Command>,
    pipeline: Option<PipelineId>,
}

impl CommandList {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_pipeline(&mut self, pipeline: PipelineId) {
        self.pipeline = Some(pipeline);
    }

    pub fn commands(&self) -> &[Command] {
        &self.commands
    }

    pub fn copy_buffer(
        &mut self,
        dst: BufferId,
        dst_offset: u64,
        src: BufferId,
        src_offset: u64,
        size: u64,
    ) -> Result<()> {
        if size == 0 {
            return Err(Error::InvalidArgument("copy size must be non-zero"));
        }
        dst_offset
            .checked_add(size)
            .ok_or(Error::InvalidArgument("copy destination range overflows"))?;
        src_offset
            .checked_add(size)
            .ok_or(Error::InvalidArgument("copy source range overflows"))?;
        self.commands.push(Command::CopyBuffer {
            dst,
            dst_offset,
            src,
            src_offset,
            size,
        });
        Ok(())
    }

    pub fn fill_buffer(
        &mut self,
        dst: BufferId,
        dst_offset: u64,
        pattern: u32,
        size: u64,
    ) -> Result<()> {
        if size == 0 {
            return Err(Error::InvalidArgument("fill size must be non-zero"));
        }
        dst_offset
            .checked_add(size)
            .ok_or(Error::InvalidArgument("fill destination range overflows"))?;
        self.commands
            .push(Command::FillBuffer {
                dst,
                dst_offset,
                pattern,
                size,
            });
        Ok(())
    }

    pub fn copy_buffer_to_texture(
        &mut self,
        buffer: BufferId,
        buffer_offset: u64,
        texture: TextureId,
    ) {
        self.commands.push(Command::CopyBufferToTexture {
            buffer,
            buffer_offset,
            texture,
        });
    }

    pub fn copy_texture_to_buffer(
        &mut self,
        texture: TextureId,
        buffer: BufferId,
        buffer_offset: u64,
    ) {
        self.commands.push(Command::CopyTextureToBuffer {
            texture,
            buffer,
            buffer_offset,
        });
    }

    pub fn copy_texture_to_texture(&mut self, dst: TextureId, src: TextureId) {
        self.commands.push(Command::CopyTextureToTexture { dst, src });
    }

    pub fn bind_descriptor_set(&mut self, set: DescriptorSetId) {
        self.commands.push(Command::BindDescriptorSet { set });
    }

    pub fn dispatch(&mut self, x: u32, y: u32, z: u32) -> Result<()> {
        let pipeline = self
            .pipeline
            .ok_or(Error::InvalidArgument("dispatch without a bound pipeline"))?;
        if x == 0 || y == 0 || z == 0 {
            return Err(Error::InvalidArgument(
                "dispatch group counts must be non-zero",
            ));
        }
        self.commands.push(Command::Dispatch {
            pipeline,
            groups: [x, y, z],
        });
        Ok(())
    }

    pub fn draw(
        &mut self,
        vertex_count: u32,
        instance_count: u32,
        first_vertex: u32,
        first_instance: u32,
    ) -> Result<()> {
        let pipeline = self
            .pipeline
            .ok_or(Error::InvalidArgument("draw without a bound pipeline"))?;
        if vertex_count == 0 || instance_count == 0 {
            return Err(Error::InvalidArgument(
                "draw vertex and instance counts must be non-zero",
            ));
        }
        self.commands.push(Command::Draw {
            pipeline,
            vertex_count,
            instance_count,
            first_vertex,
            first_instance,
        });
        Ok(())
    }

    pub fn bind_render_targets(&mut self, targets: &[TextureId]) {
        self.commands.push(Command::BindRenderTargets {
            targets: targets.to_vec(),
        });
    }

    pub fn clear_render_target_view(&mut self, target: TextureId, color: [f32; 4]) {
        self.commands.push(Command::ClearRenderTargetView {
            target,
            color: [
                color[0].to_bits(),
                color[1].to_bits(),
                color[2].to_bits(),
                color[3].to_bits(),
            ],
        });
    }

    pub fn bind_vertex_buffer(
        &mut self,
        slot: u32,
        buffer: Option<BufferId>,
        offset: u64,
        stride: u32,
    ) -> Result<()> {
        if slot > 31 {
            return Err(Error::InvalidArgument("vertex buffer slot out of range"));
        }
        if buffer.is_some() && stride == 0 {
            return Err(Error::InvalidArgument(
                "vertex buffer stride must be non-zero",
            ));
        }
        self.commands.push(Command::BindVertexBuffer {
            slot,
            buffer,
            offset,
            stride,
        });
        Ok(())
    }

    pub fn bind_index_buffer(
        &mut self,
        buffer: Option<BufferId>,
        offset: u64,
        format: IndexFormat,
    ) {
        self.commands.push(Command::BindIndexBuffer {
            buffer,
            offset,
            format,
        });
    }

    pub fn draw_indexed(
        &mut self,
        index_count: u32,
        instance_count: u32,
        first_index: u32,
        base_vertex: i32,
        first_instance: u32,
    ) -> Result<()> {
        let pipeline = self
            .pipeline
            .ok_or(Error::InvalidArgument("draw without a bound pipeline"))?;
        if index_count == 0 || instance_count == 0 {
            return Err(Error::InvalidArgument(
                "draw index and instance counts must be non-zero",
            ));
        }
        self.commands.push(Command::DrawIndexed {
            pipeline,
            index_count,
            instance_count,
            first_index,
            base_vertex,
            first_instance,
        });
        Ok(())
    }

    pub fn set_primitive_topology(&mut self, topology: u32) -> Result<()> {
        if topology == 0 {
            return Err(Error::InvalidArgument("primitive topology is zero"));
        }
        self.commands
            .push(Command::SetPrimitiveTopology { topology });
        Ok(())
    }

    pub fn set_viewports(&mut self, viewports: &[Viewport]) -> Result<()> {
        if viewports.len() > MAX_VIEWPORTS {
            return Err(Error::InvalidArgument("too many viewports"));
        }
        for viewport in viewports {
            viewport.validate()?;
        }
        self.commands.push(Command::SetViewports {
            viewports: viewports.to_vec(),
        });
        Ok(())
    }

    pub fn set_scissor_rects(&mut self, rects: &[ScissorRect]) -> Result<()> {
        if rects.len() > MAX_VIEWPORTS {
            return Err(Error::InvalidArgument("too many scissor rects"));
        }
        for rect in rects {
            rect.validate()?;
        }
        self.commands.push(Command::SetScissorRects {
            rects: rects.to_vec(),
        });
        Ok(())
    }

    pub fn barrier(&mut self, barrier: Barrier) {
        self.commands.push(Command::Barrier(barrier));
    }

    /// Discard all recorded commands and pipeline state (the
    /// ID3D12GraphicsCommandList::Reset shape).
    pub fn reset(&mut self) {
        self.commands.clear();
        self.pipeline = None;
    }

    /// Close the list and return its command stream.
    pub fn finish(self) -> Result<Vec<Command>> {
        Ok(self.commands)
    }
}

/// Materialize the bytes of a full-target clear for `desc`. RGBA components
/// are IEEE-754 f32 bit patterns (`[r, g, b, a]`).
pub fn render_target_clear_bytes(desc: &TextureDesc, color: [u32; 4]) -> Vec<u8> {
    let texels = desc.width as usize * desc.height as usize;
    let r = f32::from_bits(color[0]);
    let g = f32::from_bits(color[1]);
    let b = f32::from_bits(color[2]);
    let a = f32::from_bits(color[3]);
    match desc.format {
        TextureFormat::R8G8B8A8Unorm => {
            let to_u8 = |v: f32| -> u8 {
                if v.is_nan() {
                    0
                } else {
                    (v.clamp(0.0, 1.0) * 255.0).round() as u8
                }
            };
            let px = [to_u8(r), to_u8(g), to_u8(b), to_u8(a)];
            let mut out = Vec::with_capacity(texels * 4);
            for _ in 0..texels {
                out.extend_from_slice(&px);
            }
            out
        }
        TextureFormat::R32G32B32A32Float => {
            let mut out = Vec::with_capacity(texels * 16);
            for _ in 0..texels {
                for v in [r, g, b, a] {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
            out
        }
        TextureFormat::D32Float => {
            let mut out = Vec::with_capacity(texels * 4);
            for _ in 0..texels {
                out.extend_from_slice(&r.to_le_bytes());
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draw_requires_a_pipeline() {
        let mut list = CommandList::new();
        assert_eq!(
            list.draw(3, 1, 0, 0),
            Err(Error::InvalidArgument("draw without a bound pipeline"))
        );
        list.set_pipeline(PipelineId(7));
        list.draw(3, 1, 0, 0).unwrap();
        let commands = list.finish().unwrap();
        assert_eq!(
            commands,
            vec![Command::Draw {
                pipeline: PipelineId(7),
                vertex_count: 3,
                instance_count: 1,
                first_vertex: 0,
                first_instance: 0,
            }]
        );
    }

    #[test]
    fn copy_rejects_zero_size_and_overflow() {
        let mut list = CommandList::new();
        assert!(list.copy_buffer(BufferId(1), 0, BufferId(2), 0, 0).is_err());
        assert!(
            list.copy_buffer(BufferId(1), u64::MAX, BufferId(2), 0, 1)
                .is_err()
        );
        list.copy_buffer(BufferId(1), 8, BufferId(2), 0, 16)
            .unwrap();
    }

    #[test]
    fn fill_rejects_zero_size_and_overflow() {
        let mut list = CommandList::new();
        assert!(list.fill_buffer(BufferId(1), 0, 0, 0).is_err());
        assert!(list.fill_buffer(BufferId(1), u64::MAX, 0xDEADBEEF, 1).is_err());
        list.fill_buffer(BufferId(1), 8, 0x8000_0000, 16).unwrap();
        assert_eq!(
            list.commands(),
            &[Command::FillBuffer {
                dst: BufferId(1),
                dst_offset: 8,
                pattern: 0x8000_0000,
                size: 16,
            }]
        );
    }

    #[test]
    fn dispatch_rejects_zero_groups() {
        let mut list = CommandList::new();
        list.set_pipeline(PipelineId(3));
        assert!(list.dispatch(1, 0, 1).is_err());
        list.dispatch(1, 1, 1).unwrap();
    }
}
