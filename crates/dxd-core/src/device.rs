//! Device and queue front door over a [`Backend`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::backend::{
    Backend, BufferDesc, BufferId, DescriptorBinding, DescriptorSetId, DescriptorSetLayout,
    DescriptorSetLayoutId, FenceId, FenceSignal, FenceWait, GraphicsPipelineDesc, PipelineDesc,
    PipelineId, ShaderId,
    ShaderSource, ShaderStage, Submission, TextureDesc, TextureId,
};
use crate::command::{Command, CommandList};
use crate::{Error, Result};

/// A command queue with a monotonic timeline fence.
///
/// `submit` enqueues work and returns the timeline value that will be signalled
/// when the submission retires. `wait` blocks until a value retires.
pub struct Queue {
    backend: Arc<dyn Backend>,
    timeline: FenceId,
    next_value: Mutex<u64>,
    completed_hint: AtomicU64,
}

impl Queue {
    fn new(backend: Arc<dyn Backend>) -> Result<Self> {
        let timeline = backend.create_fence(0)?;
        Ok(Self {
            backend: Arc::clone(&backend),
            timeline,
            next_value: Mutex::new(1),
            completed_hint: AtomicU64::new(0),
        })
    }

    pub fn timeline_fence(&self) -> FenceId {
        self.timeline
    }

    /// Submit `commands`; they wait for nothing and signal the next timeline
    /// value. Returns that value.
    pub fn submit(&self, commands: &[Command]) -> Result<u64> {
        self.submit_after(commands, None)
    }

    /// Submit `commands` after the given timeline value has retired. Returns the
    /// timeline value signalled by this submission.
    pub fn submit_after(&self, commands: &[Command], wait_value: Option<u64>) -> Result<u64> {
        let mut next = self
            .next_value
            .lock()
            .map_err(|_| Error::Backend("queue mutex poisoned".into()))?;
        if let Some(value) = wait_value
            && value >= *next
        {
            return Err(Error::InvalidArgument(
                "wait value is not an earlier submission",
            ));
        }
        if wait_value.is_some_and(|v| v == 0) {
            return Err(Error::InvalidArgument("wait value must be non-zero"));
        }
        let signal_value = *next;
        let submission = Submission {
            commands,
            wait: wait_value.map(|value| FenceWait {
                fence: self.timeline,
                value,
            }),
            signal: Some(FenceSignal {
                fence: self.timeline,
                value: signal_value,
            }),
        };
        self.backend.submit(&submission)?;
        *next = signal_value
            .checked_add(1)
            .ok_or(Error::Backend("queue timeline exhausted".into()))?;
        Ok(signal_value)
    }

    /// Latest value completed by the GPU.
    pub fn poll(&self) -> Result<u64> {
        let value = self.backend.poll_fence(self.timeline)?;
        self.completed_hint.fetch_max(value, Ordering::Relaxed);
        Ok(value)
    }

    /// Block until `value` retires on the queue timeline.
    pub fn wait(&self, value: u64) -> Result<()> {
        if value == 0 {
            return Ok(());
        }
        if self.completed_hint.load(Ordering::Relaxed) >= value {
            return Ok(());
        }
        self.backend.wait_fence(self.timeline, value)?;
        self.completed_hint.fetch_max(value, Ordering::Relaxed);
        Ok(())
    }

    /// Wait for all submissions enqueued so far.
    pub fn wait_idle(&self) -> Result<u64> {
        let next = *self
            .next_value
            .lock()
            .map_err(|_| Error::Backend("queue mutex poisoned".into()))?;
        let since = next.saturating_sub(1);
        self.wait(since)?;
        Ok(since)
    }
}

/// A D3D12-style fence: a value on the device queue's monotonic timeline.
///
/// Created with an initial completed value, bound to a submission's timeline
/// value by [`Device::signal_fence`], and observed with [`Device::fence_value`]
/// / [`Device::wait_fence`]. This is the ID3D12Fence shape over a timeline
/// queue (docs/FRONTEND-D3D12.md §5 G1): OS-event integration
/// (`SetEventOnCompletion`) stays in the frontend — poll `fence_value` and
/// set your own event.
#[derive(Debug, Clone, Copy)]
pub struct Fence {
    value: u64,
    completed: u64,
    signaled: bool,
}

/// A logical device owning one backend and its primary queue.
pub struct Device {
    backend: Arc<dyn Backend>,
    queue: Queue,
}

impl Device {
    pub fn new(backend: Arc<dyn Backend>) -> Result<Self> {
        let queue = Queue::new(Arc::clone(&backend))?;
        Ok(Self { backend, queue })
    }

    pub fn backend(&self) -> &dyn Backend {
        self.backend.as_ref()
    }

    pub fn queue(&self) -> &Queue {
        &self.queue
    }

    pub fn create_buffer(&self, desc: BufferDesc) -> Result<BufferId> {
        self.backend.create_buffer(&desc)
    }

    pub fn destroy_buffer(&self, id: BufferId) -> Result<()> {
        self.backend.destroy_buffer(id)
    }

    pub fn create_texture(&self, desc: TextureDesc) -> Result<TextureId> {
        self.backend.create_texture(&desc)
    }

    pub fn destroy_texture(&self, id: TextureId) -> Result<()> {
        self.backend.destroy_texture(id)
    }

    pub fn create_shader(&self, stage: ShaderStage, source: ShaderSource<'_>) -> Result<ShaderId> {
        self.backend.create_shader(stage, source)
    }

    pub fn create_descriptor_set_layout(
        &self,
        layout: DescriptorSetLayout,
    ) -> Result<DescriptorSetLayoutId> {
        self.backend.create_descriptor_set_layout(&layout)
    }

    pub fn destroy_descriptor_set_layout(&self, id: DescriptorSetLayoutId) -> Result<()> {
        self.backend.destroy_descriptor_set_layout(id)
    }

    pub fn create_descriptor_set(
        &self,
        layout: DescriptorSetLayoutId,
        bindings: &[DescriptorBinding],
    ) -> Result<DescriptorSetId> {
        self.backend.create_descriptor_set(layout, bindings)
    }

    pub fn destroy_descriptor_set(&self, id: DescriptorSetId) -> Result<()> {
        self.backend.destroy_descriptor_set(id)
    }

    pub fn create_pipeline(&self, desc: PipelineDesc) -> Result<PipelineId> {
        self.backend.create_pipeline(&desc)
    }

    pub fn create_graphics_pipeline(
        &self,
        desc: GraphicsPipelineDesc,
    ) -> Result<PipelineId> {
        desc.state.validate()?;
        self.backend.create_graphics_pipeline(&desc)
    }

    /// Record a command list with `record`, then submit it on the queue.
    pub fn submit_with<F>(&self, record: F) -> Result<u64>
    where
        F: FnOnce(&mut CommandList) -> Result<()>,
    {
        let mut list = CommandList::new();
        record(&mut list)?;
        let commands = list.finish()?;
        self.queue.submit(&commands)
    }

    /// Create a fence whose completed value starts at `initial` (D3D12
    /// `ID3D12Device::CreateFence`).
    pub fn create_fence(&self, initial: u64) -> Result<Fence> {
        Ok(Fence {
            value: initial,
            completed: initial,
            signaled: false,
        })
    }

    /// Submit `commands` and bind the submission's timeline value to `fence`
    /// (D3D12 `ID3D12CommandQueue::Signal`). Returns the bound value.
    pub fn signal_fence(&self, commands: &[Command], fence: &mut Fence) -> Result<u64> {
        let value = self.queue.submit(commands)?;
        fence.value = value;
        fence.signaled = true;
        Ok(value)
    }

    /// Last value of `fence` guaranteed completed (D3D12 `GetCompletedValue`).
    /// Advances the tracked completed value once the queue timeline has passed
    /// the fence's pending value.
    pub fn fence_value(&self, fence: &mut Fence) -> Result<u64> {
        if fence.signaled {
            let poll = self.queue.poll()?;
            if poll >= fence.value {
                fence.completed = fence.completed.max(fence.value);
            }
        }
        Ok(fence.completed)
    }

    /// Bind `fence` to an existing timeline value without submitting (the
    /// D3D12 `ID3D12CommandQueue::Signal` shape: the fence completes when the
    /// queue timeline reaches `value`). Frontends should signal the value of
    /// the most recent submission (a per-queue incrementing counter starting
    /// at 1 stays aligned with the timeline).
    pub fn bind_fence(&self, fence: &mut Fence, value: u64) -> Result<()> {
        fence.value = value;
        fence.signaled = true;
        Ok(())
    }

    /// Block until the fence's pending value retires (D3D12
    /// `ID3D12Fence::WaitUntilCompleted`); an unsignaled fence is already
    /// complete. The timeout variant arrives with the real backends — the
    /// frontend's `SetEventOnCompletion` path polls `fence_value` instead.
    pub fn wait_fence(&self, fence: &mut Fence) -> Result<()> {
        if fence.signaled {
            self.queue.wait(fence.value)?;
            fence.completed = fence.completed.max(fence.value);
        }
        Ok(())
    }
}
