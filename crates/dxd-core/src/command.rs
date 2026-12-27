//! Validated command recording.

use crate::backend::{BufferId, DescriptorSetId, PipelineId, TextureId};
use crate::{Error, Result};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Barrier {
    /// Wait for all earlier GPU work to finish before later work starts.
    All,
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

    pub fn barrier(&mut self, barrier: Barrier) {
        self.commands.push(Command::Barrier(barrier));
    }

    /// Close the list and return its command stream.
    pub fn finish(self) -> Result<Vec<Command>> {
        Ok(self.commands)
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
